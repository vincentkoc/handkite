use handkite_core::protocol::DeviceKey;
use handkite_host::local_client;
use handkite_host::wire::Request;
use serde_json::json;
use std::io::{self, Read};
use std::path::Path;

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if matches!(args.first().map(String::as_str), Some("client" | "live")) {
        if handkite_host::mcp::client::run(&args).is_err() {
            eprintln!("handkitectl: session stopped. Inspect the device before further input.");
            std::process::exit(2);
        }
        return;
    }
    if let Err(error) = run(&args) {
        eprintln!("handkitectl: {error}");
        std::process::exit(1);
    }
}

const USAGE: &str = "usage: handkitectl --service status|observe | handkitectl (--socket | --wda-socket) PATH (status|observe DEVICE_KEY | request) | handkitectl client|live --help";

fn socket_backend(flag: &str) -> handkite_host::host_config::Backend {
    use handkite_host::host_config::Backend;
    if flag == "--wda-socket" {
        Backend::Wda
    } else {
        Backend::Native
    }
}

fn run(args: &[String]) -> Result<(), String> {
    use handkite_host::{host_config::Backend, install_config, service_layout::ServiceLayout};
    match args {
        [flag, method]
            if flag == "--service" && matches!(method.as_str(), "status" | "observe") =>
        {
            let layout =
                ServiceLayout::current_account().map_err(|_| "service layout unavailable")?;
            let config = install_config::load_protected_config(&layout)?;
            if config.backend() == Backend::Native {
                config.native_target()?;
            }
            summary(
                &layout.socket(),
                config.backend(),
                &config.binding().key,
                method,
            )?;
        }
        [flag, path, method, key]
            if matches!(flag.as_str(), "--socket" | "--wda-socket")
                && matches!(method.as_str(), "status" | "observe") =>
        {
            let key = DeviceKey::new(key).map_err(|_| "invalid device key")?;
            summary(Path::new(path), socket_backend(flag), &key, method)?;
        }
        [flag, path, method]
            if matches!(flag.as_str(), "--socket" | "--wda-socket") && method == "request" =>
        {
            let socket = Path::new(path);
            let mut input = Vec::new();
            io::stdin()
                .take(64 * 1024 + 1)
                .read_to_end(&mut input)
                .map_err(|_| "cannot read request")?;
            if input.len() > 64 * 1024 {
                return Err("request too large".into());
            }
            while matches!(input.last(), Some(b'\n' | b'\r' | b' ' | b'\t')) {
                input.pop();
            }
            let request: Request = serde_json::from_slice(&input).map_err(|_| "invalid request")?;
            if matches!(request, Request::NativeRead { .. }) {
                return Err("use a read method with --socket".into());
            }
            let response = local_client::exchange_for(socket_backend(flag), socket, &input)
                .map_err(|_| "local socket request failed")?;
            println!(
                "{}",
                String::from_utf8(response).map_err(|_| "invalid local response")?
            );
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn summary(
    socket: &Path,
    backend: handkite_host::host_config::Backend,
    key: &DeviceKey,
    method: &str,
) -> Result<(), String> {
    use handkite_host::host_config::Backend;
    use handkite_host::wire::Reply;
    let request = serde_json::to_vec(&json!({"method":method,"device":key}))
        .map_err(|_| "cannot encode request")?;
    let response = local_client::exchange_for(backend, socket, &request)
        .map_err(|_| "local socket request failed")?;
    let reply = serde_json::from_slice::<Reply>(&response).map_err(|_| "invalid local response")?;
    let (source, device, revision, state, details) = match reply {
        Reply::Status { status: s } if method == "status" => {
            (s.backend, s.device, s.revision, s.state, String::new())
        }
        Reply::Observed { observation: o } if method == "observe" => (
            o.backend,
            o.device,
            o.revision,
            o.state,
            format!(
                " tree_nonempty={} screenshot_base64_bytes={}",
                !o.accessibility_tree.is_empty(),
                o.screenshot_base64.len()
            ),
        ),
        Reply::Error { code, .. } => return Err(format!("device error: {code}")),
        _ => return Err("unexpected local response".into()),
    };
    if device != *key || source.unwrap_or(Backend::Wda) != backend {
        return Err("backend or device mismatch".into());
    }
    let lock = serde_json::to_value(state.lock).map_err(|_| "invalid lock state")?;
    let label = match backend {
        Backend::Native => "backend=native read_only=true".to_owned(),
        Backend::Wda => format!("backend=wda wda_ready={}", state.wda_ready),
    };
    println!(
        "{label} revision={} lock={} foreground_app={}{}",
        revision.0,
        lock.as_str().unwrap_or("uncertain"),
        state.foreground_app.as_deref().unwrap_or("none"),
        details
    );
    Ok(())
}
