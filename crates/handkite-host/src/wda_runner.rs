//! Own one XCTest task on an explicitly pinned USB device.
//!
//! This library does not acquire exclusive device ownership. Callers must establish
//! that ownership before starting it. Native readiness authenticates a fresh
//! Handkite session. WDA readiness can only report the HTTP endpoint's state.

use crate::host_config::NativeTarget;
use crate::usb::PinnedUsb;
use crate::wda_bundle::validate_runner_bundle_id;
use crate::wda_http::HttpResponse;
use crate::wda_transport::{UsbWda, WDA_PORT};
use idevice::services::dvt::xctest::{TestConfig, XCUITestService, listener::XCUITestListener};
use idevice::services::installation_proxy::InstallationProxyClient;
use idevice::services::misagent::MisagentClient;
use idevice::usbmuxd::errors::UsbmuxdError;
use idevice::{IdeviceError, IdeviceService};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinError, JoinHandle};
use tokio::time::{Instant, sleep, sleep_until, timeout_at};

const MAX_STARTUP_TIMEOUT: Duration = Duration::from_secs(120);
const AUTHORIZATION_WINDOW: Duration = Duration::from_secs(180);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const VACANCY_TIMEOUT: Duration = Duration::from_secs(3);
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(4);
/// Profile diagnosis must never consume the app lookup budget.
const PROFILE_TIMEOUT: Duration = Duration::from_secs(3);
pub const PAIRING_REQUIRED_MESSAGE: &str =
    "pairing_required: owner must accept trust/passcode on device";
pub const AUTHORIZATION_REQUIRED_MESSAGE: &str =
    "authorization_required: owner must complete XCTest Enable UI Automation on device";

mod native_process;
mod profile;

pub use profile::{ProfileExpiry, hours_until};

/// Fixed failure checkpoints; never native output, paths, PIDs or identifiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NativeProcessStep {
    TargetPath,
    UsbDiscovery,
    UsbDeadline,
    OutputCreate,
    CommandSpawn,
    CommandDeadline,
    CommandExit,
    MetadataRead,
    MetadataLimit,
    MetadataDecode,
    MetadataContract,
    InventorySchema,
    InventoryPid,
    InventoryPath,
    InventoryAmbiguous,
    IdentityChanged,
    Preexisting,
    MissingAfterStart,
}

impl NativeProcessStep {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TargetPath => "process_target_path",
            Self::UsbDiscovery => "process_usb_discovery",
            Self::UsbDeadline => "process_usb_deadline",
            Self::OutputCreate => "process_output_create",
            Self::CommandSpawn => "process_command_spawn",
            Self::CommandDeadline => "process_command_deadline",
            Self::CommandExit => "process_command_exit",
            Self::MetadataRead => "process_metadata_read",
            Self::MetadataLimit => "process_metadata_limit",
            Self::MetadataDecode => "process_metadata_decode",
            Self::MetadataContract => "process_metadata_contract",
            Self::InventorySchema => "process_inventory_schema",
            Self::InventoryPid => "process_inventory_pid",
            Self::InventoryPath => "process_inventory_path",
            Self::InventoryAmbiguous => "process_inventory_ambiguous",
            Self::IdentityChanged => "process_identity_changed",
            Self::Preexisting => "process_preexisting",
            Self::MissingAfterStart => "process_missing_after_start",
        }
    }
}

/// Fixed categories only: no upstream error, device identifier, or test log.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunnerError {
    InvalidBundleId,
    InvalidTimeout,
    LookupFailed,
    LookupTimedOut,
    PairingRequired,
    AuthorizationRequired,
    EndpointBusy,
    EndpointUnproven,
    EndpointCleanupUnproven,
    StartupTimedOut,
    PlanStartUnproven,
    /// Initialization failed during or mentioning automation setup; no setting is inferred.
    AutomationInitializationFailed,
    /// The plan stayed in the observed automation wait until the startup deadline.
    AutomationWaitTimedOut,
    InitializationFailed,
    BootstrapFailed,
    RunnerExited,
    RunnerFailed,
    TaskFailed,
    OwnershipLost,
    ProcessIdentityUnproven,
    RunnerStopUnproven,
    /// The latest installed profile (or its certificates) covering the runner has expired.
    ProfileExpired,
    /// Installed profiles could not be read completely or none covers the runner.
    ProfileUnavailable,
    NativeProcess(NativeProcessStep),
}

