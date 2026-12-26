//! A single background writer publishes immutable snapshots. Holding the state
//! lock only long enough to clone an Arc keeps a save out of the query path.
mod watch;

use crate::{
    Config, IndexStats, SearchError, SearchRequest,
    index::Snapshot,
    search::{self, Budget, Page, cursor::Cursors},
    source::Catalog,
};
use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, Sender, bounded};
use std::{
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub const SEARCH_TIMEOUT: Duration = Duration::from_millis(750);
const INITIAL_WAIT: Duration = Duration::from_millis(250);

#[derive(Default)]
enum Stage {
    #[default]
    Starting,
    Ready(Arc<Snapshot>),
    Failed,
}

#[derive(Default)]
struct Publication {
    state: Mutex<Stage>,
    changed: Condvar,
    pending: Arc<AtomicUsize>,
}

impl Publication {
    fn publish(&self, stage: Stage) {
        let old = std::mem::replace(&mut *self.state.lock().expect("state poisoned"), stage);
        self.changed.notify_all();
        // Destroy old segments without holding the state lock.
        drop(old);
    }

    fn acquire(&self, wait: Duration) -> Result<Arc<Snapshot>, SearchError> {
        let state = self.state.lock().expect("state poisoned");
        let (state, _) = self
            .changed
            .wait_timeout_while(state, wait, |s| matches!(s, Stage::Starting))
            .expect("state poisoned");
        match &*state {
            Stage::Starting => Err(SearchError::Building),
            Stage::Ready(snapshot) => Ok(Arc::clone(snapshot)),
            Stage::Failed => Err(SearchError::Unavailable),
        }
    }
}

pub struct Service {
    config: Arc<Config>,
    publication: Arc<Publication>,
    cursors: Cursors,
    stop: Sender<()>,
}

impl Service {
    /// Returns before the first scan, so initialize, tools/list and ping do
    /// not pay the index build cost. Only stderr receives progress reports.
    pub fn start(config: Config) -> Result<Self> {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(config.jobs)
            .thread_name(|i| format!("codesearch-index-{i}"))
            .build()
            .context("start indexing workers")?;
        let publication = Arc::new(Publication::default());
        let config = Arc::new(config);
        let (stop, rx) = bounded(1);
        let service = Self {
            config: Arc::clone(&config),
            publication: Arc::clone(&publication),
            cursors: Cursors::default(),
            stop,
        };
        thread::Builder::new()
            .name("codesearch-writer".into())
            .spawn(move || {
                let result = panic::catch_unwind(AssertUnwindSafe(|| {
                    writer(&config, &pool, &publication, rx)
                }));
                if result.is_err() {
                    publication.publish(Stage::Failed);
                }
            })
            .context("start index writer")?;
        Ok(service)
    }

    pub fn roots(&self) -> &[crate::Root] {
        self.config.roots()
    }

    pub fn wait_ready(&self, timeout: Duration) -> Result<IndexStats, SearchError> {
        self.publication.acquire(timeout).map(|s| s.stats.clone())
    }

    pub fn search(&self, request: SearchRequest) -> Result<Page, SearchError> {
        self.search_until(
            request,
            &AtomicBool::new(false),
            Instant::now() + SEARCH_TIMEOUT,
        )
    }

    pub(crate) fn search_until(
        &self,
        request: SearchRequest,
        cancelled: &AtomicBool,
        deadline: Instant,
    ) -> Result<Page, SearchError> {
        let budget = Budget {
            cancelled,
            deadline,
        };
        budget.check()?;
        request.validate()?;
        let wait = INITIAL_WAIT.min(deadline.saturating_duration_since(Instant::now()));
        let snapshot = self.publication.acquire(wait)?;
        let mut page = search::run(&snapshot, &self.config, &self.cursors, request, &budget)?;
        if self.config.watch {
            let current = self.publication.acquire(Duration::ZERO)?;
            page.updating = !Arc::ptr_eq(&current, &snapshot)
                || self.publication.pending.load(Ordering::Acquire) != 0;
        }
        budget.check()?;
        Ok(page)
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        // In particular, a client closing stdin during a large cold build
        // must not wait for that build to finish before the process can exit.
        let _ = self.stop.try_send(());
    }
}

fn writer(
    config: &Config,
    pool: &rayon::ThreadPool,
    publication: &Publication,
    stop: Receiver<()>,
) {
    let start = Instant::now();
    // Listen before scanning: edits made during the initial build are queued.
    let mut events = config
        .watch
        .then(|| watch::Events::start(config, Arc::clone(&publication.pending)));
    let mut catalog = Catalog::default();
    pool.install(|| catalog.scan(config, false));
    let mut previous: Option<Arc<Snapshot>> = None;
    loop {
        if stop.try_recv().is_ok() {
            return;
        }
        let (docs, coverage) = catalog.documents();
        let next = pool
            .install(|| Snapshot::build(&docs, coverage, events.is_some(), previous.as_deref()));
        drop(docs);
        if let Some(next) = next {
            let first = previous.is_none();
            let next = Arc::new(next);
            publication.publish(Stage::Ready(Arc::clone(&next)));
            if first {
                eprintln!(
                    "codesearch: ready in {} ms {}",
                    start.elapsed().as_millis(),
                    serde_json::to_string(&next.stats).expect("index stats")
                );
            } else if next.stats.coverage.unreadable > 0 {
                eprintln!(
                    "codesearch: {} unreadable entries",
                    next.stats.coverage.unreadable
                );
            }
            previous = Some(next);
        }
        let Some(events) = &mut events else { return };
        loop {
            let Some(batch) = events.next(&stop) else {
                return;
            };
            let changed = pool.install(|| match batch {
                watch::Batch::Rescan { force } => {
                    catalog.scan(config, force);
                    true
                }
                watch::Batch::Paths(paths) => catalog.apply(config, &paths),
            });
            if changed {
                break;
            }
        }
    }
}
