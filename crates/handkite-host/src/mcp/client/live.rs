use super::{
    Options,
    driver::Driver,
    invalid, object, require,
    video::{Adaptive, Preview},
    view::{Session, Step, tap},
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::VecDeque, io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    app: String,
    path: VecDeque<String>,
    expect: String,
}

pub(super) enum Task {
    Goal(Option<String>),
    Local(Plan),
}

pub(super) async fn tasks(opt: &Options<'_>) -> io::Result<Vec<Task>> {
    let Some(many) = opt.tasks else {
        return Ok(vec![Task::Goal(None)]);
    };
    let mut input = BufReader::new(tokio::io::stdin());
    let mut tasks = Vec::new();
    loop {
        let mut raw = Vec::new();
        if (&mut input).take(16385).read_until(b'\n', &mut raw).await? == 0 {
            break;
        }
        let line = std::str::from_utf8(&raw).map_err(|_| invalid())?;
        let goal = line.trim();
        require(
            tasks.len() < 100
                && line.chars().count() <= 4096
                && (1..=4095).contains(&goal.chars().count()),
        )?;
        tasks.push(if opt.local {
            // Serde also accepts positional arrays for a struct. Paths require an object.
            require(goal.starts_with('{'))?;
            let plan: Plan = serde_json::from_str(goal)?;
            require(
                plan.path.len() <= 100
                    && plan
                        .path
                        .iter()
                        .chain([&plan.app, &plan.expect])
                        .all(|s| !s.trim().is_empty() && s.chars().count() <= 256),
            )?;
            Task::Local(plan)
        } else {
            Task::Goal(Some(goal.to_owned()))
        });
        if !many {
            break;
        }
    }
    require(!tasks.is_empty())?;
    Ok(tasks)
}

impl Plan {
    async fn follow(
        &mut self,
        view: &mut Value,
        session: &mut Session,
        phone: &mut Driver<'_>,
    ) -> io::Result<bool> {
        loop {
            require(view["app"] == self.app && session.remaining >= self.path.len() as u64)?;
            let label = self.path.front().unwrap_or(&self.expect);
            let mut matches = view["targets"]
                .as_array()
                .ok_or_else(invalid)?
                .iter()
                .filter(|row| row["label"] == *label);
            let Some(row) = matches.next() else {
                return Ok(false);
            };
            if matches.next().is_some() {
                return Ok(false);
            }
            if self.path.is_empty() {
                return Ok(true);
            }
            let step = tap(view, row["target_id"].as_str().ok_or_else(invalid)?)?;
            *view = session.read(phone, step).await?;
            self.path.pop_front();
        }
    }
}

enum Capture {
    Command(Value),
    Image(String),
}

struct Agent {
    proc: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    partial: Vec<u8>,
    video: Option<Preview>,
    native_video: Option<Adaptive>,
    prefetch: bool,
}

async fn send(input: &mut ChildStdin, event: &Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(event)?;
    bytes.push(b'\n');
    timeout(Duration::from_secs(2), input.write_all(&bytes)).await?
}

async fn frame(preview: &mut Option<Preview>, revision: Option<u64>) -> io::Result<(bool, Value)> {
    match preview {
        Some(v) => v.next(revision).await,
        None => std::future::pending().await,
    }
}

// read_until is cancellation safe. A video event or prefetch may interrupt a
// partial command. Retain its bytes and validate the original view ID.
async fn proposal(output: &mut BufReader<ChildStdout>, partial: &mut Vec<u8>) -> io::Result<Value> {
    let room = 8192 - partial.len();
    output.take(room as u64).read_until(b'\n', partial).await?;
    require(partial.last() == Some(&b'\n'))?;
    let value = object(partial)?;
    partial.clear();
    Ok(value)
}