impl std::fmt::Display for RunnerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NativeProcess(step) => f.write_str(step.as_str()),
            Self::AuthorizationRequired => f.write_str(AUTHORIZATION_REQUIRED_MESSAGE),
            // Every other variant is a fixed unit category.
            _ => write!(f, "{self:?}"),
        }
    }
}

/// Owns the host XCTest task, including while startup or shutdown is cancelled.
///
/// Drop requests host cancellation only. `abort_and_join` stops the exact owned
/// native runner once and requires native absence plus pinned endpoint refusal.
#[must_use = "keep the handle alive for the lifetime of the XCTest task"]
pub struct OwnedTestRunner {
    task: Option<JoinHandle<Result<(), RunnerError>>>,
    usb: Option<PinnedUsb>,
    ownership: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    native: Option<native_process::Identity>,
    profile: Option<ProfileExpiry>,
    ready_deadline: Instant,
    port: u16,
}

/// Retain the original name for callers that explicitly use WDA.
pub type OwnedWdaRunner = OwnedTestRunner;

pub(crate) enum TestPlan<'a> {
    Wda(&'a str),
    Native {
        target: &'a NativeTarget,
        port: u16,
        key: &'a [u8; 32],
    },
}

impl<'a> TestPlan<'a> {
    fn selection(&self) -> (&'a str, Option<&'a str>, u16) {
        match self {
            Self::Wda(id) => (id, None, WDA_PORT),
            Self::Native { target, port, .. } => (&target.runner, Some(&target.app), *port),
        }
    }

    fn configure(&self, mut config: TestConfig) -> Result<TestConfig, RunnerError> {
        if let Self::Native { target, port, key } = self {
            use base64::Engine;
            if config.runner_bundle_executable != "HandkiteRunner-Runner"
                || config.runner_bundle_id != target.runner
                || config.target_bundle_id.as_deref() != Some(target.app.as_str())
                || config.target_app_path.is_none()
            {
                return Err(RunnerError::InvalidBundleId);
            }
            let mut env = plist::Dictionary::new();
            env.insert("HKR_PORT".into(), port.to_string().into());
            env.insert("HKR_BUNDLE".into(), target.app.clone().into());
            env.insert(
                "HKR_KEY".into(),
                base64::engine::general_purpose::STANDARD.encode(key).into(),
            );
            config.runner_env = Some(env);
            config.tests_to_run = Some(vec!["RunnerTests/testServe".into()]);
        }
        Ok(authorization_runner_config(config))
    }
}

trait Ready {
    fn check(self) -> Result<bool, RunnerError>;
}

impl Ready for Option<HttpResponse> {
    fn check(self) -> Result<bool, RunnerError> {
        Ok(self.as_ref().is_some_and(strict_ready))
    }
}

impl Ready for Result<bool, RunnerError> {
    fn check(self) -> Result<bool, RunnerError> {
        self
    }
}

/// Read-only task liveness for a blocking action worker. It cannot cancel the runner.
#[derive(Clone)]
pub struct RunnerLiveness(AbortHandle);

