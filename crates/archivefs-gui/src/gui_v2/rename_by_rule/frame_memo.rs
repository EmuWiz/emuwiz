//! Whole-list answers the page asks for on every frame.
//!
//! A system of tens of thousands of games is looked through for each pill, the
//! list and the advice, every frame, and each look hashes a path per game: a
//! frame of seconds (owner's r7 live report). On a long list an answer is kept
//! for a short time instead, so the page looks through the list about once a
//! second, not about thirty times a frame. A short list is always answered
//! fresh. What is acted on (Rename, Apply) is never read from here.

use std::any::Any;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::RuleState;

/// Lists shorter than this are answered fresh every frame.
pub(super) const LONG_LIST: usize = 5_000;
/// How long a whole-list answer is kept on a long list.
pub(super) const KEPT_FOR: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct FrameMemo {
    slots: HashMap<String, (Instant, usize, Box<dyn Any>)>,
    /// How many times an answer was worked out (for tests).
    pub(super) worked_out: usize,
}

impl RuleState {
    /// `compute()`, or the answer kept from the last second when the list is
    /// long and has the same number of rows.
    pub(super) fn memoised<T: Clone + 'static>(
        &self,
        name: String,
        compute: impl FnOnce() -> T,
    ) -> T {
        if self.rows.len() < LONG_LIST {
            return compute();
        }
        if let Ok(memo) = self.memo.try_borrow()
            && let Some((at, len, kept)) = memo.slots.get(&name)
            && *len == self.rows.len()
            && at.elapsed() < KEPT_FOR
            && let Some(kept) = kept.downcast_ref::<T>()
        {
            return kept.clone();
        }
        let answer = compute();
        if let Ok(mut memo) = self.memo.try_borrow_mut() {
            memo.worked_out += 1;
            memo.slots.insert(
                name,
                (Instant::now(), self.rows.len(), Box::new(answer.clone())),
            );
        }
        answer
    }

    #[cfg(test)]
    pub(super) fn worked_out(&self) -> usize {
        self.memo.borrow().worked_out
    }
}
