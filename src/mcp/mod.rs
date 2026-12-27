//! MCP stdio protocol and transport.
mod protocol;
#[cfg(windows)]
pub mod shared;

use crate::{SearchError, Service, search::ResponseBudget, service::SEARCH_TIMEOUT};
use crossbeam_channel::{Sender, bounded};
use protocol::{Action, Call, Request, error, failure, tool_result};
use serde_json::Value;
use std::{
    collections::HashMap,
    io::{self, BufRead, Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Instant,
};

const MAX_FRAME: usize = 1 << 20;
const QUEUE_SIZE: usize = 32;
const WORKERS: usize = 3;

struct Job {
    call: Call,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
}

struct Connection<W> {
    output: Mutex<W>,
    pending: Mutex<HashMap<Value, Arc<AtomicBool>>>,
}

impl<W: Write> Connection<W> {
    fn send(&self, message: &Value) -> io::Result<()> {
        self.send_with_budget(message, ResponseBudget::DEFAULT)
    }

    fn send_with_budget(&self, message: &Value, budget: ResponseBudget) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(message)?;
        if message["result"].get("content").is_some() && bytes.len() + 1 > budget.bytes() {
            bytes = serde_json::to_vec(&error(
                &message["id"],
                -32603,
                "Tool result exceeded size budget",
            ))?;
        }
        bytes.push(b'\n');
        let mut stream = self.output.lock().expect("stdout lock");
        stream.write_all(&bytes)?;
        stream.flush()
    }

    fn handle(
        &self,
        action: Action,
        tx: &Sender<Job>,
        current: impl FnOnce() -> Option<Arc<Service>>,
    ) -> io::Result<()> {
        match action {
            Action::Reply(value) => self.send(&value),
            Action::List { id, modern } => self.send(&protocol::tools_list(
                &id,
                modern,
                current().as_deref().map_or(&[], Service::roots),
            )),
            Action::Ignore => Ok(()),
            Action::Cancel(id) => {
                if let Some(cancelled) = self.pending.lock().expect("requests lock").get(&id) {
                    cancelled.store(true, Ordering::Relaxed);
                }
                Ok(())
            }
            Action::Call(call) => {
                let id = call.id.clone();
                let cancelled = Arc::new(AtomicBool::new(false));
                {
                    let mut pending = self.pending.lock().expect("requests lock");
                    if pending.contains_key(&id) {
                        drop(pending);
                        return self.send(&error(&id, -32600, "Duplicate active request id"));
                    }
                    pending.insert(id.clone(), Arc::clone(&cancelled));
                }
                let deadline = Instant::now() + SEARCH_TIMEOUT;
                if tx
                    .try_send(Job {
                        call,
                        cancelled,
                        deadline,
                    })
                    .is_err()
                {
                    self.pending.lock().expect("requests lock").remove(&id);
                    return self.send(&error(&id, -32000, "Tool queue full. Retry shortly."));
                }
                Ok(())
            }
        }
    }

    fn execute(&self, service: Option<&Service>, job: Job) -> io::Result<()> {
        let Call {
            id,
            modern,
            request,
        } = job.call;
        let budget = match &request {
            Request::Search(query) => query.max_response_bytes,
            Request::Read(query) => query.max_response_bytes,
            Request::ReadRanges(query) => query.max_response_bytes,
            Request::IndexInfo(_) | Request::ListFiles(_) => ResponseBudget::DEFAULT,
        };
        let result = service
            .ok_or(SearchError::Inactive)
            .and_then(|s| match request {
                Request::Search(query) => s
                    .search_until(*query, &job.cancelled, job.deadline)
                    .map(|page| serde_json::to_string(&page)),
                Request::Read(query) => s
                    .read_until(query, &job.cancelled, job.deadline)
                    .map(|page| serde_json::to_string(&page)),
                Request::ReadRanges(query) => s
                    .read_ranges_until(query, &job.cancelled, job.deadline)
                    .map(|page| serde_json::to_string(&page)),
                Request::IndexInfo(query) => s
                    .index_info_until(query, &job.cancelled, job.deadline)
                    .map(|info| serde_json::to_string(&info)),
                Request::ListFiles(query) => s
                    .list_indexed_files_until(query, &job.cancelled, job.deadline)
                    .map(|page| serde_json::to_string(&page)),
            });
        let response = match result {
            Ok(text) => tool_result(&id, modern, text?, false),
            Err(err) => failure(&id, modern, err, service.map_or(&[], Service::roots)),
        };
        self.pending.lock().expect("requests lock").remove(&id);
        if !job.cancelled.load(Ordering::Relaxed) {
            self.send_with_budget(&response, budget)?;
        }
        Ok(())
    }
}