impl Agent {
    fn start(opt: &Options<'_>, session: &Session) -> io::Result<Self> {
        let (program, args) = opt.agent.split_first().ok_or_else(invalid)?;
        let mut proc = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let input = proc.stdin.take().ok_or_else(invalid)?;
        let output = BufReader::new(proc.stdout.take().ok_or_else(invalid)?);
        let video = if opt.video && !session.native {
            let dir = match &opt.bin_dir {
                Some(dir) => dir.clone(),
                None => std::env::current_exe()?
                    .parent()
                    .ok_or_else(invalid)?
                    .to_owned(),
            };
            Some(Preview::start(&dir, &session.device)?)
        } else {
            None
        };
        Ok(Self {
            proc,
            input,
            output,
            partial: vec![],
            video,
            native_video: (opt.video && session.native).then(Adaptive::new),
            prefetch: opt.prefetch,
        })
    }

    async fn close(mut self) -> io::Result<()> {
        drop(self.input);
        if let Some(video) = self.video {
            video.close().await?;
        }
        let drain = async {
            tokio::io::copy(&mut self.output, &mut tokio::io::sink()).await?;
            self.proc.wait().await
        };
        if timeout(Duration::from_secs(2), drain).await.is_err() {
            self.proc.kill().await?;
        }
        Ok(())
    }

    async fn advance(
        &mut self,
        session: &mut Session,
        phone: &mut Driver<'_>,
        step: Step,
    ) -> io::Result<Value> {
        if let Some(video) = &mut self.video {
            video.bind();
        }
        let read = session.read(phone, step);
        tokio::pin!(read);
        loop {
            tokio::select! {
                biased;
                result = &mut read => return result,
                packet = frame(&mut self.video, None) => send(&mut self.input, &packet?.1).await?,
            }
        }
    }

