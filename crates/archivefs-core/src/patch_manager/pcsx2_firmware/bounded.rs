//! A path gate whose every look has a time limit, local or remote.
//!
//! [`PathGate`] judges a path by its WRITTEN text: a local-looking path that is
//! a link to a hung mount would be looked at inline, without any limit. Every
//! look made here runs on its own thread and is waited for only so long; the
//! whole answer has one budget, so a dead place costs its wait once, never once
//! per file. A look that does not answer gives `None` (it says nothing about
//! the path); the stuck thread is left to end by itself.

use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::bounded_paths::PathGate;

/// The longest one look may take.
pub const LOOK_LIMIT: Duration = Duration::from_secs(5);
/// All waits of one answer together.
pub const TOTAL_BUDGET: Duration = Duration::from_secs(10);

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
        let allowed = {
            let spent = self.spent.lock().unwrap_or_else(|held| held.into_inner());
            let left = self.budget.saturating_sub(*spent);
            if left.is_zero() {
                return None;
            }
            left.min(self.look)
        };
        let started = Instant::now();
        let answer = self
            .gate
            .ask(path, move || {
                let (sender, receiver) = mpsc::channel();
                std::thread::spawn(move || {
                    let _ = sender.send(look());
                });
                receiver.recv_timeout(allowed).ok()
            })
            .flatten();
        if answer.is_none() {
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
