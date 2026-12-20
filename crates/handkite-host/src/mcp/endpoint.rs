//! Endpoint selection shared by the stdio bridge and embedded client.
use crate::{host_config::Backend, install_config, mcp, service_layout::ServiceLayout};
use handkite_core::protocol::DeviceKey;
use std::path::{Path, PathBuf};

pub enum Endpoint<'a> {
    Service,
    Explicit {
        socket: &'a str,
        device: &'a str,
        backend: Backend,
    },
}

pub fn capabilities_for(
    backend: Backend,
    requested: mcp::Capabilities,
) -> Result<mcp::Capabilities, &'static str> {
    match (backend, requested) {
        (Backend::Native, mcp::Capabilities::Observation) => {
            Ok(mcp::Capabilities::NativeObservation)
        }
        (Backend::Native, _) => Err("Handkite Runner supports observation only"),
        (Backend::Wda, requested) => Ok(requested),
    }
}

pub fn resolve_endpoint(endpoint: Endpoint<'_>) -> Result<(PathBuf, DeviceKey, Backend), String> {
    match endpoint {
        Endpoint::Service => {
            let layout =
                ServiceLayout::current_account().map_err(|_| "service layout unavailable")?;
            let config = install_config::load_protected_config(&layout)
                .map_err(|_| "protected service configuration unavailable")?;
            if config.backend() == Backend::Native {
                config.native_target()?;
            }
            Ok((
                layout.socket(),
                config.binding().key.clone(),
                config.backend(),
            ))
        }
        Endpoint::Explicit {
            socket,
            device,
            backend,
        } => {
            let path = Path::new(socket);
            if !path.is_absolute() {
                return Err("socket path must be absolute".into());
            }
            let key = DeviceKey::new(device).map_err(|_| "invalid device key")?;
            Ok((path.to_path_buf(), key, backend))
        }
    }
}

pub fn parse_capabilities(args: &[String]) -> Result<mcp::Capabilities, String> {
    match args {
        [] => Ok(mcp::Capabilities::Observation),
        [flag, value] if flag == "--capabilities" => match value.as_str() {
            "observation" => Ok(mcp::Capabilities::Observation),
            "navigation" => Ok(mcp::Capabilities::Navigation),
            "observation,navigation" => Ok(mcp::Capabilities::ObservationAndNavigation),
            "observation,navigation,interaction" => {
                Ok(mcp::Capabilities::ObservationNavigationInteraction)
            }
            _ => Err("invalid capabilities".into()),
        },
        _ => Err("invalid capability option".into()),
    }
}
