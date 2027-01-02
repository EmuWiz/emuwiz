//! Whole-list answers the page asks for on every frame.
//!
//! A system of tens of thousands of games is looked through for each pill, the
//! list and the advice, every frame, and each look hashes a path per game: a
//! frame of seconds (owner's r7 live report). On a long list an answer is kept
//! while nothing it is made from changed.
//!
//! When something did change, working out every answer in the same frame froze
//! the window for seconds on a library of 142,664 games. So one answer at a
//! time is worked out again, with a pause after each; until its turn comes an
//! answer is a few seconds old. Two kinds are never old: what is asked with
//! [`RuleState::memoised_exact`] (how many games a rename covers), and any
//! answer once the list itself is another one ([`Key::list`]) or shorter. What
//! is acted on (Rename, Apply) is never read from here. A short list is always
//! answered fresh.

use std::any::Any;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::RuleState;

pub(super) const COUNTS_BEHIND: &str =
    "Still counting: some of these numbers are a few seconds behind.";
pub(super) const COUNTS_CURRENT: &str = "These numbers are up to date.";
/// While a preview still adds games: never "up to date" (owner 2027-01-02).
pub(super) const COUNTS_SO_FAR: &str =
    "These numbers cover only the games listed so far. They grow until the preview is finished.";

/// Games are shown as out of reach from a count that is being renewed.
pub(super) const REACH_BEHIND: &str = "Your games are being counted again. Until that is done, some \
     under \u{201c}Storage cannot be reached\u{201d} may already be back.";

/// Lists shorter than this are answered fresh every frame.
pub(super) const LONG_LIST: usize = 5_000;
/// How long an answer is kept when nothing in [`Key`] changed: a backstop for
/// what the key does not know of (a mount that came or went).
const KEPT_FOR: Duration = Duration::from_secs(30);
/// Or for this many times what working out every answer costs, if that is
/// longer. Working them all out takes three times its cost with the pauses:
/// where that was over [`KEPT_FOR`], the first answer was old again before the
/// last had its turn, and the page never stopped drawing and counting.
const KEPT_ROUNDS: u32 = 20;
/// After an answer was worked out again, the page does other things for this
/// many times what it cost.
const PAUSE_SHARE: u32 = 2;
/// An answer no longer asked for is dropped after this.
const FORGOTTEN_AFTER: Duration = Duration::from_secs(300);

/// What the whole-list answers are made from, cheaply read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    /// Which list this is: bumped where it is replaced by another.
    list: u64,
    /// Rows are only added while a preview fills the list.
    rows: usize,
    /// Bumped where rows were made again, each in the place of the old one.
    made_again: u64,
    left_out: usize,
    checks: super::check_games::MemoKey,
}

impl Key {
    /// An answer made then still points at the right rows now: the same list,
    /// not shorter.
    fn same_places(&self, now: &Key) -> bool {
        self.list == now.list && self.rows >= LONG_LIST && self.rows <= now.rows
    }

    /// Only new rows at the end of the list.
    fn only_more_rows(&self, now: &Key) -> bool {
        self.same_places(now)
            && Key {
                rows: now.rows,
                ..*self
            } == *now
    }
}

struct Kept {
    at: Instant,
    cost: Duration,
    key: Key,
    answer: Box<dyn Any>,
}

#[derive(Default)]
pub(super) struct FrameMemo {
    slots: HashMap<String, Kept>,
    list: u64,
    made_again: u64,
    /// No answer that may wait is worked out again before this.
    pause_until: Option<Instant>,
    /// Nothing gets its turn (for tests).
    #[cfg(test)]
    pub(super) held: bool,
    /// How many times an answer was worked out (for tests).
    pub(super) worked_out: usize,
}

impl FrameMemo {
    /// Whether it is this old answer's turn. Each has been round once before
    /// one comes a second time, or the first asked for would take every turn.
    fn its_turn(&self, kept: &Kept, now: Instant) -> bool {
        #[cfg(test)]
        if self.held {
            return false;
        }
        now >= self.turn_at(kept)
    }

    /// What working out every answer once costs.
    fn round(&self) -> Duration {
        self.slots.values().map(|kept| kept.cost).sum()
    }

    fn turn_at(&self, kept: &Kept) -> Instant {
        let round_over = kept.at + self.round();
        self.pause_until
            .map_or(round_over, |until| until.max(round_over))
    }

    /// How long an answer stands when nothing in [`Key`] changed.
    fn kept_for(&self, may_wait: bool) -> Duration {
        if may_wait {
            KEPT_FOR.max(self.round() * KEPT_ROUNDS)
        } else {
            KEPT_FOR
        }
    }
}

