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

/// Pull one JPEG at a time. The next request waits for the agent pipe, so
/// backpressure reduces capture work instead of queuing out-of-date frames.
pub(super) struct Adaptive {
    pub due: Instant,
    pub level: u8,
    fast: u8,
    quiet: u8,
    sequence: u64,
    previous: Option<(u8, String)>,
    sent: Instant,
}

impl Adaptive {
    pub fn new() -> Self {
        Self {
            due: Instant::now(),
            level: 1,
            fast: 0,
            quiet: 0,
            sequence: 0,
            previous: None,
            sent: Instant::now(),
        }
    }

    pub fn bind(&mut self) {
        self.previous = None;
        self.quiet = 0;
        self.due = Instant::now();
    }

    pub fn current(&self, id: Option<u64>) -> bool {
        self.previous.is_some()
            && id == Some(self.sequence)
            && self.sent.elapsed() <= Duration::from_secs(2)
    }

    pub fn packet(&mut self, jpeg: String, revision: Option<u64>) -> Option<(bool, Value)> {
        // A change in encoder settings alone must never trigger a tree refresh.
        let comparable = self
            .previous
            .as_ref()
            .filter(|(level, _)| *level == self.level);
        let changed = comparable.is_some_and(|(_, old)| *old != jpeg);
        if comparable.is_none() || changed {
            self.sequence += 1;
            self.quiet = 0;
        } else {
            self.quiet = (self.quiet + 1).min(2);
            if self.sent.elapsed() < Duration::from_secs(1) {
                return None;
            }
        }
        self.sent = Instant::now();
        self.previous = Some((self.level, jpeg));
        Some((
            changed,
            json!({"type":"frame","revision":revision,"frame_id":self.sequence,
            "jpeg":self.previous.as_ref()?.1}),
        ))
    }

    pub fn pace(&mut self, start: Instant, bytes: usize) {
        let cost = start.elapsed();
        // Aim for at most 8 requests/s and roughly 500 KB/s of encoded frames.
        let period =
            Duration::from_millis(125 << self.quiet).max(Duration::from_micros(2 * bytes as u64));
        self.due = start + period;
        if cost > Duration::from_millis(200) || bytes > 125_000 {
            self.level = self.level.saturating_sub(1);
            self.fast = 0;
        } else if cost < Duration::from_millis(100) && bytes < 50_000 && self.quiet == 0 {
            self.fast += 1;
            if self.fast == 4 {
                self.level = (self.level + 1).min(2);
                self.fast = 0;
            }
        } else {
            self.fast = 0;
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn quiet_frames_back_off_and_heartbeat_without_reusing_a_view() {
        let mut stream = Adaptive::new();
        let start = Instant::now();
        let (changed, first) = stream.packet("x".into(), Some(7)).unwrap();
        assert!(!changed);
        for period in [250, 500, 500] {
            assert!(stream.packet("x".into(), Some(7)).is_none());
            stream.pace(start, 1000);
            assert_eq!(stream.due - start, Duration::from_millis(period));
        }
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(stream.packet("x".into(), Some(7)), Some((false, first)));
        assert!(stream.packet("y".into(), Some(7)).unwrap().0);
        stream.bind();
        let (changed, rebound) = stream.packet("y".into(), Some(8)).unwrap();
        assert!(!changed);
        assert_eq!(rebound["revision"], 8);
        assert_eq!(rebound["frame_id"], 3);
    }

    #[tokio::test(start_paused = true)]
    async fn pressure_reduces_size_and_rate_without_a_false_prefetch() {
        let mut stream = Adaptive::new();
        let start = Instant::now();
        stream.packet("x".into(), Some(1));
        stream.pace(start, 150_000);
        assert_eq!(stream.due - start, Duration::from_millis(300));
        assert_eq!(stream.level, 0);
        assert!(!stream.packet("smaller".into(), Some(1)).unwrap().0);
        for _ in 0..4 {
            stream.pace(start, 30_000);
        }
        assert_eq!(stream.level, 1);
        tokio::time::advance(Duration::from_millis(210)).await;
        stream.pace(start, 1000);
        assert_eq!(stream.level, 0);
    }
}
