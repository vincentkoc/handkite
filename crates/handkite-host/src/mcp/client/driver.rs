use super::{
    invalid, require,
    transport::{Transport, line},
};
use serde_json::{Value, json};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::{
    collections::{HashMap, HashSet},
    io,
    time::Instant,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::unix::pipe,
};

// dup shares file status flags with the caller. Tokio sets O_NONBLOCK
// when it registers a pipe. Restore only that bit, including on cancellation.
struct RestoreBlocking<'a>(BorrowedFd<'a>);

impl<'a> RestoreBlocking<'a> {
    fn capture(fd: BorrowedFd<'a>) -> io::Result<Option<Self>> {
        // SAFETY: F_GETFL takes no third argument and the descriptor is borrowed.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((flags & libc::O_NONBLOCK == 0).then_some(Self(fd)))
    }
}

impl Drop for RestoreBlocking<'_> {
    fn drop(&mut self) {
        let fd = self.0.as_raw_fd();
        // SAFETY: the descriptor remains borrowed. F_SETFL accepts an integer mask.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags >= 0 && flags & libc::O_NONBLOCK != 0 {
                libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct State {
    pub control: bool,
    pub revision: Option<u64>,
    pub target_revision: Option<u64>,
    pub targets: Vec<Value>,
    alert: Option<u64>,
}

fn id(row: &Value) -> io::Result<&str> {
    row["target_id"].as_str().ok_or_else(invalid)
}

impl State {
    fn clear_targets(&mut self) {
        self.target_revision = None;
        self.targets.clear();
    }

    fn inventory(&mut self, p: &Value, revision: u64) -> io::Result<()> {
        let rows = if let Some(rows) = p.get("targets") {
            let rows = rows.as_array().ok_or_else(invalid)?;
            require(rows.len() <= 2048)?;
            rows.clone()
        } else {
            let delta = &p["targets_delta"];
            require(
                self.target_revision.is_some()
                    && delta["base_revision"].as_u64() == self.target_revision,
            )?;
            let mut rows = std::mem::take(&mut self.targets);
            let mut index = HashMap::new();
            for (i, row) in rows.iter().enumerate() {
                index.insert(id(row)?.to_owned(), i);
            }
            let list = |name: &str| {
                delta[name]
                    .as_array()
                    .filter(|v| v.len() <= 2048)
                    .ok_or_else(invalid)
            };
            for key in list("removed")? {
                let i = index
                    .remove(key.as_str().ok_or_else(invalid)?)
                    .ok_or_else(invalid)?;
                rows[i] = Value::Null;
            }
            for row in list("changed")? {
                let i = index.remove(id(row)?).ok_or_else(invalid)?;
                rows[i] = row.clone();
            }
            rows.retain(|v| !v.is_null());
            rows.extend_from_slice(list("added")?);
            rows
        };
        require(rows.len() <= 2048)?;
        let mut seen = HashSet::new();
        for row in &rows {
            require(seen.insert(id(row)?))?;
        }
        self.targets = rows;
        self.target_revision = Some(revision);
        Ok(())
    }

    fn arguments(&mut self, tool: &str, args: &mut Value) -> io::Result<()> {
        require(tool.starts_with("handkite_") && args.is_object())?;
        let alert = self.alert.take();
        if matches!(tool, "handkite_observe_alert" | "handkite_tap_alert") {
            self.revision = None;
            self.clear_targets();
            if tool == "handkite_tap_alert" {
                require(self.control)?;
                if args.get("expected_revision").is_none() {
                    args["expected_revision"] = json!(alert.ok_or_else(invalid)?);
                }
            }
            return Ok(());
        }
        if matches!(
            tool,
            "handkite_status" | "handkite_acquire_control" | "handkite_release_control"
        ) {
            return Ok(());
        }
        let observe = tool == "handkite_observe";
        if !observe {
            require(self.control)?;
            if args.get("expected_revision").is_none() {
                args["expected_revision"] = json!(self.revision.ok_or_else(invalid)?);
            }
            if matches!(
                tool,
                "handkite_step" | "handkite_tap_element" | "handkite_text_element"
            ) {
                return Ok(());
            }
        }
        if (observe && args == &json!({})) || (!observe && args.get("response").is_none()) {
            let mut options =
                json!({"tree_format":if self.control{"elements"}else{"outline"},"image":"omit"});
            if let Some(revision) = self.revision {
                options["since_revision"] = json!(revision);
            }
            if observe {
                *args = options
            } else {
                args["response"] = options
            }
        }
        if observe
            && args["targets"] == true
            && args.get("since_revision").is_none()
            && let Some(r) = self.target_revision
        {
            args["since_revision"] = json!(r);
        }
        Ok(())
    }

    fn update(&mut self, tool: &str, p: &Value) -> io::Result<()> {
        if matches!(tool, "handkite_observe_alert" | "handkite_tap_alert") {
            if tool == "handkite_observe_alert"
                && p["revision_scope"] == "alert"
                && p["alert"].is_object()
            {
                self.alert = p["revision"].as_u64();
            }
            return Ok(());
        }
        if let Some(control) = p["control"].as_str() {
            self.control = control == "acquired";
        }
        let mut meta = &p.get("observation").unwrap_or(p)["metadata"];
        if meta.is_null() {
            meta = &p["after"];
        }
        if p["revision_scope"] == "read_only" || meta["revision_scope"] == "read_only" {
            *self = Self::default();
            return Ok(());
        }
        let revision = meta.get("revision").unwrap_or(&p["revision"]).as_u64();
        if revision.is_some()
            || !matches!(
                tool,
                "handkite_status" | "handkite_acquire_control" | "handkite_release_control"
            )
        {
            self.revision = revision;
        }
        if p["target_only"] == true
            && let Some(r) = revision
        {
            self.inventory(p, r)?;
        }
        if p["revision_scope"] == "navigation"
            || meta["revision_scope"] == "navigation"
            || !matches!(
                tool,
                "handkite_status"
                    | "handkite_observe"
                    | "handkite_step"
                    | "handkite_tap_element"
                    | "handkite_text_element"
            )
        {
            self.clear_targets();
        }
        Ok(())
    }
}

pub(super) struct Reply {
    pub result: Value,
    pub elapsed_ms: u64,
    text: Option<Value>,
}
impl Reply {
    pub fn payload(&self) -> &Value {
        self.text
            .as_ref()
            .unwrap_or(&self.result["structuredContent"])
    }
}

pub(super) struct Driver<'a> {
    pub transport: &'a mut Transport,
    pub state: State,
}