/// Stdin stays responsive during searches. At EOF the queue drains before
/// stdout closes. There are no sockets, listener threads or child processes.
pub fn serve(service: Arc<Service>) -> io::Result<()> {
    run(io::stdin().lock(), io::stdout(), || {
        Some(Arc::clone(&service))
    })
}

/// Leave the original frame in `bytes` so a bridge can forward it verbatim.
fn read_action(input: &mut impl BufRead, bytes: &mut Vec<u8>) -> io::Result<Option<Action>> {
    loop {
        bytes.clear();
        if input
            .by_ref()
            .take((MAX_FRAME + 1) as u64)
            .read_until(b'\n', bytes)?
            == 0
        {
            return Ok(None);
        }
        if bytes.len() > MAX_FRAME {
            if bytes.last() != Some(&b'\n') {
                input.skip_until(b'\n')?;
            }
            return Ok(Some(Action::Reply(error(
                &Value::Null,
                -32600,
                "Message exceeds 1 MiB",
            ))));
        }
        if bytes.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        return Ok(Some(match serde_json::from_slice(bytes) {
            Ok(value) => protocol::dispatch(value),
            Err(_) => Action::Reply(error(&Value::Null, -32700, "Parse error")),
        }));
    }
}

fn run(
    mut input: impl BufRead,
    output: impl Write + Send,
    current: impl Fn() -> Option<Arc<Service>> + Sync,
) -> io::Result<()> {
    let connection = Connection {
        output: Mutex::new(output),
        pending: Mutex::new(HashMap::new()),
    };
    let (tx, rx) = bounded::<Job>(QUEUE_SIZE);
    thread::scope(|scope| {
        for _ in 0..WORKERS {
            scope.spawn(|| {
                while let Ok(job) = rx.recv() {
                    if connection.execute(current().as_deref(), job).is_err() {
                        break;
                    }
                }
            });
        }
        // Drop the sender on every path, including a broken output pipe.
        let tx = tx;
        let mut bytes = Vec::with_capacity(4096);
        while let Some(action) = read_action(&mut input, &mut bytes)? {
            connection.handle(action, &tx, &current)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, SearchRequest};
    use serde_json::json;

    fn request(id: u64) -> Action {
        Action::Call(Call {
            id: json!(id),
            modern: false,
            request: Request::Search(Box::new(SearchRequest::new("unknown"))),
        })
    }

    #[test]
    fn tool_response_limit_includes_the_final_newline() {
        let conn = Connection {
            output: Mutex::new(Vec::new()),
            pending: Mutex::new(HashMap::new()),
        };
        let reply = |n| tool_result(&json!("a".repeat(190)), true, "x".repeat(n), false);
        let overhead = serde_json::to_vec(&reply(0)).unwrap().len() + 1;
        for limit in ResponseBudget::OPTIONS {
            let budget = ResponseBudget::try_from(limit).unwrap();
            for extra in [0, 1] {
                let message = reply(limit - overhead + extra);
                conn.send_with_budget(&message, budget).unwrap();
                let mut frame = conn.output.lock().unwrap();
                assert_eq!(frame.last(), Some(&b'\n'));
                let response: Value = serde_json::from_slice(&frame).unwrap();
                if extra == 0 {
                    assert_eq!(frame.len(), limit);
                    assert_eq!(response, message);
                } else {
                    assert!(frame.len() < limit);
                    assert_eq!(response["error"]["code"], -32603);
                }
                frame.clear();
            }
        }
    }

    #[test]
    fn unknown_root_fits_whole_escaped_aliases_in_the_actual_frame() {
        let roots: Vec<_> = (0..80)
            .map(|n| crate::Root {
                name: format!("{n}-{}", "目录\"\\\t".repeat(8)),
                path: "private".into(),
                engine: false,
            })
            .collect();
        let id = json!("x".repeat(190));
        for modern in [false, true] {
            let mut reply = failure(&id, modern, SearchError::UnknownRoot, &roots);
            assert!(reply.to_string().len() < 4096);
            assert_eq!(reply["result"]["isError"], true);
            let text = &mut reply["result"]["content"][0]["text"];
            let mut body: Value = serde_json::from_str(text.as_str().unwrap()).unwrap();
            assert_eq!(body["error"], "invalid_arguments");
            assert_eq!(body["rootsTruncated"], true);
            assert!(body["message"].as_str().unwrap().contains("tools/list"));
            assert!(!body.to_string().contains("private"));
            let aliases = body["availableRoots"].as_array_mut().unwrap();
            let count = aliases.len();
            assert!((1..roots.len()).contains(&count));
            for (alias, root) in aliases.iter().zip(&roots) {
                assert_eq!(alias, &root.name);
            }
            // Even one more complete alias would overflow once the newline is included.
            aliases.push(json!(roots[count].name));
            *text = json!(body.to_string());
            assert!(reply.to_string().len() >= 4096);
        }
    }

    #[test]
    fn cancellation_and_expired_queue_jobs_apply_to_all_tools() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::start(
            Config::new(vec![dir.path().into()], vec![])
                .unwrap()
                .watch(false)
                .jobs(1)
                .unwrap(),
        )
        .unwrap();
        for (name, args) in [
            ("search_source", json!({"query":"unknown"})),
            (
                "search_source",
                json!({"query":"unknown","root":service.roots()[0].name,"file":"test.cpp",
                       "startLine":1,"endLine":2,"expectedGeneration":1}),
            ),
            ("index_info", json!({"root":service.roots()[0].name})),
            (
                "list_indexed_files",
                json!({"root":service.roots()[0].name}),
            ),
            (
                "read_source",
                json!({"root":service.roots()[0].name, "file":"test.cpp", "startLine":1, "endLine":2}),
            ),
            (
                "read_ranges",
                json!({"root":service.roots()[0].name, "ranges":[{"file":"test.cpp", "startLine":1, "endLine":2}]}),
            ),
        ] {
            let call = |id: u64| {
                protocol::dispatch(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
                       "params":{"name":name,"arguments":args}}))
            };
            let conn = Connection {
                output: Mutex::new(Vec::new()),
                pending: Mutex::new(HashMap::new()),
            };
            let (tx, rx) = bounded(1);
            conn.handle(call(7), &tx, || None).unwrap();
            conn.handle(Action::Cancel(json!(7)), &tx, || None).unwrap();
            conn.execute(Some(&service), rx.recv().unwrap()).unwrap();
            assert!(conn.output.lock().unwrap().is_empty());
            assert!(conn.pending.lock().unwrap().is_empty());

            conn.handle(call(8), &tx, || None).unwrap();
            let mut job = rx.recv().unwrap();
            job.deadline = Instant::now();
            conn.execute(Some(&service), job).unwrap();
            let reply: Value = serde_json::from_slice(&conn.output.lock().unwrap()).unwrap();
            assert_eq!(reply["id"], 8);
            assert_eq!(reply["result"]["isError"], true);
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            let details: Value = serde_json::from_str(text).unwrap();
            assert_eq!(details["error"], "timeout");
        }
    }

    #[test]
    fn full_queue_and_duplicate_id_do_not_displace_the_active_job() {
        let conn = Connection {
            output: Mutex::new(Vec::new()),
            pending: Mutex::new(HashMap::new()),
        };
        let (tx, rx) = bounded(1);
        for id in [9, 9, 10] {
            conn.handle(request(id), &tx, || None).unwrap();
        }
        let output = conn.output.lock().unwrap();
        let responses: Vec<_> = serde_json::Deserializer::from_slice(&output)
            .into_iter::<Value>()
            .map(Result::unwrap)
            .collect();
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["error"]["code"], -32600);
        assert_eq!(responses[1]["error"]["code"], -32000);
        assert_eq!(conn.pending.lock().unwrap().len(), 1);
        assert_eq!(rx.try_recv().unwrap().call.id, 9);
    }
}
