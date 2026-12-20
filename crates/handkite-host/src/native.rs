//! Authenticated Handkite Runner service. Keep an allowlist of read operations
//! independent of all input-capable WDA controllers, leases and target caches.
use crate::host_config::{Backend, HostConfig, NativeTarget};
use crate::local_socket::Dispatcher;
use crate::service_lock::ServiceLock;
use crate::usb::PinnedUsb;
use crate::wda_runner::{OwnedTestRunner, ProfileExpiry, RunnerError};
use crate::wire::{self, NativeRead, Request, WireImageObservation, WireObservation, WireStatus};
use base64::Engine;
use channel::{Channel, Read};
use handkite_core::protocol::{DeviceKey, DeviceState, ImageFormat, ObservationWindow, Revision};
use model::{Platform, Reply};
use ring::rand::{SecureRandom, SystemRandom};
use std::cell::{OnceCell, RefCell};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::Runtime;
use zeroize::Zeroizing;

mod channel;
mod model;
mod projection;

const MAX_JSON: usize = 2 * 1024 * 1024;
const MAX_PNG: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Fault {
    Transport,
    Protocol,
    Inactive,
    Unavailable,
    WrongDevice,
    ReadOnly,
    Update,
}

impl Fault {
    fn refusal(reason: &str) -> Self {
        match reason {
            "wrongApp" => Self::Inactive,
            "badRequest" | "version" => Self::Update,
            "busy" | "expired" | "incoherent" | "incomplete" | "unavailable" | "locked"
            | "covered" | "secure" => Self::Unavailable,
            _ => Self::Protocol,
        }
    }
    fn code(self) -> &'static str {
        match self {
            Self::Transport => "NativeSessionLost",
            Self::Protocol => "NativeReplyInvalid",
            Self::Inactive => "NativeAppNotForeground",
            Self::Unavailable => "NativeObservationUnavailable",
            Self::WrongDevice => "DeviceMismatch",
            Self::ReadOnly => "NativeReadOnly",
            Self::Update => "NativeRunnerUpdateRequired",
        }
    }
}

impl From<std::io::Error> for Fault {
    fn from(_: std::io::Error) -> Self {
        Self::Transport
    }
}

struct Client<S> {
    channel: Channel<S>,
    device: DeviceKey,
    app: String,
    platform: Platform,
    failed: bool,
    revision: Revision,
}

fn now_ms() -> Result<u64, Fault> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Fault::Unavailable)?
        .as_millis()
        .try_into()
        .map_err(|_| Fault::Unavailable)
}

fn window(started_unix_ms: u64) -> Result<ObservationWindow, Fault> {
    let window = ObservationWindow {
        started_unix_ms,
        finished_unix_ms: now_ms()?,
    };
    window.duration_ms().map_err(|_| Fault::Unavailable)?;
    Ok(window)
}

impl<S: AsyncRead + AsyncWrite + Unpin> Client<S> {
    async fn open(
        socket: S,
        key: &[u8; 32],
        device: &DeviceKey,
        app: &str,
        platform: Platform,
    ) -> Result<Self, Fault> {
        let mut channel = Channel::open(socket, key).await?;
        let (reply, _) = channel.exchange(Read::Hello).await?;
        reply.hello.ok_or(Fault::Protocol)?.check(app, platform)?;
        Ok(Self {
            channel,
            device: device.clone(),
            app: app.to_owned(),
            platform,
            failed: false,
            revision: Revision(0),
        })
    }

    fn closed(&self) -> bool {
        self.failed || self.channel.is_closed()
    }

    async fn status(&mut self) -> Result<DeviceState, Fault> {
        let (reply, _) = self.channel.exchange(Read::Status).await?;
        reply
            .status
            .ok_or(Fault::Protocol)?
            .state(&self.app, self.platform)
    }

    async fn reply(&mut self, request: Request) -> wire::Reply {
        if self.closed() {
            return wire::Reply::error(Fault::Transport.code());
        }
        match self.observe(request).await {
            Ok(reply) => reply,
            Err(error) => {
                self.failed = matches!(error, Fault::Protocol | Fault::Transport | Fault::Update);
                wire::Reply::error(error.code())
            }
        }
    }

