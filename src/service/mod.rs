//! A single background writer publishes immutable snapshots. Holding the state
//! lock only long enough to clone an Arc keeps a save out of the query path.
mod progress;
mod watch;
pub(crate) use progress::Progress;

use crate::{
    Config, IndexStats, RootStats, SearchError, SearchRequest,
    index::Snapshot,
    search::{
        self, Budget, Page,
        cursor::Cursors,
        files::{self, FilesPage, FilesRequest},
        info::{self, IndexInfo, InfoRequest},
        read::{
            self, ReadPage, ReadRequest,
            ranges::{self, RangesPage, RangesRequest},
        },
    },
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
    time::{Duration, Instant, SystemTime},
};

pub const SEARCH_TIMEOUT: Duration = Duration::from_millis(750);
const INITIAL_WAIT: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub enum IndexStatus {
    Scanning { found: usize },
    Reading { done: usize, total: usize },
    Building { done: usize, total: usize },
    Ready(IndexReport),
    Failed,
}

#[derive(Debug, Clone)]
pub struct IndexReport {
    pub stats: IndexStats,
    /// Same order as Service::roots(), including empty directories.
    pub roots: Vec<RootStats>,
    pub initial_build: Duration,
    pub published: SystemTime,
    pub updating: bool,
}

impl IndexReport {
    pub fn payload_bytes(&self) -> usize {
        self.roots.iter().map(RootStats::payload_bytes).sum()
    }
}

#[derive(Default)]
enum Stage {
    #[default]
    Starting,
    Ready(Arc<Snapshot>, IndexReport),
    Failed,
}

#[derive(Default)]
struct Publication {
    state: Mutex<Stage>,
    changed: Condvar,
    pending: Arc<AtomicUsize>,
    progress: Progress,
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
            Stage::Ready(snapshot, _) => Ok(Arc::clone(snapshot)),
            Stage::Failed => Err(SearchError::Unavailable),
        }
    }
}

