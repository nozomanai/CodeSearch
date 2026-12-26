//! Optional local fan-in for Windows. The host owns one Service. Each bridge
//! only copies stdin/stdout and has no access to the catalog or index config.
use crate::{Config, Service};
use anyhow::{Context, Result, ensure};
use std::{
    io::{self, BufReader, Read, Write},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt},
    net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions},
    runtime::{Builder, Runtime},
    sync::Semaphore,
};
use tokio_util::io::SyncIoBridge;

pub const MAX_CLIENTS: usize = 8;

fn address(name: &str) -> Result<String> {
    ensure!(
        (1..=48).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "pipe name must be 1..48 ASCII letters, digits, hyphens or underscores"
    );
    Ok(format!(r"\\.\pipe\CodeSearch-v1-{name}"))
}

fn runtime() -> io::Result<Runtime> {
    Builder::new_multi_thread()
        .worker_threads(1)
        .enable_io()
        .enable_time()
        .build()
}

/// Start one explicit foreground owner. The OS closes all pipe instances
/// when it exits. No endpoint file, port or daemon is created.
pub fn host(config: Config, name: &str) -> Result<()> {
    let host = LocalHost::bind(name)?;
    host.set_service(Some(Arc::new(Service::start(config)?)));
    eprintln!("codesearch: local pipe '{name}' listening");
    host.wait()
}

type Current = Arc<Mutex<Option<Arc<Service>>>>;

/// A running endpoint whose directory set can be replaced without dropping
/// connected bridges. Idle clients never retain old services or snapshots.
pub struct LocalHost {
    addr: String,
    current: Current,
    slots: Arc<Semaphore>,
    task: tokio::task::JoinHandle<io::Result<()>>,
    runtime: Option<Runtime>,
}

impl LocalHost {
    pub fn bind(name: &str) -> Result<Self> {
        let addr = address(name)?;
        let rt = runtime()?;
        let mut options = ServerOptions::new();
        options
            .first_pipe_instance(true)
            .reject_remote_clients(true);
        let listener = {
            let _guard = rt.enter();
            options.create(&addr)
        }
        .with_context(|| {
            format!("cannot own pipe '{name}'; another host may already be running")
        })?;
        options.first_pipe_instance(false);
        let slots = Arc::new(Semaphore::new(MAX_CLIENTS));
        let current = Current::default();
        let task = rt.spawn(listen(
            addr.clone(),
            options,
            listener,
            Arc::clone(&current),
            Arc::clone(&slots),
        ));
        Ok(Self {
            addr,
            current,
            slots,
            task,
            runtime: Some(rt),
        })
    }

    pub fn set_service(&self, service: Option<Arc<Service>>) {
        let previous = std::mem::replace(&mut *self.current.lock().expect("host service"), service);
        drop(previous);
    }

    pub fn clients(&self) -> usize {
        MAX_CLIENTS - self.slots.available_permits()
    }

    pub fn is_running(&self) -> bool {
        !self.task.is_finished()
    }

    /// One diagnostic RPC through this host's actual listener, using a temporary
    /// client slot. The caller must run this blocking operation off the UI thread.
    pub fn request(&self, request: &serde_json::Value) -> Result<serde_json::Value> {
        ensure!(self.is_running(), "MCP listener stopped");
        ensure!(request.get("id").is_some(), "expected a request with an id");
        let mut bytes = serde_json::to_vec(request)?;
        ensure!(bytes.len() < super::MAX_FRAME, "request exceeds 1 MiB");
        bytes.push(b'\n');
        let exchange = async {
            let mut pipe = loop {
                match ClientOptions::new().open(&self.addr) {
                    Ok(pipe) => break pipe,
                    Err(e) if e.raw_os_error() == Some(231) => {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(e) => return Err(e.into()),
                }
            };
            pipe.write_all(&bytes).await?;
            let mut reply = Vec::new();
            tokio::io::BufReader::new(pipe)
                .take(super::MAX_FRAME as u64)
                .read_until(b'\n', &mut reply)
                .await?;
            ensure!(
                reply.last() == Some(&b'\n'),
                "missing or oversized MCP response"
            );
            let response: serde_json::Value = serde_json::from_slice(&reply)?;
            ensure!(
                response["id"] == request["id"],
                "unexpected MCP response id"
            );
            Ok(response)
        };
        self.runtime
            .as_ref()
            .expect("running host")
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), exchange)
                    .await
                    .context("MCP pipe timed out")?
            })
    }

    fn wait(mut self) -> Result<()> {
        self.runtime
            .as_ref()
            .expect("running host")
            .block_on(&mut self.task)??;
        Ok(())
    }
}

