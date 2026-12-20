//! One request at a time on an authenticated, per-launch HKR1 connection.
use super::{Fault, MAX_JSON, MAX_PNG, Reply};
use handkite_core::protocol::ImageFormat;
use ring::{aead, hkdf};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{Duration, timeout};

const TAG: usize = 16;
const MAX_FRAME: usize = 4 + MAX_JSON + MAX_PNG + TAG;
const GREETING_TIMEOUT: Duration = Duration::from_secs(3);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
pub(super) enum Read {
    Hello,
    Status,
    Preview(u8),
    Outline(ImageFormat),
    Tree,
    Shutdown,
}

impl Read {
    fn packet(self, id: u64) -> Vec<u8> {
        let fields = match self {
            Self::Hello => r#""op":"hello""#,
            Self::Status => r#""op":"status""#,
            Self::Preview(level) => &format!(r#""op":"preview","level":{level}"#),
            Self::Outline(ImageFormat::Png) => r#""op":"observe","mode":"outline""#,
            Self::Outline(ImageFormat::Jpeg) => {
                r#""op":"observe","mode":"outline","format":"jpeg""#
            }
            Self::Tree => r#""op":"observe","mode":"tree""#,
            Self::Shutdown => r#""op":"shutdown""#,
        };
        format!(r#"{{"v":1,"id":{id},{fields}}}"#).into_bytes()
    }
}

pub(super) struct Channel<S> {
    socket: S,
    send: aead::LessSafeKey,
    receive: aead::LessSafeKey,
    next: Option<u64>,
}

fn key(prk: &hkdf::Prk, info: &[u8]) -> Result<aead::LessSafeKey, Fault> {
    let label = [info];
    let material = prk
        .expand(&label, &aead::CHACHA20_POLY1305)
        .map_err(|_| Fault::Protocol)?;
    Ok(aead::LessSafeKey::new(material.into()))
}

fn nonce(id: u64) -> aead::Nonce {
    let mut bytes = [0u8; 12];
    bytes[4..].copy_from_slice(&(id - 1).to_be_bytes());
    aead::Nonce::assume_unique_for_key(bytes)
}

impl<S: AsyncRead + AsyncWrite + Unpin> Channel<S> {
    pub(super) async fn open(mut socket: S, secret: &[u8; 32]) -> Result<Self, Fault> {
        let mut greeting = [0u8; 36];
        timeout(GREETING_TIMEOUT, socket.read_exact(&mut greeting))
            .await
            .map_err(|_| Fault::Transport)??;
        if &greeting[..4] != b"HKR1" {
            return Err(Fault::Protocol);
        }
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &greeting[4..]).extract(secret);
        Ok(Self {
            socket,
            send: key(&prk, b"HKR1/request")?,
            receive: key(&prk, b"HKR1/reply")?,
            next: Some(1),
        })
    }

    pub(super) fn is_closed(&self) -> bool {
        self.next.is_none()
    }

    pub(super) async fn exchange(&mut self, op: Read) -> Result<(Reply, Vec<u8>), Fault> {
        // Removing the sequence number first also makes a cancelled future terminal.
        let id = self.next.take().ok_or(Fault::Transport)?;
        let (reply, png) = timeout(RESPONSE_TIMEOUT, self.record(op, id))
            .await
            .map_err(|_| Fault::Transport)??;
        reply.check(op, id, png.len())?;
        if !matches!(op, Read::Shutdown) && !reply.terminal() {
            self.next = id.checked_add(1);
        }
        if let Some(reason) = &reply.error {
            return Err(Fault::refusal(reason));
        }
        Ok((reply, png))
    }

    async fn record(&mut self, op: Read, id: u64) -> Result<(Reply, Vec<u8>), Fault> {
        let mut packet = op.packet(id);
        let length = ((packet.len() + TAG) as u32).to_be_bytes();
        self.send
            .seal_in_place_append_tag(nonce(id), aead::Aad::from(length), &mut packet)
            .map_err(|_| Fault::Protocol)?;
        self.socket.write_all(&length).await?;
        self.socket.write_all(&packet).await?;
        self.socket.flush().await?;

        let n = self.socket.read_u32().await?;
        if !(TAG + 4..=MAX_FRAME).contains(&(n as usize)) {
            return Err(Fault::Protocol);
        }
        let mut frame = vec![0; n as usize];
        self.socket.read_exact(&mut frame).await?;
        let payload = self
            .receive
            .open_in_place(nonce(id), aead::Aad::from(n.to_be_bytes()), &mut frame)
            .map_err(|_| Fault::Protocol)?;
        let header = u32::from_be_bytes(payload[..4].try_into().unwrap()) as usize;
        if !(1..=MAX_JSON).contains(&header) || header > payload.len() - 4 {
            return Err(Fault::Protocol);
        }
        let reply = serde_json::from_slice(&payload[4..4 + header]).map_err(|_| Fault::Protocol)?;
        let end = payload.len();
        frame.copy_within(4 + header..end, 0);
        frame.truncate(end - 4 - header);
        Ok((reply, frame))
    }
}
