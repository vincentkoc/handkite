//! A lossy, device-bound preview. The latest frame never authorizes a tap by itself.
use super::{invalid, require, transport::line};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{io, path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, BufReader},
    process::{Child, ChildStdout, Command},
    sync::watch,
    time::{Instant, timeout},
};

struct Frame {
    jpeg: Arc<[u8]>,
    generation: u64,
    at: Instant,
}

async fn receive(
    stdout: ChildStdout,
    device: String,
    tx: watch::Sender<Option<Frame>>,
) -> io::Result<()> {
    let mut input = BufReader::new(stdout);
    let header = timeout(Duration::from_secs(15), line(&mut input, 8192)).await??;
    require(header.as_deref() == Some(format!("{device}\n").as_bytes()))?;
    let mut generation = 0;
    let mut last: Arc<[u8]> = Arc::from([]);
    loop {
        let jpeg = timeout(Duration::from_secs(5), async {
            let size = input.read_u32().await? as usize;
            require((4..=4 * 1024 * 1024).contains(&size))?;
            let mut buf = vec![0; size];
            input.read_exact(&mut buf).await?;
            Ok::<_, io::Error>(buf)
        })
        .await??;
        if jpeg.as_slice() != last.as_ref() {
            generation += 1;
            last = jpeg.into();
        }
        tx.send(Some(Frame {
            jpeg: last.clone(),
            generation,
            at: Instant::now(),
        }))
        .map_err(|_| invalid())?;
    }
}

pub(super) struct Preview {
    child: Child,
    frames: watch::Receiver<Option<Frame>>,
    sequence: u64,
    bound: Instant,
    sent: Option<(u64, Instant)>,
}

impl Preview {
    pub fn start(dir: &Path, device: &str) -> io::Result<Self> {
        let mut child = Command::new(dir.join("handkite-feed"))
            .args(["--service", "--share-screen"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let (tx, frames) = watch::channel(None);
        tokio::spawn(receive(
            child.stdout.take().ok_or_else(invalid)?,
            device.to_owned(),
            tx,
        ));
        Ok(Self {
            child,
            frames,
            sequence: 0,
            bound: Instant::now(),
            sent: None,
        })
    }

    pub fn bind(&mut self) {
        self.bound = Instant::now();
        self.sent = None;
    }

    pub fn check(&self, id: u64) -> io::Result<()> {
        self.frames.has_changed().map_err(|_| invalid())?;
        let latest = self.frames.borrow();
        let frame = latest.as_ref().ok_or_else(invalid)?;
        let (generation, at) = self.sent.ok_or_else(invalid)?;
        require(
            self.sequence == id
                && frame.generation == generation
                && at.elapsed() <= Duration::from_secs(2)
                && frame.at.elapsed() <= Duration::from_secs(1),
        )
    }

    pub async fn next(&mut self, revision: Option<u64>) -> io::Result<(bool, Value)> {
        loop {
            self.frames.changed().await.map_err(|_| invalid())?;
            let latest = self.frames.borrow_and_update();
            let frame = latest.as_ref().ok_or_else(invalid)?;
            if frame.at < self.bound || frame.at.elapsed() > Duration::from_secs(1) {
                continue;
            }
            let changed = self
                .sent
                .is_some_and(|(generation, _)| generation != frame.generation);
            if self.sent.is_none() || changed {
                self.sequence += 1;
            } else if self
                .sent
                .is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(1))
            {
                continue;
            }
            self.sent = Some((frame.generation, Instant::now()));
            let packet = json!({"type":"frame","revision":revision,"frame_id":self.sequence,"jpeg":STANDARD.encode(&frame.jpeg)});
            return Ok((changed, packet));
        }
    }

    pub async fn close(mut self) -> io::Result<()> {
        self.child.kill().await
    }
}
