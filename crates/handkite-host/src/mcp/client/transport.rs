//! One serialized MCP session. Closing it releases the lease even on a bad agent frame.
use super::{invalid, require};
use crate::{
    host_config::Backend,
    local_client,
    mcp::{self, Capabilities, Session, endpoint},
};
use serde_json::{Value, json};
use std::{io, path::Path, process::Stdio, sync::mpsc, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    process::{Child, ChildStdout, Command},
    sync::oneshot,
    time::{Instant, timeout, timeout_at},
};

pub(super) async fn line(
    reader: &mut (impl AsyncBufRead + Unpin),
    limit: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    if reader
        .take(limit as u64)
        .read_until(b'\n', &mut bytes)
        .await?
        == 0
    {
        return Ok(None);
    }
    require(bytes.last() == Some(&b'\n'))?;
    Ok(Some(bytes))
}

struct Job {
    request: Value,
    until: Instant,
    reply: oneshot::Sender<io::Result<Value>>,
}

enum Route {
    Embedded(mpsc::Sender<Job>, tokio::task::JoinHandle<()>),
    Pipe(Box<Child>, BufReader<ChildStdout>),
}

pub(super) struct Transport {
    route: Route,
    native_socket: Option<std::path::PathBuf>,
    id: u64,
    budget: Duration,
}

// The bridge uses synchronous callbacks. Keep its session on one worker and
// bound the entire daemon exchange, including a peer that trickles bytes.
async fn exchange(socket: &Path, backend: Backend, bytes: &[u8]) -> io::Result<Vec<u8>> {
    let native;
    let request = if backend == Backend::Native {
        native = local_client::native_request(bytes)?;
        &native[..]
    } else {
        bytes
    };
    require(!request.is_empty() && request.len() <= mcp::MAX_REQUEST && !request.contains(&b'\n'))?;
    let mut stream = UnixStream::connect(socket).await?;
    stream.write_all(request).await?;
    stream.write_all(b"\n").await?;
    let mut response = Vec::new();
    stream
        .take(mcp::MAX_RESPONSE as u64 + 2)
        .read_to_end(&mut response)
        .await?;
    require(response.len() <= mcp::MAX_RESPONSE + 1 && response.pop() == Some(b'\n'))?;
    Ok(response)
}