impl Drop for LocalHost {
    fn drop(&mut self) {
        // An idle bridge can be blocked on input. Never make shutdown wait for it.
        self.set_service(None);
        self.task.abort();
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_background();
        }
    }
}

async fn listen(
    addr: String,
    options: ServerOptions,
    mut listener: NamedPipeServer,
    current: Current,
    slots: Arc<Semaphore>,
) -> io::Result<()> {
    loop {
        listener.connect().await?;
        let next = options.create(&addr)?;
        let pipe = std::mem::replace(&mut listener, next);
        // An extra connection must not sit forever waiting for an idle
        // long-lived client to release a permit.
        let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
            eprintln!("codesearch: shared connection limit reached");
            continue;
        };
        let current = Arc::clone(&current);
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let (rx, tx) = tokio::io::split(pipe);
            let reader = BufReader::new(FramedInput {
                reader: SyncIoBridge::new(rx),
                done: false,
            });
            if let Err(e) = super::run(reader, SyncIoBridge::new(tx), || {
                current.lock().expect("host service").clone()
            }) && e.kind() != io::ErrorKind::BrokenPipe
            {
                eprintln!("codesearch: client disconnected: {e}");
            }
        });
    }
}

/// Byte-mode named pipes have no half-close. Raw NUL is not legal JSON, so
/// the bridge writes it at stdin EOF to let the host drain outstanding RPCs
/// before it closes the response stream.
struct FramedInput<R> {
    reader: R,
    done: bool,
}

impl<R: Read> Read for FramedInput<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done {
            return Ok(0);
        }
        let n = self.reader.read(buf)?;
        if let Some(end) = memchr::memchr(0, &buf[..n]) {
            self.done = true;
            return Ok(end);
        }
        Ok(n)
    }
}

pub fn connect(name: &str) -> Result<()> {
    let addr = address(name)?;
    let rt = runtime()?;
    let pipe = {
        let _guard = rt.enter();
        let mut attempts = 0;
        loop {
            match ClientOptions::new().open(&addr) {
                Ok(pipe) => break pipe,
                Err(e) if e.raw_os_error() == Some(231) && attempts < 25 => {
                    // ERROR_PIPE_BUSY during simultaneous client startup.
                    attempts += 1;
                    thread::sleep(Duration::from_millis(10));
                }
                Err(e) => {
                    return Err(e).with_context(|| format!("start 'codesearch host {name}' first"));
                }
            }
        }
    };
    let (rx, tx) = tokio::io::split(pipe);
    let mut writer = SyncIoBridge::new_with_handle(tx, rt.handle().clone());
    let mut reader = SyncIoBridge::new_with_handle(rx, rt.handle().clone());
    // Do not block on stdin if the host exits first.
    thread::Builder::new()
        .name("codesearch-stdin".into())
        .spawn(move || {
            let _ = io::copy(&mut io::stdin().lock(), &mut writer);
            let _ = writer.write_all(&[0]);
            let _ = writer.flush();
        })?;
    let mut out = io::stdout().lock();
    match io::copy(&mut reader, &mut out) {
        Err(e) if e.kind() != io::ErrorKind::BrokenPipe => return Err(e.into()),
        _ => out.flush()?,
    }
    Ok(())
}
