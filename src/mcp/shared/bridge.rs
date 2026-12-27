//! Keep the MCP session alive independently of the optional index owner.
use super::{address, open_pipe, runtime};
use crate::mcp::{Action, MAX_FRAME, QUEUE_SIZE, WORKERS, protocol, read_action};
use crossbeam_channel::{Receiver, after, bounded, never, select_biased};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, Write},
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, WriteHalf},
    net::windows::named_pipe::NamedPipeClient,
    task::JoinHandle,
    time::timeout,
};

const MAX_PENDING: usize = QUEUE_SIZE + WORKERS;

enum Pending {
    List { modern: bool },
    Call { modern: bool },
}

/// Only a tool list, a tool call or its cancellation needs the index owner.
/// Keep just enough information to finish each outstanding RPC on disconnect.
fn should_forward(
    action: Action,
    pending: &mut HashMap<Value, Pending>,
    out: &mut impl Write,
) -> io::Result<bool> {
    let (id, kind) = match action {
        Action::Ignore => return Ok(false),
        Action::Reply(reply) => {
            send(out, &reply)?;
            return Ok(false);
        }
        Action::Cancel(id) => return Ok(pending.remove(&id).is_some()),
        Action::List { id, modern } => (id, Pending::List { modern }),
        Action::Call(call) => (
            call.id,
            Pending::Call {
                modern: call.modern,
            },
        ),
    };
    if pending.contains_key(&id) {
        send(
            out,
            &protocol::error(&id, -32600, "Duplicate active request id"),
        )?;
    } else if pending.len() >= MAX_PENDING {
        send(
            out,
            &protocol::error(&id, -32000, "Tool queue full. Retry shortly."),
        )?;
    } else {
        pending.insert(id, kind);
        return Ok(true);
    }
    Ok(false)
}

impl Pending {
    fn offline(self, id: &Value, name: &str) -> Value {
        match self {
            Self::List { modern } => protocol::tools_list(id, modern, &[]),
            Self::Call { modern } => {
                let host = if name.eq_ignore_ascii_case("desktop") {
                    "the CodeSearch panel".to_owned()
                } else {
                    format!("'codesearch host {name}'")
                };
                let body = json!({
                    "error": "unavailable",
                    "message": format!("Cannot reach the index. Check that {host} is running, then retry this tool without restarting the client."),
                });
                protocol::tool_result(id, modern, body.to_string(), true)
            }
        }
    }
}

struct Pipe {
    writer: WriteHalf<NamedPipeClient>,
    replies: Receiver<(Value, Vec<u8>)>,
    reader: JoinHandle<()>,
}

impl Pipe {
    async fn open(addr: &str) -> io::Result<Self> {
        let pipe = timeout(Duration::from_millis(250), open_pipe(addr)).await??;
        let (rx, writer) = tokio::io::split(pipe);
        let (tx, replies) = bounded(MAX_PENDING);
        let reader = tokio::spawn(async move {
            #[derive(Deserialize)]
            struct Response {
                id: Value,
            }

            let mut input = BufReader::new(rx);
            loop {
                // Never expose a partial reply to stdio if the host exits mid-frame.
                let mut bytes = Vec::new();
                let mut frame = (&mut input).take(MAX_FRAME as u64);
                if frame.read_until(b'\n', &mut bytes).await.is_err()
                    || bytes.last() != Some(&b'\n')
                {
                    break;
                }
                let Ok(response) = serde_json::from_slice::<Response>(&bytes) else {
                    break;
                };
                if tx.try_send((response.id, bytes)).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            writer,
            replies,
            reader,
        })
    }

    async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        timeout(Duration::from_secs(5), self.writer.write_all(bytes)).await?
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

fn send(out: &mut impl Write, message: &Value) -> io::Result<()> {
    writeln!(out, "{message}")?;
    out.flush()
}

fn stdin_frames() -> io::Result<Receiver<(Action, Vec<u8>)>> {
    let (tx, requests) = bounded(1);
    thread::Builder::new()
        .name("codesearch-stdin".into())
        .spawn(move || {
            let mut input = io::stdin().lock();
            let mut bytes = Vec::new();
            while let Ok(Some(action)) = read_action(&mut input, &mut bytes) {
                if tx.send((action, std::mem::take(&mut bytes))).is_err() {
                    break;
                }
            }
        })?;
    Ok(requests)
}

/// Local discovery works even before the panel starts. Reuse one connection
/// for requests that need the host, reconnecting on demand after a disconnect.
pub fn connect(name: &str) -> anyhow::Result<()> {
    let addr = address(name)?;
    let rt = runtime()?;
    let mut requests = stdin_frames()?;
    let mut out = io::stdout().lock();
    let mut pending = HashMap::<Value, Pending>::new();
    let mut pipe: Option<Pipe> = None;
    let idle = never();
    let mut drain_timeout = never();
    let mut draining = false;
    loop {
        let replies = pipe.as_ref().map_or(&idle, |p| &p.replies);
        // Observe a dead pipe before forwarding any newly arrived requests.
        let frame = select_biased! {
            recv(replies) -> reply => {
                if let Ok((id, bytes)) = reply {
                    if pending.remove(&id).is_some() {
                        out.write_all(&bytes)?;
                        out.flush()?;
                    }
                    continue;
                }
                None
            }
            recv(requests) -> request => match request {
                Ok((action, bytes)) => {
                    if !should_forward(action, &mut pending, &mut out)? {
                        continue;
                    }
                    Some(bytes)
                }
                Err(_) => {
                    // NUL signals end of input. Let the host drain its queue before exiting.
                    draining = true;
                    requests = never();
                    drain_timeout = after(Duration::from_secs(5));
                    Some(vec![0])
                }
            },
            recv(drain_timeout) -> _ => None,
        };
        if let Some(bytes) = frame {
            if pipe.is_none() && !draining {
                match rt.block_on(Pipe::open(&addr)) {
                    Ok(p) => pipe = Some(p),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => eprintln!("codesearch: failed to connect to '{name}': {e}"),
                }
            }
            if let Some(p) = &mut pipe
                && rt.block_on(p.write(&bytes)).is_ok()
            {
                continue;
            }
        }
        // The reader closed, or opening/writing failed. Never replay requests
        // against a replacement index. Only the next request can reconnect.
        pipe = None;
        for (id, request) in pending.drain() {
            send(&mut out, &request.offline(&id, name))?;
        }
        if draining {
            return Ok(());
        }
    }
}
