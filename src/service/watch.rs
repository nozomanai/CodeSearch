//! Bounded native notifications with periodic reconciliation. Queue overflow
//! triggers a full refresh, not a silently lost edit.
use crate::Config;
use crossbeam_channel::{Receiver, after, bounded, select_biased, tick};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

const DEBOUNCE: Duration = Duration::from_millis(75);
const CAPACITY: usize = 8192;

pub(super) enum Batch {
    Rescan { force: bool },
    Paths(HashSet<PathBuf>),
}

pub(super) struct Events {
    watcher: Option<RecommendedWatcher>,
    rx: Receiver<Vec<PathBuf>>,
    overflow: Arc<AtomicBool>,
    pending: Arc<AtomicUsize>,
    received: usize,
    periodic: Receiver<std::time::Instant>,
}

impl Events {
    pub fn start(config: &Config, pending: Arc<AtomicUsize>) -> Self {
        let (tx, rx) = bounded(CAPACITY);
        let overflow = Arc::new(AtomicBool::new(false));
        let force = Arc::clone(&overflow);
        let notified = Arc::clone(&pending);
        let filters = config.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let paths = match event {
                Ok(event) if event.need_rescan() => {
                    force.store(true, Ordering::Release);
                    Vec::new()
                }
                Ok(event) if matches!(event.kind, EventKind::Access(_)) => return,
                Ok(event) => {
                    let relevant: Vec<_> = event
                        .paths
                        .into_iter()
                        .filter(|path| {
                            filters.roots.iter().any(|root| {
                                path.strip_prefix(&root.path).is_ok_and(|rel| {
                                    rel.as_os_str().is_empty()
                                        || filters.allowed_ancestors(rel)
                                            && (filters.allowed(rel, false)
                                                || filters.allowed(rel, true))
                                })
                            })
                        })
                        .collect();
                    if relevant.is_empty() {
                        return;
                    }
                    relevant
                }
                Err(e) => {
                    eprintln!("codesearch: file watcher: {e}");
                    force.store(true, Ordering::Release);
                    Vec::new()
                }
            };
            notified.fetch_add(1, Ordering::Release);
            if tx.try_send(paths).is_err() {
                force.store(true, Ordering::Release);
                notified.fetch_sub(1, Ordering::Release);
            }
        });
        let mut poll = false;
        let watcher = match watcher {
            Ok(mut watcher) => {
                for root in &config.roots {
                    if let Err(e) = watcher.watch(&root.path, RecursiveMode::Recursive) {
                        poll = true;
                        eprintln!("codesearch: polling {root} after watcher error: {e}");
                    }
                }
                Some(watcher)
            }
            Err(e) => {
                eprintln!("codesearch: native watcher unavailable, using polling: {e}");
                poll = true;
                None
            }
        };
        let periodic = tick(Duration::from_secs(if poll { 3 } else { 300 }));
        Self {
            watcher,
            rx,
            overflow,
            pending,
            received: 0,
            periodic,
        }
    }

    pub fn next(&mut self, stop: &Receiver<()>) -> Option<Batch> {
        // The writer asks for another batch only after publishing the last.
        // Events arriving while it rebuilt remain counted separately.
        if self.received != 0 {
            self.pending.fetch_sub(self.received, Ordering::Release);
            self.received = 0;
        }
        let mut paths = HashSet::new();
        let disconnected = crossbeam_channel::never();
        let rx = if self.watcher.is_some() {
            &self.rx
        } else {
            &disconnected
        };
        select_biased! {
            recv(stop) -> _ => return None,
            recv(self.periodic) -> _ => return Some(Batch::Rescan { force: false }),
            recv(rx) -> first => {
                paths.extend(first.ok()?);
                self.received = 1;
            }
        }
        let end = after(DEBOUNCE);
        loop {
            select_biased! {
                recv(stop) -> _ => return None,
                recv(end) -> _ => break,
                recv(rx) -> change => {
                    self.received += 1;
                    if paths.len() < CAPACITY { paths.extend(change.ok()?); }
                    else { self.overflow.store(true, Ordering::Release); }
                }
            }
        }
        if self.overflow.swap(false, Ordering::AcqRel) {
            Some(Batch::Rescan { force: true })
        } else {
            Some(Batch::Paths(paths))
        }
    }
}
