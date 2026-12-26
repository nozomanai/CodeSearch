//! Bounded counters for the initial build. The UI never walks files, takes
//! ownership of a snapshot, or receives an unbounded stream of notifications.
use super::IndexStatus;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Default)]
pub(crate) struct Progress {
    stopped: AtomicBool,
    discovered: AtomicUsize,
    reading: AtomicBool,
    loaded: AtomicUsize,
    building: AtomicBool,
    total: AtomicUsize,
    indexed: AtomicUsize,
}

impl Progress {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub fn found(&self, count: usize) {
        self.discovered.store(count, Ordering::Relaxed);
    }

    pub fn reading(&self) {
        self.loaded.store(0, Ordering::Relaxed);
        self.reading.store(true, Ordering::Release);
    }

    pub fn loaded(&self) {
        self.loaded.fetch_add(1, Ordering::Relaxed);
    }

    pub fn building(&self, count: usize) {
        self.indexed.store(0, Ordering::Relaxed);
        self.total.store(count, Ordering::Relaxed);
        self.building.store(true, Ordering::Release);
    }

    pub fn indexed(&self, count: usize) {
        self.indexed.fetch_add(count, Ordering::Relaxed);
    }

    pub fn status(&self) -> IndexStatus {
        if self.building.load(Ordering::Acquire) {
            IndexStatus::Building {
                done: self.indexed.load(Ordering::Relaxed),
                total: self.total.load(Ordering::Relaxed),
            }
        } else if self.reading.load(Ordering::Acquire) {
            IndexStatus::Reading {
                done: self.loaded.load(Ordering::Relaxed),
                total: self.discovered.load(Ordering::Relaxed),
            }
        } else {
            IndexStatus::Scanning {
                found: self.discovered.load(Ordering::Relaxed),
            }
        }
    }
}