impl RunnerLiveness {
    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

impl OwnedTestRunner {
    /// Look up one exact installed `.xctrunner` bundle and start it once.
    ///
    /// The timeout must be positive and at most 120 seconds. One absolute deadline
    /// covers discovery, lookup, the test-plan callback, and HTTP readiness. An
    /// explicit XCTest authorization wait receives one fixed 180-second window.
    /// Repeated wait messages do not renew it. Lookup
    /// additionally has a 15-second time bound. No WDA session is created or adopted.
    /// The ownership callback must retain and validate the caller's ServiceLock;
    /// it remains required through exact native process cleanup.
    /// Call and retain this handle inside a running Tokio runtime.
    pub async fn start(
        usb: PinnedUsb,
        runner_bundle_id: &str,
        startup_timeout: Duration,
        owns: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self, RunnerError> {
        let wda = UsbWda::new(usb.clone());
        Self::launch(
            usb,
            TestPlan::Wda(runner_bundle_id),
            startup_timeout,
            owns,
            || async {
                wda.request("GET", "/status", b"", STATUS_TIMEOUT)
                    .await
                    .ok()
            },
        )
        .await
    }

    pub(crate) async fn start_native<P, PF>(
        usb: PinnedUsb,
        target: &NativeTarget,
        port: u16,
        key: &[u8; 32],
        owns: impl Fn() -> bool + Send + Sync + 'static,
        probe: P,
    ) -> Result<Self, RunnerError>
    where
        P: FnMut() -> PF,
        PF: Future<Output = Result<bool, RunnerError>>,
    {
        Self::launch(
            usb,
            TestPlan::Native { target, port, key },
            MAX_STARTUP_TIMEOUT,
            owns,
            probe,
        )
        .await
    }

    async fn launch<P, PF>(
        usb: PinnedUsb,
        plan: TestPlan<'_>,
        startup_timeout: Duration,
        owns: impl Fn() -> bool + Send + Sync + 'static,
        probe: P,
    ) -> Result<Self, RunnerError>
    where
        P: FnMut() -> PF,
        PF: Future,
        PF::Output: Ready,
    {
        let (runner_bundle_id, target_bundle_id, port) = plan.selection();
        validate_runner_bundle_id(runner_bundle_id).map_err(|_| RunnerError::InvalidBundleId)?;
        let deadline = startup_deadline(startup_timeout)?;
        let owns: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(owns);
        if !owns() {
            return Err(RunnerError::OwnershipLost);
        }
        let (provider, config, profile) = lookup_before_deadline(
            async {
                let provider = usb
                    .provider()
                    .await
                    .map_err(|_| RunnerError::LookupFailed)?;
                let mut proxy = InstallationProxyClient::connect(&*provider)
                    .await
                    .map_err(|error| transport_failure(&error, RunnerError::LookupFailed))?;
                let config = TestConfig::from_installation_proxy(
                    &mut proxy,
                    runner_bundle_id,
                    target_bundle_id,
                )
                .await
                .map_err(|error| transport_failure(&error, RunnerError::LookupFailed))?;
                let config = plan.configure(config)?;
                let profile = Some(admit_profile(
                    runner_profile(&*provider, runner_bundle_id, deadline).await,
                    SystemTime::now(),
                )?);
                require_port_vacant(provider.connect(port), deadline).await?;
                Ok((provider, config, profile))
            },
            deadline,
        )
        .await?;
        if !owns() {
            return Err(RunnerError::OwnershipLost);
        }
        let target = native_process::Target::new(
            usb.expected_id().clone(),
            &config.runner_app_path,
            &config.runner_bundle_executable,
        )?;
        if target
            .observe(&usb, deadline, &*owns, None)
            .await?
            .is_some()
        {
            return Err(RunnerError::NativeProcess(NativeProcessStep::Preexisting));
        }
        let launch_owns = Arc::clone(&owns);
        let mut runner = Self::start_task(
            move |mut listener| async move {
                if !launch_owns() {
                    return Err(RunnerError::OwnershipLost);
                }
                XCUITestService::new(provider)
                    .run(config, &mut listener, None)
                    .await
                    .map_err(|error| transport_failure(&error, RunnerError::RunnerFailed))
            },
            probe,
            deadline,
        )
        .await?;
        runner.port = port;
        runner.usb = Some(usb.clone());
        runner.ownership = Some(Arc::clone(&owns));
        runner.profile = profile;
        let identity = target
            .observe(&usb, runner.ready_deadline, &*owns, None)
            .await;
        match identity {
            Ok(Some(pid)) => runner.native = Some(native_process::Identity { target, pid }),
            result => {
                let error = result.err().unwrap_or(RunnerError::NativeProcess(
                    NativeProcessStep::MissingAfterStart,
                ));
                let _ = runner.abort_and_join().await;
                return Err(error);
            }
        }
        Ok(runner)
    }

    /// Profile expiry observed before launch, if installed profiles were readable.
    pub fn profile_expiry(&self) -> Option<ProfileExpiry> {
        self.profile
    }

    /// A point-in-time host task observation; it is not an HTTP health check.
    pub fn is_finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub(crate) fn generation(&self) -> Option<tokio::task::Id> {
        self.task.as_ref().map(JoinHandle::id)
    }

    pub fn liveness(&self) -> RunnerLiveness {
        RunnerLiveness(self.task.as_ref().expect("owned task").abort_handle())
    }

    pub(crate) fn write_admission(&self) -> Option<Arc<dyn Fn() -> bool + Send + Sync>> {
        let owns = self.ownership.clone()?;
        let live = RunnerLiveness(self.task.as_ref()?.abort_handle());
        Some(Arc::new(move || owns() && !live.is_finished()))
    }

    /// Join the cancelled host task and observe pinned endpoint refusal within
    /// one deadline. Cancellation keeps the abort guard; it never proves cleanup.
    pub async fn abort_and_join(mut self) -> Result<(), RunnerError> {
        let port = self.port;
        let usb = self.usb.clone();
        let native = self.native.clone();
        let ownership = self.ownership.clone();
        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        let joined = self.join_host(deadline).await;
        let stop = match (&usb, &native, &ownership) {
            (Some(usb), Some(identity), Some(owns)) => {
                identity.stop_once(usb, deadline, &**owns).await
            }
            _ => Err(RunnerError::RunnerStopUnproven),
        };
        // Even an unproven signal acknowledgement must be followed by read-only
        // cleanup observation. It can never authorize a repeated signal.
        let closed = Self::wait_closed(
            move || {
                let usb = usb.clone();
                let native = native.clone();
                let ownership = ownership.clone();
                async move {
                    let usb = usb.ok_or(RunnerError::EndpointCleanupUnproven)?;
                    let identity = native.ok_or(RunnerError::RunnerStopUnproven)?;
                    let owns = ownership.ok_or(RunnerError::OwnershipLost)?;
                    if identity
                        .target
                        .observe(&usb, deadline, &*owns, Some(identity.pid))
                        .await?
                        .is_some()
                    {
                        return Err(RunnerError::EndpointBusy);
                    }
                    port_vacant(&usb, port).await?;
                    if !owns() {
                        return Err(RunnerError::OwnershipLost);
                    }
                    Ok(())
                }
            },
            deadline,
        )
        .await;
        stop?;
        closed?;
        joined
    }

    #[cfg(test)]
    async fn abort_and_join_with<P, PF>(mut self, probe: P) -> Result<(), RunnerError>
    where
        P: FnMut() -> PF,
        PF: Future<Output = Result<(), RunnerError>>,
    {
        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        let joined = self.join_host(deadline).await;
        Self::wait_closed(probe, deadline).await?;
        joined
    }

    async fn join_host(&mut self, deadline: Instant) -> Result<(), RunnerError> {
        if let Some(task) = self.task.as_mut() {
            task.abort();
            let result = timeout_at(deadline, task).await;
            match result {
                Ok(result) => {
                    self.task.take();
                    match result {
                        Ok(result) => result,
                        Err(error) if error.is_cancelled() => Ok(()),
                        Err(_) => Err(RunnerError::TaskFailed),
                    }
                }
                Err(_) => Err(RunnerError::TaskFailed),
            }
        } else {
            Ok(())
        }
    }

    async fn wait_closed<P, PF>(mut probe: P, deadline: Instant) -> Result<(), RunnerError>
    where
        P: FnMut() -> PF,
        PF: Future<Output = Result<(), RunnerError>>,
    {
        loop {
            if Instant::now() >= deadline {
                return Err(RunnerError::EndpointCleanupUnproven);
            }
            let observed = timeout_at(deadline, probe()).await;
            if Instant::now() >= deadline {
                return Err(RunnerError::EndpointCleanupUnproven);
            }
            match observed {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(RunnerError::EndpointBusy)) => {
                    sleep_until(deadline.min(Instant::now() + POLL_INTERVAL)).await;
                }
                Ok(Err(
                    error @ (RunnerError::OwnershipLost
                    | RunnerError::ProcessIdentityUnproven
                    | RunnerError::RunnerStopUnproven
                    | RunnerError::NativeProcess(_)),
                )) => return Err(error),
                _ => return Err(RunnerError::EndpointCleanupUnproven),
            }
        }
    }