    async fn drive(
        &mut self,
        session: &mut Session,
        phone: &mut Driver<'_>,
        mut view: Value,
        goal: Option<String>,
        more: bool,
    ) -> io::Result<bool> {
        let mut hello = json!({"type":"hello","version":1,"video":self.video.is_some() || self.native_video.is_some(),"goal":goal});
        if more {
            hello["more"] = json!(true);
        }
        send(&mut self.input, &hello).await?;
        let mut superseded = None;
        let mut prefetched = false;
        loop {
            let mut bytes = [0u8; 16];
            SystemRandom::new()
                .fill(&mut bytes)
                .map_err(|_| invalid())?;
            let id = format!("{:032x}", u128::from_be_bytes(bytes));
            view["view_id"] = json!(id);
            if let Some(video) = &mut self.video {
                video.bind();
            }
            if let Some(stream) = &mut self.native_video {
                stream.bind();
            }
            send(&mut self.input, &view).await?;
            let step = loop {
                let native = self
                    .native_video
                    .as_mut()
                    .filter(|_| view.get("foreground").is_none());
                let cmd = tokio::select! {
                    biased;
                    reply = proposal(&mut self.output, &mut self.partial) => reply?,
                    stream = async {
                        match native {
                            Some(stream) => {
                                tokio::time::sleep_until(stream.due).await;
                                stream
                            }
                            None => std::future::pending().await,
                        }
                    } => {
                        let start = tokio::time::Instant::now();
                        let app = view["app"].as_str().ok_or_else(invalid)?;
                        // Finish the serial RPC even when a proposal arrives during
                        // capture. A frame the agent has never seen cannot supersede
                        // the last published frame. Runner rechecks the bound view.
                        let event = if session.attended.is_some() {
                            let capture = super::attended::preview(phone,stream.level);
                            tokio::pin!(capture);
                            tokio::select! {
                                biased;
                                reply = proposal(&mut self.output, &mut self.partial) => {
                                    capture.await?;
                                    Capture::Command(reply?)
                                }
                                image = &mut capture => Capture::Image(image?),
                            }
                        } else { Capture::Image(phone.transport.preview(&session.device, app, stream.level).await?) };
                        match event {
                            Capture::Command(command) => command,
                            Capture::Image(image) => {
                                let bytes = image.len();
                                if let Some((changed, packet)) = stream.packet(image, session.revision) {
                                    if self.prefetch && !prefetched && changed && session.remaining > 1 {
                                        superseded = Some(id);
                                        prefetched = true;
                                        break Step::Refresh;
                                    }
                                    send(&mut self.input, &packet).await?;
                                }
                                stream.pace(start, bytes);
                                continue;
                            }
                        }
                    }
                    packet = frame(&mut self.video, session.revision) => {
                        let (changed, packet) = packet?;
                        if self.prefetch && !prefetched && changed && session.remaining > 1 {
                            superseded = Some(id);
                            prefetched = true;
                            break Step::Refresh;
                        }
                        send(&mut self.input, &packet).await?;
                        continue;
                    }
                };
                if cmd == json!({"type":"stop"}) {
                    return Ok(true);
                }
                if more && cmd == json!({"type":"next","view_id":id}) {
                    return Ok(false);
                }
                let kind = cmd["type"].as_str().ok_or_else(invalid)?;
                // At most one in-flight command may refer to the replaced view.
                if superseded
                    .as_ref()
                    .is_some_and(|old: &String| cmd["view_id"] == *old)
                    && matches!(kind, "tap" | "refresh" | "status")
                {
                    superseded = None;
                    continue;
                }
                require(
                    cmd["view_id"] == id
                        && cmd["revision"].as_u64() == session.revision
                        && session.remaining > 0,
                )?;
                let count = cmd.as_object().ok_or_else(invalid)?.len();
                if session.attended.is_some() && kind != "refresh" {
                    match &self.native_video {
                        Some(video) if view.get("foreground").is_none() => {
                            require(video.current(cmd["frame_id"].as_u64()))?;
                        }
                        _ => require(cmd.get("frame_id").is_none())?,
                    }
                    prefetched = false;
                    superseded = None;
                    break super::attended::input(&view, &cmd)?;
                }
                break match kind {
                    "refresh" if count == 3 => Step::Refresh,
                    "status" if count == 3 => Step::Status,
                    "tap" if count == 4 + usize::from(self.video.is_some()) => {
                        if let Some(video) = &self.video {
                            video.check(cmd["frame_id"].as_u64().ok_or_else(invalid)?)?;
                        }
                        prefetched = false;
                        superseded = None;
                        tap(&view, cmd["target_id"].as_str().ok_or_else(invalid)?)?
                    }
                    _ => return Err(invalid()),
                };
            };
            view = self.advance(session, phone, step).await?;
        }
    }
}

pub(super) async fn run(
    phone: &mut Driver<'_>,
    opt: &Options<'_>,
    tasks: Vec<Task>,
) -> io::Result<()> {
    let mut session = Session::start(phone, opt).await?;
    let mut agent = None;
    let mut status = "path_matched";
    let count = tasks.len();
    for (index, task) in tasks.into_iter().enumerate() {
        let mut view = session.read(phone, Step::Refresh).await?;
        let goal = match task {
            Task::Goal(goal) => goal,
            Task::Local(mut plan) => {
                if plan.follow(&mut view, &mut session, phone).await? {
                    continue;
                }
                Some(serde_json::to_string(&plan)?)
            }
        };
        if agent.is_none() {
            agent = Some(Agent::start(opt, &session)?);
        }
        let current = agent.as_mut().ok_or_else(invalid)?;
        if current
            .drive(&mut session, phone, view, goal, index + 1 < count)
            .await?
        {
            status = "agent_stopped";
            break;
        }
    }
    if let Some(agent) = agent {
        agent.close().await?;
    }
    if session.attended.is_some() {
        super::attended::disconnect(phone).await?;
    }
    let mut result =
        serde_json::to_vec(&json!({"status":status,"steps":opt.limit-session.remaining}))?;
    result.push(b'\n');
    let mut out = tokio::io::stdout();
    out.write_all(&result).await?;
    out.flush().await
}
