//! A path gate whose every look has a time limit, local or remote.
//!
//! [`PathGate`] judges a path by its WRITTEN text: a local-looking path that is
//! a link to a hung mount would be looked at inline, without any limit. Every
//! look made here runs on its own thread and is waited for only so long; the
//! whole answer has one budget, so a dead place costs its wait once, never once
//! per file. A look that does not answer gives `None` (it says nothing about
//! the path); the stuck thread is left to end by itself.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::bounded_paths::PathGate;

/// The longest one look may take.
pub const LOOK_LIMIT: Duration = Duration::from_secs(5);
/// All waits of one answer together.
pub const TOTAL_BUDGET: Duration = Duration::from_secs(10);

/// At most this many looks are stuck at one time, in the whole program.
pub const MAX_STUCK: usize = 8;

/// The places whose last look did not answer and has not ended yet. A place
/// here is refused at once, by every answer, so a hung place holds one stuck
/// thread at most, however many games or answers ask about it.
static STUCK: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn stuck<R>(f: impl FnOnce(&mut HashSet<PathBuf>) -> R) -> R {
    let mut held = STUCK.lock().unwrap_or_else(|held| held.into_inner());
    f(held.get_or_insert_with(HashSet::new))
}

pub struct BoundedGate {
    gate: PathGate,
    look: Duration,
    budget: Duration,
    spent: Mutex<Duration>,
}

impl BoundedGate {
    pub fn new() -> Self {
        Self::with_limits(PathGate::new(), LOOK_LIMIT, TOTAL_BUDGET)
    }

    pub fn with_limits(gate: PathGate, look: Duration, budget: Duration) -> Self {
        Self {
            gate,
            look,
            budget,
            spent: Mutex::new(Duration::ZERO),
        }
    }

    /// The answer of `look`, or `None` when it did not answer in time (or the
    /// budget of this answer is used up, in which case it is not even started).
    pub fn ask<T: Send + 'static>(
        &self,
        path: &Path,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let key = path.to_path_buf();
        if stuck(|places| places.contains(&key) || places.len() >= MAX_STUCK) {
            return None;
        }
        let allowed = {
            let spent = self.spent.lock().unwrap_or_else(|held| held.into_inner());
            let left = self.budget.saturating_sub(*spent);
            if left.is_zero() {
                return None;
            }
            left.min(self.look)
        };
        let started = Instant::now();
        let done = Arc::new(AtomicBool::new(false));
        let (thread_done, thread_key) = (done.clone(), key.clone());
        let answer = self
            .gate
            .ask(path, move || {
                let (sender, receiver) = mpsc::channel();
                std::thread::spawn(move || {
                    let _ = sender.send(look());
                    stuck(|places| {
                        thread_done.store(true, Ordering::SeqCst);
                        places.remove(&thread_key);
                    });
                });
                receiver.recv_timeout(allowed).ok()
            })
            .flatten();
        if answer.is_none() {
            // Remembered as stuck, unless the look ended in the meantime.
            stuck(|places| {
                if !done.load(Ordering::SeqCst) {
                    places.insert(key);
                }
            });
            let mut spent = self.spent.lock().unwrap_or_else(|held| held.into_inner());
            *spent += started.elapsed().min(allowed);
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_look_that_never_answers_is_given_up_and_the_budget_is_shared() {
        let gate = BoundedGate::with_limits(
            PathGate::new(),
            Duration::from_millis(150),
            Duration::from_millis(300),
        );
        let started = Instant::now();
        // A local-looking path whose look hangs (as a link to a dead mount would).
        for _ in 0..2 {
            let answer = gate.ask(Path::new("/mnt/t/hung"), || {
                std::thread::sleep(Duration::from_secs(5));
                1u8
            });
            assert_eq!(answer, None);
        }
        // The budget is spent: the next look is not even started.
        let ran = Arc::new(AtomicBool::new(false));
        let flag = ran.clone();
        let answer = gate.ask(Path::new("/mnt/t/other"), move || {
            flag.store(true, Ordering::SeqCst);
            2u8
        });
        assert_eq!(answer, None);
        assert!(!ran.load(Ordering::SeqCst));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_hung_place_holds_one_stuck_thread_however_many_answers_ask() {
        let started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let place = Path::new("/mnt/t/hung-place-for-the-200-answers");
        let begun = Instant::now();
        for _ in 0..200 {
            let gate = BoundedGate::with_limits(
                PathGate::new(),
                Duration::from_millis(50),
                Duration::from_secs(1),
            );
            let count = started.clone();
            let answer = gate.ask(place, move || {
                count.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_secs(4));
            });
            assert_eq!(answer, None);
        }
        // One look was started; the other 199 were refused at once.
        assert_eq!(started.load(Ordering::SeqCst), 1);
        assert!(
            begun.elapsed() < Duration::from_secs(3),
            "{:?}",
            begun.elapsed()
        );
    }

    #[test]
    fn a_look_that_answers_gives_its_answer_and_costs_no_budget() {
        let gate = BoundedGate::with_limits(
            PathGate::new(),
            Duration::from_millis(200),
            Duration::from_millis(200),
        );
        for n in 0..5u8 {
            assert_eq!(gate.ask(Path::new("/mnt/t/ok"), move || n), Some(n));
        }
    }
}