impl Transport {
    pub(super) fn embedded(
        endpoint: endpoint::Endpoint<'_>,
        caps: Capabilities,
        budget: Duration,
    ) -> io::Result<Self> {
        let (socket, device, backend) =
            endpoint::resolve_endpoint(endpoint).map_err(|_| invalid())?;
        let caps = endpoint::capabilities_for(backend, caps).map_err(|_| invalid())?;
        let native_socket = (backend == Backend::Native).then(|| socket.clone());
        let (tx, rx) = mpsc::channel::<Job>();
        // Drive the socket on the same worker as the synchronous callbacks.
        // Routing every readiness wake through the agent loop costs a thread hop.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let worker = tokio::task::spawn_blocking(move || {
            let mut session = Session::default();
            session.native = backend == Backend::Native;
            for Job {
                request,
                until,
                mut reply,
            } in rx
            {
                let mut dispatch = |bytes: &[u8]| {
                    require(!reply.is_closed() && Instant::now() < until)?;
                    runtime.block_on(async {
                        tokio::select! {
                            biased;
                            _ = reply.closed() => Err(invalid()),
                            result = timeout_at(until,exchange(&socket,backend,bytes)) => result?,
                        }
                    })
                };
                let result = (|| {
                    let mut response =
                        mcp::process(&request, &device, caps, &mut session, &mut dispatch)
                            .ok_or_else(invalid)?;
                    if mcp::response_size(&response)? > mcp::MAX_RESPONSE {
                        session.presentation.clear();
                        mcp::oversized_response(&mut response)?;
                    }
                    Ok(response)
                })();
                if reply.send(result).is_err() {
                    break;
                }
            }
            session.cleanup(&mut |bytes| {
                runtime.block_on(async {
                    timeout(Duration::from_secs(3), exchange(&socket, backend, bytes)).await?
                })
            });
        });
        Ok(Self {
            route: Route::Embedded(tx, worker),
            native_socket,
            id: 0,
            budget,
        })
    }

    pub(super) async fn pipe(argv: &[String], budget: Duration) -> io::Result<Self> {
        let (bin, args) = argv.split_first().ok_or_else(invalid)?;
        let mut child = Command::new(bin)
            .args(args)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let output = BufReader::with_capacity(65536, child.stdout.take().ok_or_else(invalid)?);
        let mut transport = Self {
            route: Route::Pipe(Box::new(child), output),
            native_socket: None,
            id: 0,
            budget,
        };
        transport.rpc("initialize",json!({"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"handkitectl","version":"1"}})).await?;
        if let Route::Pipe(child, _) = &mut transport.route {
            timeout(
                budget,
                child
                    .stdin
                    .as_mut()
                    .ok_or_else(invalid)?
                    .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n"),
            )
            .await??;
        }
        Ok(transport)
    }

    // Live-only read on the same selected endpoint. No new MCP tool or input lease.
    pub(super) async fn preview(
        &mut self,
        device: &str,
        app: &str,
        level: u8,
    ) -> io::Result<String> {
        let socket = self.native_socket.as_deref().ok_or_else(invalid)?;
        let request =
            json!({"method":"native_read","device":device,"kind":{"preview":{"level":level}}});
        let bytes = serde_json::to_vec(&request)?;
        let raw = timeout(
            Duration::from_secs(1),
            exchange(socket, Backend::Native, &bytes),
        )
        .await??;
        let crate::wire::Reply::Preview {
            device: key,
            app: bundle,
            jpeg,
        } = serde_json::from_slice(&raw)?
        else {
            return Err(invalid());
        };
        require(
            key.as_str() == device && bundle == app && !jpeg.is_empty() && jpeg.len() <= 1_398_104,
        )?;
        Ok(jpeg)
    }

    pub(super) async fn rpc(&mut self, method: &str, params: Value) -> io::Result<Value> {
        self.id += 1;
        let until = Instant::now() + self.budget;
        let request = json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params});
        let mut bytes = serde_json::to_vec(&request)?;
        bytes.push(b'\n');
        require(bytes.len() <= mcp::MAX_REQUEST)?;
        let mut response = match &mut self.route {
            Route::Embedded(tx, _) => {
                if method == "tools/call" && !mcp::valid_tool_frame(&bytes) {
                    return Ok(refusal());
                }
                let (reply, rx) = oneshot::channel();
                tx.send(Job {
                    request,
                    until,
                    reply,
                })
                .map_err(|_| invalid())?;
                timeout_at(until, rx).await?.map_err(|_| invalid())??
            }
            Route::Pipe(child, reader) => {
                timeout_at(
                    until,
                    child.stdin.as_mut().ok_or_else(invalid)?.write_all(&bytes),
                )
                .await??;
                loop {
                    require(Instant::now() < until)?;
                    let raw = timeout_at(until, line(reader, mcp::MAX_RESPONSE + 1))
                        .await??
                        .ok_or_else(invalid)?;
                    let value: Value = serde_json::from_slice(&raw)?;
                    require(value["jsonrpc"] == "2.0")?;
                    if value.get("id").is_some() || !value["method"].is_string() {
                        break value;
                    }
                }
            }
        };
        require(response["id"].as_u64() == Some(self.id))?;
        if method == "tools/call"
            && response.get("result").is_none()
            && response["error"]["code"] == -32602
            && response["error"]["message"].is_string()
        {
            return Ok(refusal());
        }
        require(response.get("error").is_none() && response["result"].is_object())?;
        Ok(response["result"].take())
    }

    pub(super) async fn close(self, grace: Duration) -> io::Result<()> {
        match self.route {
            Route::Embedded(tx, worker) => {
                drop(tx);
                worker.await.map_err(io::Error::other)?;
            }
            Route::Pipe(mut child, output) => {
                drop(child.stdin.take());
                drop(output);
                if timeout(grace, child.wait()).await.is_err() {
                    child.kill().await?;
                }
            }
        }
        Ok(())
    }
}

fn refusal() -> Value {
    let payload = json!({"code":"InvalidArguments","delivery":"not_sent"});
    json!({"isError":true,"structuredContent":payload,"content":[{"type":"text","text":payload.to_string()}]})
}