    async fn start_task<R, F, P, PF>(
        run: R,
        probe: P,
        deadline: Instant,
    ) -> Result<Self, RunnerError>
    where
        R: FnOnce(PlanListener) -> F,
        F: Future<Output = Result<(), RunnerError>> + Send + 'static,
        P: FnMut() -> PF,
        PF: Future,
        PF::Output: Ready,
    {
        if Instant::now() >= deadline {
            return Err(RunnerError::StartupTimedOut);
        }
        let (phase, receiver) = watch::channel(PlanState::starting());
        // Install the abort-on-drop owner before the first await after spawn.
        let mut runner = Self {
            task: Some(tokio::spawn(run(PlanListener {
                phase,
                initial_deadline: deadline,
            }))),
            usb: None,
            ownership: None,
            native: None,
            profile: None,
            ready_deadline: deadline,
            port: WDA_PORT,
        };
        // Snapshot the reason at expiry and keep a witness to listener closure.
        let mut diagnostic = Vec::new();
        match runner
            .wait_ready(receiver.clone(), probe, deadline, &mut diagnostic)
            .await
        {
            Ok(deadline) => runner.ready_deadline = deadline,
            Err(error) => {
                let _ = runner.abort_and_join().await;
                report_startup_failure(&receiver, &diagnostic, std::io::stderr());
                return Err(error);
            }
        }
        Ok(runner)
    }