pub struct Service {
    config: Arc<Config>,
    publication: Arc<Publication>,
    cursors: Cursors,
    stop: Sender<()>,
    writer: Mutex<Option<thread::JoinHandle<()>>>,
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
        let writer_config = Arc::clone(&config);
        let target = Arc::clone(&publication);
        let writer = thread::Builder::new()
            .name("codesearch-writer".into())
            .spawn(move || {
                let result = panic::catch_unwind(AssertUnwindSafe(|| {
                    writer(&writer_config, &pool, &target, rx)
                }));
                if result.is_err() {
                    target.publish(Stage::Failed);
                }
            })
            .context("start index writer")?;
        Ok(Self {
            config,
            publication,
            cursors: Cursors::default(),
            stop,
            writer: Mutex::new(Some(writer)),
        })
    }

    pub fn roots(&self) -> &[crate::Root] {
        self.config.roots()
    }

    pub fn wait_ready(&self, timeout: Duration) -> Result<IndexStats, SearchError> {
        self.publication.acquire(timeout).map(|s| s.stats.clone())
    }

    /// Never wait for indexing, rescan files, or keep the underlying snapshot alive.
    pub fn status(&self) -> IndexStatus {
        let state = self.publication.state.lock().expect("state poisoned");
        match &*state {
            Stage::Starting => self.publication.progress.status(),
            Stage::Ready(_, report) => {
                let mut report = report.clone();
                report.updating = self.publication.pending.load(Ordering::Acquire) != 0;
                IndexStatus::Ready(report)
            }
            Stage::Failed => IndexStatus::Failed,
        }
    }

    /// For an in-process owner switching directories. Call from a background
    /// thread to release the old catalog and index before starting the next one.
    /// Ordinary process/stdio shutdown still uses non-blocking Drop.
    pub fn shutdown(&self) {
        self.request_stop();
        if let Some(thread) = self.writer.lock().expect("writer lock").take() {
            let _ = thread.join();
        }
        self.publication.publish(Stage::Failed);
    }

    fn request_stop(&self) {
        self.publication.progress.stop();
        let _ = self.stop.try_send(());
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
        let (mut page, updating) = self.with_snapshot(&budget, |snapshot, budget| {
            search::run(snapshot, &self.config, &self.cursors, request, budget)
        })?;
        page.updating = updating;
        Ok(page)
    }

    pub(crate) fn read_until(
        &self,
        request: ReadRequest,
        cancelled: &AtomicBool,
        deadline: Instant,
    ) -> Result<ReadPage, SearchError> {
        let budget = Budget {
            cancelled,
            deadline,
        };
        budget.check()?;
        request.validate()?;
        let (mut page, updating) = self.with_snapshot(&budget, |snapshot, budget| {
            read::run(snapshot, &self.config, &self.cursors, request, budget)
        })?;
        page.updating = updating;
        Ok(page)
    }

    pub(crate) fn read_ranges_until(
        &self,
        request: RangesRequest,
        cancelled: &AtomicBool,
        deadline: Instant,
    ) -> Result<RangesPage, SearchError> {
        let budget = Budget {
            cancelled,
            deadline,
        };
        budget.check()?;
        request.validate()?;
        let (mut page, updating) = self.with_snapshot(&budget, |snapshot, budget| {
            ranges::run(snapshot, &self.config, &self.cursors, request, budget)
        })?;
        page.updating = updating;
        Ok(page)
    }

    pub(crate) fn list_indexed_files_until(
        &self,
        request: FilesRequest,
        cancelled: &AtomicBool,
        deadline: Instant,
    ) -> Result<FilesPage, SearchError> {
        let budget = Budget {
            cancelled,
            deadline,
        };
        budget.check()?;
        request.validate()?;
        let (mut page, updating) = self.with_snapshot(&budget, |snapshot, budget| {
            files::run(snapshot, &self.config, &self.cursors, request, budget)
        })?;
        page.updating = updating;
        Ok(page)
    }

    pub(crate) fn index_info_until(
        &self,
        request: InfoRequest,
        cancelled: &AtomicBool,
        deadline: Instant,
    ) -> Result<IndexInfo<'_>, SearchError> {
        let budget = Budget {
            cancelled,
            deadline,
        };
        budget.check()?;
        // status() observes a single publication without waiting for a build.
        let info = info::run(&self.config, request, self.status())?;
        budget.check()?;
        Ok(info)
    }

    fn with_snapshot<T>(
        &self,
        budget: &Budget<'_>,
        run: impl FnOnce(&Snapshot, &Budget<'_>) -> Result<T, SearchError>,
    ) -> Result<(T, bool), SearchError> {
        let wait = INITIAL_WAIT.min(budget.deadline.saturating_duration_since(Instant::now()));
        let snapshot = self.publication.acquire(wait)?;
        let page = run(&snapshot, budget)?;
        let updating = self.config.watch
            && (!Arc::ptr_eq(&self.publication.acquire(Duration::ZERO)?, &snapshot)
                || self.publication.pending.load(Ordering::Acquire) != 0);
        budget.check()?;
        Ok((page, updating))
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        // In particular, a client closing stdin during a large cold build
        // must not wait for that build to finish before the process can exit.
        self.request_stop();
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
    let progress = &publication.progress;
    pool.install(|| catalog.scan(config, false, progress));
    let mut previous: Option<Arc<Snapshot>> = None;
    let mut initial_build = Duration::ZERO;
    loop {
        if progress.stopped() {
            return;
        }
        let (docs, coverage) = catalog.documents();
        let next = pool.install(|| {
            Snapshot::build(
                &docs,
                coverage,
                events.is_some(),
                previous.as_deref(),
                progress,
            )
        });
        drop(docs);
        if progress.stopped() {
            return;
        }
        if let Some(next) = next {
            let first = previous.is_none();
            let next = Arc::new(next);
            if first {
                initial_build = start.elapsed();
            }
            let report = IndexReport {
                stats: next.stats.clone(),
                roots: next.root_stats(config.roots().len()),
                initial_build,
                published: SystemTime::now(),
                updating: false,
            };
            publication.publish(Stage::Ready(Arc::clone(&next), report));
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
                    catalog.scan(config, force, progress);
                    true
                }
                watch::Batch::Paths(paths) => catalog.apply(config, &paths, progress),
            });
            if changed {
                break;
            }
        }
    }
}
