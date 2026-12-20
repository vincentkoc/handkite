use handkite_core::controller::{Controller, DeviceAdapter};
use handkite_core::protocol::{DeviceBinding, DeviceKey, HardwareId};
use handkite_host::host_config::{Backend, HostConfig};
use handkite_host::native;
use handkite_host::service_layout::ServiceLayout;
use handkite_host::service_lock::ServiceLock;
use handkite_host::wda_adapter::WdaAdapter;
use handkite_host::{device_health, host_config, install_config, local_socket};
use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

#[path = "handkited/signals.rs"]
mod signals;

const USAGE: &str = "usage: handkited [--service | --owned-wda | --borrowed-wda] | handkited --check-service-layout | handkited --check --config FILE | handkited --config SERVICE_CONFIG --socket-dir SERVICE_RUNTIME";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DaemonMode {
    Configured,
    Borrowed,
    Owned,
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match run(
        &args,
        device_health::inspect,
        serve,
        std::io::stdout().lock(),
    ) {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("handkited: {error}");
            ExitCode::from(2)
        }
    }
}

fn run(
    args: &[OsString],
    inspect: impl FnOnce(HardwareId) -> device_health::DeviceHealth,
    serve: impl FnOnce(ServiceLayout, DaemonMode) -> Result<(), String>,
    output: impl Write,
) -> Result<u8, String> {
    run_with_layout_check(args, inspect, serve, check_service_layout, output)
}

fn run_with_layout_check(
    args: &[OsString],
    inspect: impl FnOnce(HardwareId) -> device_health::DeviceHealth,
    serve: impl FnOnce(ServiceLayout, DaemonMode) -> Result<(), String>,
    check_layout: impl FnOnce(&ServiceLayout) -> Result<(), String>,
    mut output: impl Write,
) -> Result<u8, String> {
    let (mode, supplied_paths) = match args {
        [flag] if flag == "--check-service-layout" => {
            let layout =
                ServiceLayout::current_account().map_err(|_| "service layout unavailable")?;
            check_layout(&layout)?;
            writeln!(output, "service_layout=ready").map_err(|_| "cannot write layout result")?;
            return Ok(0);
        }
        [check, flag, file] if check == "--check" && flag == "--config" => {
            let config = host_config::load_config(Path::new(file)).map_err(str::to_owned)?;
            if config.backend() == Backend::Native {
                let status = device_health::native_status(&config)?;
                writeln!(output, "{status}").map_err(|_| "cannot write health result")?;
                return Ok(0);
            }
            let health = inspect(config.binding().usb_id.clone());
            serde_json::to_writer(&mut output, &health)
                .map_err(|_| "cannot write health result")?;
            writeln!(output).map_err(|_| "cannot write health result")?;
            return Ok(u8::from(!health.observation_ready()));
        }
        [] => (DaemonMode::Configured, None),
        [flag] if flag == "--service" => (DaemonMode::Configured, None),
        [flag] if flag == "--borrowed-wda" => (DaemonMode::Borrowed, None),
        [flag] if flag == "--owned-wda" => (DaemonMode::Owned, None),
        [flag, file, socket, directory] if flag == "--config" && socket == "--socket-dir" => (
            DaemonMode::Configured,
            Some((Path::new(file), Path::new(directory))),
        ),
        _ => return Err(USAGE.into()),
    };
    let layout = ServiceLayout::current_account().map_err(|_| "service layout unavailable")?;
    if let Some((config, runtime)) = supplied_paths
        && (config != layout.config_file() || runtime != layout.runtime_directory())
    {
        return Err("daemon requires the fixed service configuration and runtime paths".into());
    }
    serve(layout, mode)?;
    Ok(0)
}

fn check_service_layout(layout: &ServiceLayout) -> Result<(), String> {
    layout
        .validate_existing_directories()
        .map_err(|_| "unsafe service layout")?;
    let config = install_config::load_protected_config(layout)
        .map_err(|_| "protected service configuration unavailable")?;
    config.check_service_runner().map_err(str::to_owned)
}