    async fn wait_ready<P, PF>(
        &mut self,
        phase: watch::Receiver<PlanState>,
        mut probe: P,
        deadline: Instant,
        diagnostic: &mut Vec<u8>,
    ) -> Result<Instant, RunnerError>
    where
        P: FnMut() -> PF,
        PF: Future,
        PF::Output: Ready,
    {
        let mut begun = phase.clone();
        let mut finished = phase.clone();
        let mut failed = phase.clone();
        let readiness = async {
            begun
                .wait_for(|state| state.phase == PlanPhase::Running)
                .await
                .map_err(|_| RunnerError::RunnerExited)?;
            loop {
                if probe().await.check()? {
                    return Ok(());
                }
                sleep(POLL_INTERVAL).await;
            }
        };
        tokio::select! {
            biased;
            failure = async {
                failed.wait_for(|state| state.failure.is_some()).await.ok().and_then(|state| state.failure)
            } => {
                if let Some(error) = failure {
                    return Err(error);
                }
                let result = self.task.as_mut().expect("owned task").await;
                self.task.take();
                return Err(startup_exit_with_state(result, *phase.borrow()));
            }
            error = wait_startup_deadline(phase.clone(), deadline, diagnostic) => return Err(error),
            result = self.task.as_mut().expect("owned task") => {
                self.task.take();
                return Err(startup_exit_with_state(result, *phase.borrow()));
            }
            _ = async { let _ = finished.wait_for(|state| state.phase == PlanPhase::Finished).await; } => {
                return Err(RunnerError::RunnerExited);
            }
            result = readiness => result?,
        }
        // A ready response cannot override an observed deadline or task/plan exit.
        let deadline = effective_startup_deadline(*phase.borrow(), deadline);
        if Instant::now() >= deadline {
            let state = *phase.borrow();
            return Err(startup_timeout_error(state, diagnostic));
        }
        if let Some(error) = phase.borrow().failure {
            return Err(error);
        }
        if self.is_finished() {
            let result = self.task.as_mut().expect("owned task").await;
            self.task.take();
            return Err(startup_exit_with_state(result, *phase.borrow()));
        }
        if phase.borrow().phase != PlanPhase::Running {
            return Err(RunnerError::RunnerExited);
        }
        Ok(deadline)
    }
}

/// Check the pinned device's WDA port without creating a session or runner.
/// A refusal proves vacancy only at this instant; callers must exclude restarts.
pub async fn endpoint_vacant(usb: &PinnedUsb) -> Result<(), RunnerError> {
    port_vacant(usb, WDA_PORT).await
}

async fn port_vacant(usb: &PinnedUsb, port: u16) -> Result<(), RunnerError> {
    let provider = usb
        .provider()
        .await
        .map_err(|_| RunnerError::LookupFailed)?;
    require_port_vacant(
        provider.connect(port),
        Instant::now() + VACANCY_TIMEOUT + Duration::from_secs(1),
    )
    .await
}

impl Drop for OwnedTestRunner {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// Read installed provisioning profiles on the lookup provider, bounded by its own
/// short deadline so a slow or locked device never delays the launch path.
async fn runner_profile(
    provider: &dyn idevice::provider::IdeviceProvider,
    runner_bundle_id: &str,
    deadline: Instant,
) -> Result<ProfileExpiry, RunnerError> {
    let profiles = timeout_at(deadline.min(Instant::now() + PROFILE_TIMEOUT), async {
        let mut client = MisagentClient::connect(provider).await.ok()?;
        client.copy_all().await.ok()
    })
    .await
    .ok()
    .flatten()
    .ok_or(RunnerError::ProfileUnavailable)?;
    classify_profile(
        profile::runner_profile_expiry(&profiles, runner_bundle_id),
        SystemTime::now(),
    )
}

fn admit_profile(
    result: Result<ProfileExpiry, RunnerError>,
    now: SystemTime,
) -> Result<ProfileExpiry, RunnerError> {
    match result {
        Ok(expiry) => {
            let hours = hours_until(expiry.effective(), now);
            if expiry.effective() <= now + profile::EXPIRING_WITHIN {
                eprintln!("handkited: runner_startup_stage=profile_expiring hours={hours}");
            }
            Ok(expiry)
        }
        Err(RunnerError::ProfileExpired) => {
            eprintln!("handkited: runner_startup_stage=profile_expired");
            Err(RunnerError::ProfileExpired)
        }
        Err(error) => {
            if error == RunnerError::ProfileUnavailable {
                eprintln!("handkited: runner_startup_stage=profile_unavailable");
            }
            Err(error)
        }
    }
}

fn classify_profile(
    expiry: Option<ProfileExpiry>,
    now: SystemTime,
) -> Result<ProfileExpiry, RunnerError> {
    let expiry = expiry.ok_or(RunnerError::ProfileUnavailable)?;
    if expiry.effective() <= now {
        return Err(RunnerError::ProfileExpired);
    }
    Ok(expiry)
}

fn startup_deadline(timeout: Duration) -> Result<Instant, RunnerError> {
    if timeout.is_zero() || timeout > MAX_STARTUP_TIMEOUT {
        return Err(RunnerError::InvalidTimeout);
    }
    Ok(Instant::now() + timeout)
}

fn authorization_runner_config(mut config: TestConfig) -> TestConfig {
    // XCTest's enableAutomationMode future uses this process-local default.
    // It also applies to other XCTest application-state waits; host action
    // deadlines remain independent and unchanged.
    config.runner_args.get_or_insert_with(Vec::new).extend([
        "-XCUIApplicationStateTimeout".to_owned(),
        AUTHORIZATION_WINDOW.as_secs().to_string(),
    ]);
    config
}

async fn lookup_before_deadline<T>(
    lookup: impl Future<Output = Result<T, RunnerError>>,
    deadline: Instant,
) -> Result<T, RunnerError> {
    let lookup_deadline = deadline.min(Instant::now() + LOOKUP_TIMEOUT);
    if Instant::now() >= lookup_deadline {
        return Err(RunnerError::StartupTimedOut);
    }
    let result = timeout_at(lookup_deadline, lookup).await;
    if Instant::now() >= deadline {
        return Err(RunnerError::StartupTimedOut);
    }
    if Instant::now() >= lookup_deadline {
        return Err(RunnerError::LookupTimedOut);
    }
    result.map_err(|_| RunnerError::LookupTimedOut)?
}

async fn require_port_vacant<T>(
    connect: impl Future<Output = Result<T, IdeviceError>>,
    deadline: Instant,
) -> Result<(), RunnerError> {
    if Instant::now() >= deadline {
        return Err(RunnerError::StartupTimedOut);
    }
    let check_deadline = deadline.min(Instant::now() + VACANCY_TIMEOUT);
    let result = timeout_at(check_deadline, connect).await;
    if Instant::now() >= deadline {
        return Err(RunnerError::StartupTimedOut);
    }
    if Instant::now() >= check_deadline {
        return Err(RunnerError::EndpointUnproven);
    }
    match result {
        Ok(Err(IdeviceError::Usbmuxd(UsbmuxdError::ConnectionRefused))) => Ok(()),
        Ok(Ok(_)) => Err(RunnerError::EndpointBusy),
        _ => Err(RunnerError::EndpointUnproven),
    }
}

fn strict_ready(response: &HttpResponse) -> bool {
    response.status == 200
        && serde_json::from_slice::<serde_json::Value>(&response.body)
            .ok()
            .is_some_and(|json| {
                json.get("error").is_none()
                    && json["value"].get("error").is_none()
                    && json["value"]["ready"] == true
            })
}

fn startup_exit(result: Result<Result<(), RunnerError>, JoinError>) -> RunnerError {
    match result {
        Ok(Ok(())) => RunnerError::RunnerExited,
        Ok(Err(error)) => error,
        Err(_) => RunnerError::TaskFailed,
    }
}

fn startup_exit_with_state(
    result: Result<Result<(), RunnerError>, JoinError>,
    state: PlanState,
) -> RunnerError {
    if let Some(error) = state.failure {
        error
    } else {
        startup_exit(result)
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PlanPhase {
    Starting,
    Running,
    Finished,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct PlanState {
    phase: PlanPhase,
    callbacks: StartupCallbacks,
    automation_waiting: bool,
    authorization_deadline: Option<Instant>,
    failure: Option<RunnerError>,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
struct StartupCallbacks {
    bundle_ready: bool,
    runner_ready: bool,
    ui_initializing: bool,
}

impl PlanState {
    fn starting() -> Self {
        Self {
            phase: PlanPhase::Starting,
            callbacks: StartupCallbacks::default(),
            automation_waiting: false,
            authorization_deadline: None,
            failure: None,
        }
    }
}

fn effective_startup_deadline(state: PlanState, initial: Instant) -> Instant {
    state
        .authorization_deadline
        .map_or(initial, |at| initial.max(at))
}

async fn wait_startup_deadline(
    mut phase: watch::Receiver<PlanState>,
    initial: Instant,
    diagnostic: &mut Vec<u8>,
) -> RunnerError {
    loop {
        let deadline = {
            let state = phase.borrow();
            let deadline = effective_startup_deadline(*state, initial);
            if Instant::now() >= deadline {
                let snapshot = *state;
                drop(state);
                return startup_timeout_error(snapshot, diagnostic);
            }
            deadline
        };
        tokio::select! {
            _ = sleep_until(deadline) => {},
            changed = phase.changed() => {
                if changed.is_err() {
                    return RunnerError::RunnerExited;
                }
            }
        }
    }
}

fn report_startup_failure(
    phase: &watch::Receiver<PlanState>,
    diagnostic: &[u8],
    mut output: impl std::io::Write,
) {
    // A timed-out join can leave an admitted callback about to print progress.
    // Only the listener holds a sender. Never wait longer for diagnostic output.
    if phase.is_closed() && !diagnostic.is_empty() {
        let _ = output.write_all(diagnostic);
    }
}

fn startup_timeout_error(state: PlanState, mut diagnostic: impl std::io::Write) -> RunnerError {
    if let Some(error) = state.failure {
        error
    } else if state.phase == PlanPhase::Starting {
        if state.automation_waiting {
            RunnerError::AuthorizationRequired
        } else {
            let seen = state.callbacks;
            let _ = writeln!(
                diagnostic,
                "handkited: runner_startup_stage=plan_start_unproven bundle_ready={} runner_ready={} ui_initializing={}",
                seen.bundle_ready, seen.runner_ready, seen.ui_initializing
            );
            RunnerError::PlanStartUnproven
        }
    } else {
        RunnerError::StartupTimedOut
    }
}

fn pairing_required(message: &str) -> bool {
    // Match explicit protocol states, never a generic automation wait or timeout.
    [
        "PairingDialogResponsePending",
        "UserDeniedPairing",
        "InvalidHostID",
        "device is not paired",
        "Device is not paired",
    ]
    .iter()
    .any(|state| message.contains(state))
}

fn transport_failure(error: &IdeviceError, fallback: RunnerError) -> RunnerError {
    match error {
        IdeviceError::InvalidHostID => RunnerError::PairingRequired,
        IdeviceError::UnknownErrorType(state) if pairing_required(state) => {
            RunnerError::PairingRequired
        }
        IdeviceError::UnexpectedResponse(message)
            if message == "missing PairRecordData in pair record response"
                || pairing_required(message) =>
        {
            RunnerError::PairingRequired
        }
        _ => fallback,
    }
}

fn initialization_failure(message: &str, automation_waiting: bool) -> RunnerError {
    if pairing_required(message) {
        RunnerError::PairingRequired
    } else if message.contains("Timed out while enabling automation mode") {
        RunnerError::AuthorizationRequired
    } else if automation_waiting
        || message.contains("enabling automation mode")
        || message.contains("com.apple.LocalAuthentication")
    {
        RunnerError::AutomationInitializationFailed
    } else {
        RunnerError::InitializationFailed
    }
}

fn initialization_diagnostic(message: &str, automation_waiting: bool) -> String {
    const DOMAIN: &str = "com.apple.LocalAuthentication";
    let code = message
        .split_once("Error Domain=com.apple.LocalAuthentication Code=")
        .and_then(|(_, suffix)| suffix.split_whitespace().next())
        .filter(|value| value.len() <= 11)
        .and_then(|value| value.parse::<i32>().ok());
    format!(
        "runner_initialization_failure automation_waiting={automation_waiting} local_authentication={} local_authentication_code={code:?}",
        message.contains(DOMAIN),
    )
}

struct PlanListener {
    phase: watch::Sender<PlanState>,
    initial_deadline: Instant,
}

impl XCUITestListener for PlanListener {
    async fn test_bundle_ready(&mut self) -> Result<(), IdeviceError> {
        self.record_callback(|seen| seen.bundle_ready = true);
        Ok(())
    }

    async fn test_runner_ready_with_capabilities(&mut self) -> Result<(), IdeviceError> {
        if self.record_callback(|seen| seen.runner_ready = true) {
            eprintln!("handkited: runner_startup_stage=runner_ready");
        }
        Ok(())
    }

    async fn did_begin_initializing_for_ui_testing(&mut self) -> Result<(), IdeviceError> {
        if self.record_callback(|seen| seen.ui_initializing = true) {
            eprintln!("handkited: runner_startup_stage=ui_initializing");
        }
        Ok(())
    }

    async fn log_message(&mut self, message: &str) -> Result<(), IdeviceError> {
        self.log_debug_message(message).await
    }

    async fn log_debug_message(&mut self, message: &str) -> Result<(), IdeviceError> {
        if pairing_required(message) {
            self.fail(RunnerError::PairingRequired);
            return Ok(());
        }
        if message.contains("Failed to initialize for UI testing") {
            let automation_waiting = self.phase.borrow().automation_waiting;
            eprintln!(
                "handkited: {}",
                initialization_diagnostic(message, automation_waiting)
            );
            self.fail(initialization_failure(message, automation_waiting));
            return Ok(());
        }
        let waiting =
            message.contains("entering wait loop") && message.contains("enabling automation mode");
        let done = message.contains("cleaning up enabling automation mode");
        if waiting || done {
            let mut opened = false;
            let changed = self.phase.send_if_modified(|state| {
                if state.failure.is_some() || state.phase == PlanPhase::Finished {
                    return false;
                }
                let next = !done;
                let now = Instant::now();
                if (state.phase == PlanPhase::Starting
                    && now >= effective_startup_deadline(*state, self.initial_deadline))
                    || (next
                        && state.authorization_deadline.is_none()
                        && state.phase != PlanPhase::Starting)
                {
                    return false;
                }
                let changed = state.automation_waiting != next;
                state.automation_waiting = next;
                if next && state.authorization_deadline.is_none() {
                    state.authorization_deadline = Some(now + AUTHORIZATION_WINDOW);
                    opened = true;
                }
                changed
            });
            if opened {
                eprintln!(
                    "handkited: runner_startup_stage=authorization_required owner_window_seconds={}",
                    AUTHORIZATION_WINDOW.as_secs()
                );
            }
            if changed {
                let stage = if done {
                    "automation_finished"
                } else {
                    "automation_waiting"
                };
                eprintln!("handkited: runner_startup_stage={stage}");
            }
        }
        Ok(())
    }

    async fn did_begin_executing_test_plan(&mut self) -> Result<(), IdeviceError> {
        self.phase.send_if_modified(|state| {
            if self.startup_open(*state) {
                state.phase = PlanPhase::Running;
                true
            } else {
                false
            }
        });
        Ok(())
    }

    async fn did_finish_executing_test_plan(&mut self) -> Result<(), IdeviceError> {
        self.phase.send_if_modified(|state| {
            if state.failure.is_some() || state.phase == PlanPhase::Finished {
                return false;
            }
            state.phase = PlanPhase::Finished;
            true
        });
        Ok(())
    }

    async fn initialization_for_ui_testing_did_fail(
        &mut self,
        description: &str,
    ) -> Result<(), IdeviceError> {
        let automation_waiting = self.phase.borrow().automation_waiting;
        eprintln!(
            "handkited: {}",
            initialization_diagnostic(description, automation_waiting)
        );
        self.fail(initialization_failure(description, automation_waiting));
        Ok(())
    }

    async fn did_fail_to_bootstrap(&mut self, description: &str) -> Result<(), IdeviceError> {
        self.fail(if pairing_required(description) {
            RunnerError::PairingRequired
        } else {
            RunnerError::BootstrapFailed
        });
        Err(IdeviceError::UnexpectedResponse(
            "test runner bootstrap failed".into(),
        ))
    }
}

impl PlanListener {
    // A callback can run after expiry but before the timeout waiter takes its snapshot.
    fn startup_open(&self, state: PlanState) -> bool {
        state.phase == PlanPhase::Starting
            && state.failure.is_none()
            && Instant::now() < effective_startup_deadline(state, self.initial_deadline)
    }

    fn record_callback(&self, record: impl FnOnce(&mut StartupCallbacks)) -> bool {
        let mut accepted = false;
        self.phase.send_if_modified(|state| {
            if self.startup_open(*state) {
                record(&mut state.callbacks);
                accepted = true;
            }
            // Silent update: diagnostic evidence must never wake readiness waiters.
            false
        });
        accepted
    }

    fn fail(&self, error: RunnerError) {
        self.phase.send_if_modified(|state| {
            if state.failure.is_some() || state.phase == PlanPhase::Finished {
                return false;
            }
            state.failure = Some(error);
            true
        });
    }
}

#[cfg(test)]
mod tests;
