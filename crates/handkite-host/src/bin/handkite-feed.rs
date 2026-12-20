//! Read-only companion for Handkite Live. A video packet is never a revision.
use handkite_host::{
    host_config::Backend, install_config, service_layout::ServiceLayout, usb::PinnedUsb,
};
use std::io::{self, IsTerminal, Write};
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;

const MAX_JPEG: usize = 4 * 1024 * 1024;
const MAX_HEADER: usize = 4096;
const WDA_MJPEG_PORT: u16 = 9100;
const STALL: Duration = Duration::from_secs(5);

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

// The pinned broadcaster writes a fixed HTTP preamble and length-delimited parts.
// Never scan inside a JPEG for a multipart boundary or attempt to resynchronize.
async fn header(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<String> {
    let mut bytes = Vec::new();
    while bytes.len() < MAX_HEADER {
        let room = MAX_HEADER - bytes.len();
        let n = reader
            .take(room as u64)
            .read_until(b'\n', &mut bytes)
            .await?;
        if n == 0 || !bytes.ends_with(b"\r\n") {
            return Err(invalid());
        }
        if n == 2 {
            return String::from_utf8(bytes).map_err(|_| invalid());
        }
    }
    Err(invalid())
}

async fn start(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<()> {
    let response = header(reader).await?;
    let mut lines = response.lines();
    if lines.next() != Some("HTTP/1.0 200 OK")
        || !lines.any(|line| {
            line.eq_ignore_ascii_case(
                "Content-Type: multipart/x-mixed-replace; boundary=--BoundaryString",
            )
        })
    {
        return Err(invalid());
    }
    Ok(())
}

async fn frame(reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Vec<u8>> {
    let header = header(reader).await?;
    let mut lines = header.lines();
    if lines.next() != Some("--BoundaryString") || lines.next() != Some("Content-type: image/jpeg")
    {
        return Err(invalid());
    }
    let size = lines
        .next()
        .and_then(|line| line.strip_prefix("Content-Length: "))
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| (4..=MAX_JPEG).contains(n))
        .ok_or_else(invalid)?;
    if lines.next() != Some("") || lines.next().is_some() {
        return Err(invalid());
    }
    let mut data = vec![0; size];
    reader.read_exact(&mut data).await?;
    let mut end = [0; 4];
    reader.read_exact(&mut end).await?;
    if !data.starts_with(&[0xff, 0xd8]) || !data.ends_with(&[0xff, 0xd9]) || end != *b"\r\n\r\n" {
        return Err(invalid());
    }
    Ok(data)
}

fn wda_binding(layout: &ServiceLayout) -> io::Result<handkite_core::protocol::DeviceBinding> {
    let config = install_config::load_protected_config(layout).map_err(|_| invalid())?;
    if config.backend() != Backend::Wda {
        return Err(invalid());
    }
    Ok(config.binding().clone())
}

async fn stream() -> io::Result<()> {
    let layout = ServiceLayout::current_account().map_err(|_| invalid())?;
    let binding = wda_binding(&layout)?;
    let usb = PinnedUsb::new(binding.usb_id.clone());
    let provider = usb.provider().await.map_err(|_| invalid())?;
    let device = timeout(STALL, provider.connect(WDA_MJPEG_PORT))
        .await?
        .map_err(|_| invalid())?;
    let mut socket = device.get_socket().ok_or_else(invalid)?;
    timeout(STALL, socket.write_all(b"GET / HTTP/1.0\r\n\r\n")).await??;
    let mut reader = BufReader::new(socket);
    timeout(STALL, start(&mut reader)).await??;
    let mut output = io::stdout().lock();
    writeln!(output, "{}", binding.key.as_str())?;
    loop {
        let jpeg = timeout(STALL, frame(&mut reader)).await??;
        let current = wda_binding(&layout)?;
        if current.key != binding.key || current.usb_id != binding.usb_id {
            return Err(invalid());
        }
        output.write_all(&(jpeg.len() as u32).to_be_bytes())?;
        output.write_all(&jpeg)?;
        output.flush()?;
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if !std::env::args_os()
        .skip(1)
        .eq(["--service", "--share-screen"])
        || io::stdout().is_terminal()
    {
        eprintln!("usage: handkite-feed --service --share-screen (binary output requires a pipe)");
        std::process::exit(2);
    }
    if stream().await.is_err() {
        eprintln!("handkite-feed: USB screen stream unavailable or interrupted");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PART: &[u8] = b"--BoundaryString\r\nContent-type: image/jpeg\r\nContent-Length: 4\r\n\r\n\xff\xd8\xff\xd9\r\n\r\n";

    #[tokio::test]
    async fn fragmented_pinned_stream_keeps_frame_boundaries() {
        let stream = [
            b"HTTP/1.0 200 OK\r\nServer: fixture\r\nContent-Type: multipart/x-mixed-replace; boundary=--BoundaryString\r\n\r\n".as_slice(),
            PART, PART,
        ].concat();
        let mut reader = BufReader::with_capacity(3, stream.as_slice());
        start(&mut reader).await.unwrap();
        for _ in 0..2 {
            assert_eq!(frame(&mut reader).await.unwrap(), [0xff, 0xd8, 0xff, 0xd9]);
        }
        assert!(frame(&mut reader).await.is_err());
    }

    #[tokio::test]
    async fn invalid_or_incomplete_frames_end_the_stream() {
        let mut no_header = PART;
        assert!(start(&mut no_header).await.is_err());
        for body in [
            vec![b'a'; MAX_HEADER + 1],
            PART[..PART.len()-1].to_vec(),
            b"--BoundaryString\r\nContent-type: image/jpeg\r\nContent-Length: 4194305\r\n\r\n".to_vec(),
            b"--BoundaryString\r\nContent-type: image/jpeg\r\nContent-Length: 4\r\nContent-Length: 4\r\n\r\n".to_vec(),
            b"--BoundaryString\r\nContent-type: image/jpeg\r\nContent-Length: 4\r\n\r\noops\r\n\r\n".to_vec(),
        ] {
            assert!(frame(&mut body.as_slice()).await.is_err());
        }
    }
}