    async fn observe(&mut self, request: Request) -> Result<wire::Reply, Fault> {
        // An old client or one pinned to WDA must never initiate a native capture.
        let Request::NativeRead {
            kind,
            device,
            format,
        } = request
        else {
            return Err(Fault::ReadOnly);
        };
        if device != self.device {
            return Err(Fault::WrongDevice);
        }
        if format.is_some()
            && !matches!(
                kind,
                NativeRead::Observe | NativeRead::ObserveImage | NativeRead::ObserveOutline
            )
        {
            return Err(Fault::ReadOnly);
        }
        if let NativeRead::Preview { level } = kind {
            if level > 2 {
                return Err(Fault::ReadOnly);
            }
            let (reply, jpeg) = self.channel.exchange(Read::Preview(level)).await?;
            let state = reply
                .status
                .ok_or(Fault::Protocol)?
                .state(&self.app, self.platform)?;
            let app = state.foreground_app.ok_or(Fault::Inactive)?;
            model::check_preview(&jpeg, level)?;
            return Ok(wire::Reply::Preview {
                device,
                app,
                jpeg: base64::engine::general_purpose::STANDARD.encode(jpeg),
            });
        }
        let started = now_ms()?;
        let backend = Some(Backend::Native);
        let revision = self.revision.next().map_err(|_| Fault::Protocol)?;
        if matches!(kind, NativeRead::Status) {
            let state = self.status().await?;
            let window = window(started)?;
            self.revision = revision;
            return Ok(wire::Reply::Status {
                status: WireStatus {
                    backend,
                    device,
                    state,
                    revision,
                    window,
                },
            });
        }
        let tree_only = matches!(kind, NativeRead::ObserveTree);
        let screenshot_format = format.unwrap_or(ImageFormat::Jpeg);
        let (reply, image) = self
            .channel
            .exchange(if tree_only {
                Read::Tree
            } else {
                Read::Outline(screenshot_format)
            })
            .await?;
        let (state, accessibility_tree) = reply.observation.ok_or(Fault::Protocol)?.validate(
            &self.app,
            self.platform,
            (!tree_only).then_some((screenshot_format, image.as_slice())),
        )?;
        let window = window(started)?;
        if tree_only {
            self.revision = revision;
            return Ok(wire::Reply::ObservedTree {
                status: WireStatus {
                    backend,
                    device,
                    revision,
                    window,
                    state,
                },
                accessibility_tree,
            });
        }
        let screenshot_base64 = base64::engine::general_purpose::STANDARD.encode(image);
        if matches!(kind, NativeRead::ObserveImage) {
            return Ok(wire::Reply::ObservedImage {
                observation: WireImageObservation {
                    backend,
                    device,
                    window,
                    screenshot_format,
                    screenshot_base64,
                    effect_updates: Vec::new(),
                },
            });
        }
        self.revision = revision;
        let observation = WireObservation {
            backend,
            device,
            state,
            revision,
            window,
            accessibility_tree,
            screenshot_format,
            screenshot_base64,
            effect_updates: Vec::new(),
        };
        if matches!(kind, NativeRead::ObserveOutline) {
            Ok(wire::Reply::ObservedOutline {
                observation,
                navigation_only: false,
            })
        } else {
            Ok(wire::Reply::Observed { observation })
        }
    }

    async fn shutdown(&mut self) {
        if !self.closed() {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                self.channel.exchange(Read::Shutdown),
            )
            .await;
        }
    }
}

/// The process lock outlives both the authenticated socket and the XCTest task.
pub struct Service {
    client: RefCell<Client<idevice::IdeviceSocket>>,
    test: OwnedTestRunner,
    runtime: Runtime,
    owner: Arc<ServiceLock>,
    binding: handkite_core::protocol::DeviceBinding,
    target: NativeTarget,
}