impl RuleState {
    /// `compute()`, or on a long list the answer kept; a changed list's answer
    /// may be a few seconds old (see the module).
    pub(super) fn memoised<T: Clone + 'static>(
        &self,
        name: String,
        compute: impl FnOnce() -> T,
    ) -> T {
        self.kept_or(name, compute, true)
    }

    /// As [`Self::memoised`], but never old: for a number the person agrees
    /// to. (While a preview still adds rows nothing can be agreed to.)
    pub(super) fn memoised_exact<T: Clone + 'static>(
        &self,
        name: String,
        compute: impl FnOnce() -> T,
    ) -> T {
        self.kept_or(name, compute, false)
    }

    fn kept_or<T: Clone + 'static>(
        &self,
        name: String,
        compute: impl FnOnce() -> T,
        may_wait: bool,
    ) -> T {
        if self.rows.len() < LONG_LIST {
            return compute();
        }
        let key = self.memo_key();
        let started = Instant::now();
        if let Ok(memo) = self.memo.try_borrow()
            && let Some(kept) = memo.slots.get(&name)
            && let Some(answer) = kept.answer.downcast_ref::<T>()
        {
            if kept.key == key && started - kept.at < memo.kept_for(may_wait) {
                return answer.clone();
            }
            let waits = if may_wait {
                kept.key.same_places(&key)
            } else {
                self.previewing.is_some() && kept.key.only_more_rows(&key)
            };
            if waits && !memo.its_turn(kept, started) {
                let turn = memo.turn_at(kept);
                let next = self.old_answers.get().map_or(turn, |next| next.min(turn));
                self.old_answers.set(Some(next));
                if kept.key != key {
                    self.behind.set(true);
                }
                return answer.clone();
            }
        }
        let answer = compute();
        if let Ok(mut memo) = self.memo.try_borrow_mut() {
            let now = Instant::now();
            let cost = now - started;
            memo.worked_out += 1;
            let pause = now + cost * PAUSE_SHARE;
            memo.pause_until = memo.pause_until.max(Some(pause));
            let forgotten_after = FORGOTTEN_AFTER.max(memo.kept_for(true));
            memo.slots.retain(|_, kept| now - kept.at < forgotten_after);
            memo.slots.insert(
                name,
                Kept {
                    at: now,
                    cost,
                    key,
                    answer: Box::new(answer.clone()),
                },
            );
        }
        answer
    }

    fn memo_key(&self) -> Key {
        let (list, made_again) = self
            .memo
            .try_borrow()
            .map_or((0, 0), |memo| (memo.list, memo.made_again));
        Key {
            list,
            rows: self.rows.len(),
            made_again,
            left_out: self.excluded.len(),
            checks: self.check_games.memo_key(),
        }
    }

    /// The list is another one: every kept answer is out of date.
    pub(super) fn another_list(&self) {
        if let Ok(mut memo) = self.memo.try_borrow_mut() {
            memo.list += 1;
        }
    }

    /// Rows were made again, each in the place of the old one.
    pub(super) fn rows_made_again(&self) {
        if let Ok(mut memo) = self.memo.try_borrow_mut() {
            memo.made_again += 1;
        }
    }

    /// Draws the page again when the turn of an old answer it showed comes, so
    /// that every answer gets its turn also when nobody touches the window.
    /// Not before: a page drawn in between shows the same.
    pub(super) fn draw_again_for_old_answers(&self, context: &eframe::egui::Context) {
        if let Some(turn) = self.old_answers.take() {
            let wait = turn.saturating_duration_since(Instant::now());
            context.request_repaint_after(wait.max(Duration::from_millis(100)));
        }
        let behind = self.behind.take();
        if self.behind_said.replace(behind) != behind {
            context.request_repaint();
        }
    }

    /// Whether the counts shown are final. On a long list it is always said,
    /// so that the page does not move when it changes; on any list while a
    /// preview still adds games to it.
    pub(super) fn counts_line(&self) -> Option<&'static str> {
        if self.progress().is_some() {
            return Some(COUNTS_SO_FAR);
        }
        if self.counting_again && !self.out_of_reach.is_empty() {
            return Some(REACH_BEHIND);
        }
        (self.rows.len() >= LONG_LIST).then(|| {
            if self.behind_said.get() {
                COUNTS_BEHIND
            } else {
                COUNTS_CURRENT
            }
        })
    }

    #[cfg(test)]
    pub(super) fn worked_out(&self) -> usize {
        self.memo.borrow().worked_out
    }

    #[cfg(test)]
    pub(super) fn times_made_again(&self) -> u64 {
        self.memo.borrow().made_again
    }

    #[cfg(test)]
    pub(super) fn hold_old_answers(&self, held: bool) {
        self.memo.borrow_mut().held = held;
    }

    /// The answers kept each cost `cost` and were worked out `ago`; the pause
    /// after the last one lasts `pause` from now.
    #[cfg(test)]
    pub(super) fn answers_cost(&self, cost: Duration, ago: Duration, pause: Duration) {
        let now = Instant::now();
        let mut memo = self.memo.borrow_mut();
        memo.pause_until = Some(now + pause);
        for kept in memo.slots.values_mut() {
            kept.cost = cost;
            kept.at = now.checked_sub(ago).expect("the clock started long ago");
        }
    }

    /// When the page wants to be drawn again for an old answer, from now.
    #[cfg(test)]
    pub(super) fn drawn_again_in(&self) -> Option<Duration> {
        let turn = self.old_answers.take()?;
        Some(turn.saturating_duration_since(Instant::now()))
    }

    /// Asks until the answer is `expected`, as a page being drawn does.
    #[cfg(test)]
    pub(super) fn settles<T: PartialEq + std::fmt::Debug>(
        &self,
        expected: T,
        mut ask: impl FnMut(&Self) -> T,
    ) {
        let started = Instant::now();
        loop {
            let answer = ask(self);
            if answer == expected {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "still {answer:?}, not {expected:?}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