fn serve(layout: ServiceLayout, mode: DaemonMode) -> Result<(), String> {
    let _signals = signals::ShutdownSignals::install().map_err(str::to_owned)?;
    let owner =
        Arc::new(ServiceLock::acquire(layout).map_err(|_| "cannot acquire service ownership")?);
    if signals::requested() {
        return Ok(());
    }
    load_before_serving(
        owner.layout(),
        install_config::load_protected_config,
        |config| {
            let selected = select(&config, mode)?;
            bind_before_start(
                || {
                    local_socket::bind_service(&owner)
                        .map_err(|_| "cannot bind protected socket".into())
                },
                |listener| {
                    if signals::requested() {
                        return Ok(());
                    }
                    let binding = config.binding().clone();
                    match selected {
                        Backend::Native => serve_native(&config, Arc::clone(&owner), listener),
                        Backend::Wda => {
                            let adapter = if mode == DaemonMode::Borrowed {
                                WdaAdapter::new(binding.usb_id.clone())
                                    .map_err(|_| "cannot initialize pinned WDA adapter")?
                            } else {
                                let id = config
                                    .selected_wda_runner_bundle_id()
                                    .ok_or("owned WDA requires a protected runner ID")?;
                                let lock = Arc::clone(&owner);
                                WdaAdapter::new_owned(
                                    binding.usb_id.clone(),
                                    id,
                                    signals::requested,
                                    move || lock.validate_current().is_ok(),
                                )
                                .map_err(|error| {
                                    format!("cannot start owned WDA: {}", error.message())
                                })?
                            };
                            serve_adapter(binding, adapter, listener)
                        }
                    }
                },
            )
        },
    )
}

fn select(config: &HostConfig, mode: DaemonMode) -> Result<Backend, &'static str> {
    if mode != DaemonMode::Configured && config.backend() != Backend::Wda {
        return Err("WDA flags require backend explicitly set to wda in the protected config");
    }
    if mode != DaemonMode::Borrowed {
        config.check_service_runner()?;
    }
    Ok(config.backend())
}

fn serve_native(
    config: &HostConfig,
    owner: Arc<ServiceLock>,
    listener: local_socket::ServiceListener<'_>,
) -> Result<(), String> {
    let service = match native::Service::start(config, owner, signals::requested) {
        Ok(service) => service,
        Err(_) if signals::requested() => return Ok(()),
        Err(error) => return Err(format!("cannot start Handkite Runner: {error}")),
    };
    eprintln!("handkited ready backend=native");
    let result = listener.serve_until(&service, || signals::requested() || service.is_finished());
    let lost = service.is_finished();
    service
        .shutdown()
        .map_err(|error| format!("Handkite Runner cleanup failed: {error}"))?;
    if signals::requested() {
        Ok(())
    } else if lost {
        Err("native_session_ended".into())
    } else {
        result.map_err(|_| "local socket failed".into())
    }
}

fn bind_before_start<T>(
    bind: impl FnOnce() -> Result<T, String>,
    start: impl FnOnce(T) -> Result<(), String>,
) -> Result<(), String> {
    start(bind()?)
}

fn serve_adapter(
    binding: DeviceBinding,
    adapter: WdaAdapter,
    listener: local_socket::ServiceListener<'_>,
) -> Result<(), String> {
    let key = binding.key.clone();
    let liveness = adapter.runner_liveness();
    let controller = Controller::new(binding, adapter, 5000, 5000);
    serve_controller(
        controller,
        &key,
        signals::requested,
        || liveness.as_ref().is_some_and(|runner| runner.is_finished()),
        |controller, should_stop| {
            listener
                .serve_until(controller, should_stop)
                .map_err(|_| "local socket failed".into())
        },
    )
}

fn serve_controller<A: DeviceAdapter>(
    controller: Controller<A>,
    key: &DeviceKey,
    shutdown: impl Fn() -> bool,
    runner_exited: impl Fn() -> bool,
    serve: impl FnOnce(&Controller<A>, &dyn Fn() -> bool) -> Result<(), String>,
) -> Result<(), String> {
    let should_stop = || shutdown() || runner_exited();
    let result = (|| {
        if should_stop() {
            return Ok(());
        }
        // Readiness proves the owned transport, not a stable application screen.
        // Image observation cannot seed a revision for later input admission.
        let ready = controller.observe_image(key);
        if should_stop() {
            return Ok(());
        }
        ready.map_err(|error| format!("pinned device is not ready: {error:?}"))?;
        eprintln!("handkited ready");
        serve(&controller, &should_stop)
    })();
    // Cleanup itself finishes the task, so capture unexpected loss before Drop.
    let lost_runner = runner_exited();
    drop(controller);
    if shutdown() {
        Ok(())
    } else if lost_runner {
        Err("owned_runner_exited".into())
    } else {
        result
    }
}

fn load_before_serving<T>(
    layout: &ServiceLayout,
    load: impl FnOnce(&ServiceLayout) -> Result<T, &'static str>,
    serve: impl FnOnce(T) -> Result<(), String>,
) -> Result<(), String> {
    let binding = load(layout).map_err(str::to_owned)?;
    serve(binding)
}

#[cfg(test)]
#[path = "handkited/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "handkited/recovery_tests.rs"]
mod recovery_tests;
