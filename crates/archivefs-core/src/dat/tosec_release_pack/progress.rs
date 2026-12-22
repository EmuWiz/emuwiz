//! How far the reading of a pack has come, and whether to stop it. Written by
//! the worker, read by the window whenever it draws.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackStep {
    /// Nothing is read yet: its drive is asked whether it is there.
    Starting,
    Unpacking,
    ReadingCatalogues,
    /// Looks at what the library holds, to suggest what to tick.
    ComparingWithLibrary,
}

const STEPS: [PackStep; 4] = [
    PackStep::Starting,
    PackStep::Unpacking,
    PackStep::ReadingCatalogues,
    PackStep::ComparingWithLibrary,
];

#[derive(Debug, Default)]
pub struct PackProgress {
    /// Raised by the person's Cancel.
    pub cancel: Arc<AtomicBool>,
    step: AtomicUsize,
    done: AtomicUsize,
    /// 0: not known.
    total: AtomicUsize,
}

impl PackProgress {
    pub fn new(cancel: Arc<AtomicBool>) -> Self {
        Self {
            cancel,
            ..Self::default()
        }
    }

    pub fn begin(&self, step: PackStep, total: Option<usize>) {
        self.done.store(0, Ordering::Relaxed);
        self.total.store(total.unwrap_or(0), Ordering::Relaxed);
        self.step.store(step as usize, Ordering::Relaxed);
    }

    /// One more is done; `false` when the person cancelled.
    pub fn one_done(&self) -> bool {
        self.done.fetch_add(1, Ordering::Relaxed);
        !self.cancelled()
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// The step, how many are done, and of how many when that is known.
    pub fn now(&self) -> (PackStep, usize, Option<usize>) {
        let total = self.total.load(Ordering::Relaxed);
        let done = self.done.load(Ordering::Relaxed);
        let step = STEPS[self.step.load(Ordering::Relaxed).min(STEPS.len() - 1)];
        match total {
            0 => (step, done, None),
            _ => (step, done.min(total), Some(total)),
        }
    }
}