impl Service {
    pub fn start(
        config: &HostConfig,
        owner: Arc<ServiceLock>,
        stopping: fn() -> bool,
    ) -> Result<Self, RunnerError> {
        let target = config
            .native_target()
            .map_err(|_| RunnerError::InvalidBundleId)?;
        if config.backend() != Backend::Native {
            return Err(RunnerError::InvalidBundleId);
        }
        if !current(&owner, config.binding(), target) {
            return Err(RunnerError::OwnershipLost);
        }
        let usb = PinnedUsb::new(config.binding().usb_id.clone());
        let device = &config.binding().key;
        let random = SystemRandom::new();
        let mut key = Zeroizing::new([0; 32]);
        random
            .fill(&mut *key)
            .map_err(|_| RunnerError::InitializationFailed)?;
        let mut bytes = [0; 2];
        random
            .fill(&mut bytes)
            .map_err(|_| RunnerError::InitializationFailed)?;
        let port = 49152 | u16::from_be_bytes(bytes);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|_| RunnerError::InitializationFailed)?;
        let slot = OnceCell::new();
        let lock = Arc::clone(&owner);
        let test = runtime.block_on(async {
            let run = OwnedTestRunner::start_native(
                usb.clone(),
                target,
                port,
                &key,
                move || lock.validate_current().is_ok(),
                || async {
                    if stopping() || !current(&owner, config.binding(), target) {
                        return Err(RunnerError::OwnershipLost);
                    }
                    let Some(socket) = usb
                        .connect_runner(port)
                        .await
                        .map_err(|_| RunnerError::EndpointUnproven)?
                    else {
                        return Ok(false);
                    };
                    let mut client =
                        Client::open(socket, &key, device, &target.app, Platform::Phone)
                            .await
                            .map_err(|_| RunnerError::EndpointUnproven)?;
                    // Check that the installed Runner supports capture-free status.
                    client
                        .status()
                        .await
                        .map_err(|_| RunnerError::BootstrapFailed)?;
                    slot.set(client)
                        .map_err(|_| RunnerError::EndpointUnproven)?;
                    Ok(true)
                },
            );
            let cancelled = async {
                while !stopping() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            };
            tokio::select! {
                result = run => result,
                _ = cancelled => Err(RunnerError::OwnershipLost),
            }
        })?;
        let Some(client) = slot.into_inner() else {
            let _ = runtime.block_on(test.abort_and_join());
            return Err(RunnerError::EndpointUnproven);
        };
        Ok(Self {
            client: RefCell::new(client),
            test,
            runtime,
            owner,
            binding: config.binding().clone(),
            target: target.clone(),
        })
    }

    pub fn profile_expiry(&self) -> Option<ProfileExpiry> {
        self.test.profile_expiry()
    }

    pub fn is_finished(&self) -> bool {
        self.test.is_finished()
            || self.client.borrow().closed()
            || self.owner.validate_current().is_err()
    }

    pub fn shutdown(self) -> Result<(), RunnerError> {
        let mut client = self.client.into_inner();
        let result = self.runtime.block_on(async {
            client.shutdown().await;
            drop(client);
            self.test.abort_and_join().await
        });
        self.runtime.shutdown_timeout(Duration::from_secs(5));
        result
    }
}

fn current(
    owner: &ServiceLock,
    binding: &handkite_core::protocol::DeviceBinding,
    target: &NativeTarget,
) -> bool {
    owner.validate_current().is_ok()
        && crate::install_config::load_protected_config(owner.layout())
            .is_ok_and(|config| config.same_native_binding(binding, target))
}

impl Dispatcher for Service {
    fn dispatch(&self, request: Request) -> wire::Reply {
        if self.is_finished() || !current(&self.owner, &self.binding, &self.target) {
            return wire::Reply::error("NativeSessionLost");
        }
        let result = self
            .runtime
            .block_on(self.client.borrow_mut().reply(request));
        if !current(&self.owner, &self.binding, &self.target) || self.test.is_finished() {
            return wire::Reply::error("NativeSessionLost");
        }
        result
    }
}

#[cfg(test)]
mod tests;
