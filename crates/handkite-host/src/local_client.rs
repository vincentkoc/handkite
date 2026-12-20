use crate::host_config::Backend;
use crate::wire::{NativeRead, Request};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

const MAX_REQUEST: usize = 64 * 1024;
const MAX_RESPONSE: u64 = 16 * 1024 * 1024;

/// Select the native-only wire method before opening the socket. An older
/// daemon must not turn a native read into a WDA capture during an upgrade.
pub fn exchange_for(backend: Backend, socket: &Path, bytes: &[u8]) -> io::Result<Vec<u8>> {
    match backend {
        Backend::Wda => exchange(socket, bytes),
        Backend::Native => exchange(socket, &native_request(bytes)?),
    }
}

pub(crate) fn native_request(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let request = serde_json::from_slice(bytes).map_err(io::Error::other)?;
    let (kind, device) = match request {
        Request::Status { device } => (NativeRead::Status, device),
        Request::Observe { device } => (NativeRead::Observe, device),
        Request::ObserveOutline { device } => (NativeRead::ObserveOutline, device),
        Request::NativeRead {
            kind: NativeRead::Observe | NativeRead::ObserveOutline | NativeRead::ObserveImage,
            format: Some(_),
            ..
        } => return Ok(bytes.to_vec()),
        Request::NativeRead {
            kind: kind @ (NativeRead::Preview { level: 0..=2 } | NativeRead::ObserveTree),
            format: None,
            device,
        } => (kind, device),
        Request::ObserveImage { device } => (NativeRead::ObserveImage, device),
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native read only",
            ));
        }
    };
    serde_json::to_vec(&serde_json::json!({"method":"native_read","kind":kind,"device":device}))
        .map_err(io::Error::other)
}

pub fn exchange(socket: &Path, request: &[u8]) -> io::Result<Vec<u8>> {
    if request.is_empty() || request.len() > MAX_REQUEST || request.contains(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid request frame",
        ));
    }
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(Duration::from_secs(65)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    stream.write_all(request)?;
    stream.write_all(b"\n")?;
    let mut response = Vec::new();
    stream.take(MAX_RESPONSE + 2).read_to_end(&mut response)?;
    if response.len() as u64 > MAX_RESPONSE + 1 || response.pop() != Some(b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid response frame",
        ));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_wire_method_preserves_only_supported_reads() {
        for method in ["status", "observe", "observe_outline", "observe_image"] {
            let input = json!({"method": method, "device": "phone"});
            let encoded = native_request(input.to_string().as_bytes()).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(
                value,
                json!({"method":"native_read","kind":method,"device":"phone"})
            );
            assert!(matches!(
                serde_json::from_slice(&encoded),
                Ok(Request::NativeRead { .. })
            ));
        }
        for input in [
            json!({"method":"observe_targets","device":"phone"}),
            json!({"method":"observe","device":"phone","targets":true}),
            json!({"method":"acquire","owner":"test","ttl_ms":1000}),
            json!({"method":"native_read","kind":"status","device":"phone"}),
        ] {
            assert!(native_request(input.to_string().as_bytes()).is_err());
        }
    }
}