impl Driver<'_> {
    // All errors terminate the enclosing session. Never advance a script past
    // an uncertain exchange or infer success from an action acknowledgement.
    pub async fn call(&mut self, tool: &str, mut args: Value) -> io::Result<Reply> {
        self.state.arguments(tool, &mut args)?;
        let start = Instant::now();
        let result = self
            .transport
            .rpc("tools/call", json!({"name":tool,"arguments":args}))
            .await?;
        let elapsed_ms = (start.elapsed().as_secs_f64() * 1000.).round() as u64;
        let text =
            if result["structuredContent"].is_null() && result["content"][0]["type"] == "text" {
                result["content"][0]["text"]
                    .as_str()
                    .and_then(|s| serde_json::from_str(s).ok())
            } else {
                None
            };
        let reply = Reply {
            result,
            elapsed_ms,
            text,
        };
        if reply.result["isError"] != true {
            self.state.update(tool, reply.payload())?;
        }
        Ok(reply)
    }

    pub async fn stream(&mut self) -> io::Result<()> {
        // Tokio's generic stdio handles schedule blocking work for every
        // read and flush. Register pipes directly for persistent callers.
        let stdin = io::stdin();
        let stdout = io::stdout();
        let _read_mode = RestoreBlocking::capture(stdin.as_fd())?;
        let _write_mode = RestoreBlocking::capture(stdout.as_fd())?;
        let input: Box<dyn AsyncRead + Unpin> =
            match pipe::Receiver::from_owned_fd(stdin.as_fd().try_clone_to_owned()?) {
                Ok(pipe) => Box::new(pipe),
                Err(e) if e.kind() == io::ErrorKind::InvalidInput => Box::new(tokio::io::stdin()),
                Err(e) => return Err(e),
            };
        let mut out: Box<dyn AsyncWrite + Unpin> =
            match pipe::Sender::from_owned_fd(stdout.as_fd().try_clone_to_owned()?) {
                Ok(pipe) => Box::new(pipe),
                Err(e) if e.kind() == io::ErrorKind::InvalidInput => Box::new(tokio::io::stdout()),
                Err(e) => return Err(e),
            };
        let mut input = BufReader::new(input);
        while let Some(raw) = line(&mut input, super::super::MAX_REQUEST).await? {
            let mut request = super::object(&raw)?;
            require(
                request
                    .as_object()
                    .is_some_and(|m| m.keys().all(|k| matches!(&**k, "tool" | "arguments"))),
            )?;
            let args = request
                .as_object_mut()
                .ok_or_else(invalid)?
                .remove("arguments")
                .unwrap_or_else(|| json!({}));
            let reply = self
                .call(request["tool"].as_str().ok_or_else(invalid)?, args)
                .await?;
            let failed = reply.result["isError"] == true;
            #[derive(serde::Serialize)]
            struct Output {
                elapsed_ms: u64,
                result: Value,
            }
            let mut data = serde_json::to_vec(&Output {
                elapsed_ms: reply.elapsed_ms,
                result: reply.result,
            })?;
            data.push(b'\n');
            out.write_all(&data).await?;
            out.flush().await?;
            require(!failed)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_tap_keeps_only_delta_baseline() {
        let mut state = State {
            control: true,
            ..Default::default()
        };
        state.update("handkite_observe",&json!({"target_only":true,"revision":7,"targets":[{"target_id":"a"},{"target_id":"b"}]})).unwrap();
        state
            .update(
                "handkite_tap_element",
                &json!({"target_only":true,"revision":null,"effect":"pending"}),
            )
            .unwrap();
        assert_eq!(state.revision, None);
        assert!(state.arguments("handkite_step", &mut json!({})).is_err());
        let mut args = json!({"targets":true});
        state.arguments("handkite_observe", &mut args).unwrap();
        assert_eq!(args["since_revision"], 7);
        let mut update = json!({"target_only":true,"revision":8,"targets_delta":{"base_revision":7,
            "removed":["a"],"changed":[{"target_id":"b","label":"new"}],"added":[{"target_id":"c"}]}});
        state.update("handkite_observe", &update).unwrap();
        assert_eq!(state.targets[0]["label"], "new");
        assert_eq!(state.targets[1]["target_id"], "c");
        assert!(state.update("handkite_observe", &update).is_err());
        update["targets_delta"]["base_revision"] = json!(8);
        assert!(state.update("handkite_observe", &update).is_err());
    }

    #[test]
    fn ordinary_and_alert_revisions_are_disjoint() {
        let mut state = State {
            control: true,
            revision: Some(7),
            ..Default::default()
        };
        assert!(
            state
                .arguments("handkite_tap_alert", &mut json!({}))
                .is_err()
        );
        state
            .update(
                "handkite_observe_alert",
                &json!({"revision_scope":"alert","revision":8,"alert":{}}),
            )
            .unwrap();
        let mut args = json!({});
        state.arguments("handkite_tap_alert", &mut args).unwrap();
        assert_eq!(args, json!({"expected_revision":8}));
        assert!(
            state
                .arguments("handkite_tap_alert", &mut json!({}))
                .is_err()
        );
        assert!(state.arguments("handkite_home", &mut json!({})).is_err());
    }

    #[test]
    fn read_only_never_becomes_input_authority() {
        let mut state = State {
            control: true,
            revision: Some(10),
            ..Default::default()
        };
        state
            .update(
                "handkite_status",
                &json!({"revision":11,"revision_scope":"read_only"}),
            )
            .unwrap();
        assert!(state.revision.is_none() && !state.control);
        assert!(
            state
                .arguments("handkite_home", &mut json!({"expected_revision":11}))
                .is_err()
        );
    }
}
