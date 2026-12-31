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
/// The longest a whole-list answer is kept on a long list whatever happens to
/// the key: a backstop only. An answer is kept while nothing it is made from
/// changed ([`Key`]), however long a pass takes (a time limit shorter than one
/// pass never keeps anything: window run on 61,554 games).
pub(super) const KEPT_FOR: Duration = Duration::from_secs(30);
/// While a preview is still adding rows, an answer about the rows so far is
/// kept at least this long: every frame has new rows, and looking through all
/// of them for every answer made each frame take seconds.
const KEPT_WHILE_FILLING: Duration = Duration::from_secs(1);
/// And at least this many times what working it out cost, so that the page
/// spends most of its time on something else.
const COST_SHARE: u32 = 10;

/// What the whole-list answers are made from, cheaply read: the games and the
/// ones left out as counted, the checks' own counters, and a number bumped
/// where rows are changed in place.
pub(super) type Key = (usize, usize, u64, super::check_games::MemoKey);

struct Kept {
    at: Instant,
    cost: Duration,
    key: Key,
    answer: Box<dyn Any>,
}

impl Kept {
    /// Still true now, or (`filling`) true of the rows a moment ago: rows are
    /// only added while a preview fills the list, so nothing kept points at a
    /// row that is not there.
    fn holds(&self, now: &Key, filling: bool) -> bool {
        let age = self.at.elapsed();
        if self.key == *now {
            return age < KEPT_FOR;
        }
        let only_more_rows = self.key.0 >= LONG_LIST
            && self.key.0 <= now.0
            && (self.key.1, self.key.2, &self.key.3) == (now.1, now.2, &now.3);
        filling && only_more_rows && age < KEPT_WHILE_FILLING.max(self.cost * COST_SHARE)
    }
}

#[derive(Default)]
pub(super) struct FrameMemo {
    slots: HashMap<String, Kept>,
    /// Bumped where a row is replaced in place (its length does not change).
    pub(super) epoch: u64,
    /// How many times an answer was worked out (for tests).
    pub(super) worked_out: usize,
}

impl RuleState {
    /// `compute()`, or on a long list the answer kept while nothing it is made
    /// from changed (while a preview adds rows: for a moment, see [`Kept`]).
    pub(super) fn memoised<T: Clone + 'static>(
        &self,
        name: String,
        compute: impl FnOnce() -> T,
    ) -> T {
        if self.rows.len() < LONG_LIST {
            return compute();
        }
        let key = self.memo_key();
        if let Ok(memo) = self.memo.try_borrow()
            && let Some(kept) = memo.slots.get(&name)
            && kept.holds(&key, self.previewing.is_some())
            && let Some(answer) = kept.answer.downcast_ref::<T>()
        {
            return answer.clone();
        }
        let started = Instant::now();
        let answer = compute();
        if let Ok(mut memo) = self.memo.try_borrow_mut() {
            memo.worked_out += 1;
            memo.slots.insert(
                name,
                Kept {
                    at: Instant::now(),
                    cost: started.elapsed(),
                    key,
                    answer: Box::new(answer.clone()),
                },
            );
        }
        answer
    }

    fn memo_key(&self) -> Key {
        let epoch = self.memo.try_borrow().map_or(0, |memo| memo.epoch);
        (
            self.rows.len(),
            self.excluded.len(),
            epoch,
            self.check_games.memo_key(),
        )
    }

    /// A row was replaced in place: every kept answer is out of date.
    pub(super) fn rows_changed_in_place(&self) {
        if let Ok(mut memo) = self.memo.try_borrow_mut() {
            memo.epoch += 1;
        }
    }

    #[cfg(test)]
    pub(super) fn worked_out(&self) -> usize {
        self.memo.borrow().worked_out
    }
}
