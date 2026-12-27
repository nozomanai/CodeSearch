//! Bounded native notifications with periodic reconciliation. Queue overflow
//! triggers a full refresh, not a silently lost edit.
use crate::{Config, source::Change};
use crossbeam_channel::{Receiver, at, bounded, select_biased, tick};
use notify::{
    Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher,
    event::{ModifyKind, RenameMode},
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

const DEBOUNCE: Duration = Duration::from_millis(20);
const BURST_WINDOW: Duration = Duration::from_millis(75);
const BURST_PATHS: usize = 16;
const CAPACITY: usize = 8192;

pub(super) enum Batch {
    Rescan { force: bool },
    Paths(BTreeMap<PathBuf, Change>),
}

struct Notification {
    paths: Vec<PathBuf>,
    change: Change,
}

impl Notification {
    fn merge(self, paths: &mut BTreeMap<PathBuf, Change>) -> bool {
        for path in self.paths {
            if paths.len() >= CAPACITY && !paths.contains_key(&path) {
                return false;
            }
            // Retain the last structural event, even when followed by
            // modification notices for the same file or its children.
            if self.change == Change::Modified {
                paths.entry(path).or_insert(self.change);
            } else {
                paths.insert(path, self.change);
            }
        }
        true
    }
}

pub(super) struct Events {
    watcher: Option<RecommendedWatcher>,
    rx: Receiver<Notification>,
    overflow: Arc<AtomicBool>,
    pending: Arc<AtomicUsize>,
    received: usize,
    periodic: Receiver<Instant>,
}

impl Events {
    pub fn start(config: &Config, pending: Arc<AtomicUsize>) -> Self {
        let (tx, rx) = bounded(CAPACITY);
        let overflow = Arc::new(AtomicBool::new(false));
        let force = Arc::clone(&overflow);
        let notified = Arc::clone(&pending);
        let filters = config.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let (paths, change) = match event {
                Ok(event) if event.need_rescan() => {
                    force.store(true, Ordering::Release);
                    (Vec::new(), Change::Structural)
                }
                Ok(event) if matches!(event.kind, EventKind::Access(_)) => return,
                Ok(event) => {
                    // ReadDirectoryChangesW also reports a last-write change
                    // on the parent directory when an editor replaces a file.
                    let change = match event.kind {
                        EventKind::Modify(ModifyKind::Any) if cfg!(windows) => Change::Modified,
                        EventKind::Modify(ModifyKind::Name(RenameMode::From)) if cfg!(windows) => {
                            Change::MovedFrom
                        }
                        _ => Change::Structural,
                    };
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
                    (relevant, change)
                }
                Err(e) => {
                    eprintln!("codesearch: file watcher: {e}");
                    force.store(true, Ordering::Release);
                    (Vec::new(), Change::Structural)
                }
            };
            notified.fetch_add(1, Ordering::Release);
            if tx.try_send(Notification { paths, change }).is_err() {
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
        let mut paths = BTreeMap::new();
        let disconnected = crossbeam_channel::never();
        let rx = if self.watcher.is_some() {
            &self.rx
        } else {
            &disconnected
        };
        let mut event = select_biased! {
            recv(stop) -> _ => return None,
            recv(self.periodic) -> _ => return Some(Batch::Rescan { force: false }),
            recv(rx) -> first => first.ok()?,
        };
        let start = Instant::now();
        let mut end = at(start + DEBOUNCE);
        let mut burst = false;
        loop {
            self.received += 1;
            if !event.merge(&mut paths) {
                self.overflow.store(true, Ordering::Release);
            }
            if !burst && paths.len() >= BURST_PATHS {
                burst = true;
                end = at(start + BURST_WINDOW);
            }
            event = select_biased! {
                recv(stop) -> _ => return None,
                recv(end) -> _ => break,
                recv(rx) -> change => change.ok()?,
            };
        }
        if self.overflow.swap(false, Ordering::AcqRel) {
            Some(Batch::Rescan { force: true })
        } else {
            Some(Batch::Paths(paths))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifications_keep_the_last_structural_event() {
        let mut paths = BTreeMap::new();
        let path = PathBuf::from("Source");
        for change in [Change::MovedFrom, Change::Structural] {
            for kind in [change, Change::Modified] {
                let event = Notification {
                    paths: vec![path.clone()],
                    change: kind,
                };
                assert!(event.merge(&mut paths));
            }
            assert!(paths[&path] == change);
        }
    }
}
