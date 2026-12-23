//! Looks at files on a thread of their own, for answers that stand a while.
//!
//! One look at a time: a drive that does not answer holds up one thread and
//! nothing else. The window is handed what is held and never waits; the
//! library's background checks wait for their own look, but not for ever.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long an answer stands before it is looked at again.
const LOOK_AGAIN: Duration = Duration::from_secs(30);
/// After this long a drive is said not to answer.
const NOT_ANSWERING: Duration = Duration::from_secs(10);
const HELD: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Held<T> {
    Known(T),
    Looking,
    NotAnswering,
    /// The look itself failed; nothing is known.
    BrokeOff,
}

struct Answer<T> {
    /// `None`: to be looked at again as soon as somebody asks.
    at: Option<Instant>,
    /// `None`: the look broke off.
    found: Option<T>,
}

struct State<T> {
    answers: HashMap<u64, Answer<T>>,
    running: Option<Instant>,
}

pub(super) struct Looker<T> {
    state: Mutex<State<T>>,
    ended: Condvar,
    not_answering: Duration,
}

impl<T> State<T> {
    fn overdue(&self, after: Duration) -> bool {
        self.running.is_some_and(|since| since.elapsed() >= after)
    }
}

impl<T: Clone + Send + 'static> Looker<T> {
    pub(super) fn new() -> Self {
        Self::giving_up_after(NOT_ANSWERING)
    }

    fn giving_up_after(not_answering: Duration) -> Self {
        Self {
            state: Mutex::new(State {
                answers: HashMap::new(),
                running: None,
            }),
            ended: Condvar::new(),
            not_answering,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// "Check again": every answer stands only until its next look has ended.
    pub(super) fn look_again(&self) {
        for answer in self.lock().answers.values_mut() {
            answer.at = None;
        }
    }

    /// For the window: what is held, and a new look when that is old.
    pub(super) fn held(
        &'static self,
        key: u64,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> Held<T> {
        let mut state = self.lock();
        let fresh = state
            .answers
            .get(&key)
            .is_some_and(|answer| answer.at.is_some_and(|at| at.elapsed() < LOOK_AGAIN));
        if !fresh {
            self.start(&mut state, key, look);
            // An old "ready" does not outlive a drive that stopped.
            if state.overdue(self.not_answering) {
                return Held::NotAnswering;
            }
        }
        Self::standing(&state, key)
    }

    /// For a thread that may wait: a look of its own, begun after it asked.
    /// While another look is stuck, that is the answer at once.
    pub(super) fn anew(
        &'static self,
        key: u64,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> Held<T> {
        let asked = Instant::now();
        let mut look = Some(look);
        let mut state = self.lock();
        loop {
            if state.overdue(self.not_answering) {
                return Held::NotAnswering;
            }
            if state.running.is_none() {
                match look.take() {
                    Some(look) => self.start(&mut state, key, look),
                    None => return Self::standing(&state, key),
                }
            }
            let left = self.not_answering.saturating_sub(asked.elapsed());
            if left.is_zero() {
                return Held::NotAnswering;
            }
            state = self
                .ended
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            if look.is_none()
                && let Some(answer) = state.answers.get(&key)
                && answer.at.is_none_or(|at| at >= asked)
            {
                return Self::standing(&state, key);
            }
        }
    }

    fn standing(state: &State<T>, key: u64) -> Held<T> {
        match state.answers.get(&key) {
            Some(Answer {
                found: Some(found), ..
            }) => Held::Known(found.clone()),
            Some(Answer { found: None, .. }) => Held::BrokeOff,
            None => Held::Looking,
        }
    }

    fn start(
        &'static self,
        state: &mut State<T>,
        key: u64,
        look: impl FnOnce() -> T + Send + 'static,
    ) {
        if state.running.is_some() {
            return;
        }
        let started = std::thread::Builder::new()
            .name("look-at-files".into())
            .spawn(move || {
                let mut ending = Ending {
                    looker: self,
                    key,
                    found: None,
                };
                ending.found = Some(look());
            });
        if started.is_ok() {
            state.running = Some(Instant::now());
            super::row_link::draw_again(self.not_answering);
        }
    }
}

/// Also when the look panics: the next one can begin, and nothing older stands.
struct Ending<T: Clone + Send + 'static> {
    looker: &'static Looker<T>,
    key: u64,
    found: Option<T>,
}

impl<T: Clone + Send + 'static> Drop for Ending<T> {
    fn drop(&mut self) {
        let mut state = self.looker.lock();
        state.running = None;
        if state.answers.len() >= HELD {
            state.answers.clear();
        }
        state.answers.insert(
            self.key,
            Answer {
                at: Some(Instant::now()),
                found: self.found.take(),
            },
        );
        drop(state);
        self.looker.ended.notify_all();
        super::row_link::answer_arrived();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn looker(gives_up: Duration) -> &'static Looker<&'static str> {
        Box::leak(Box::new(Looker::giving_up_after(gives_up)))
    }

    fn until(asked: impl Fn() -> Held<&'static str>, wanted: &Held<&'static str>) {
        for _ in 0..500 {
            if asked() == *wanted {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("still {:?}, not {wanted:?}", asked());
    }

    /// A drive that hangs: every thread that may wait comes back, the second
    /// one at once, and an old "ready" is not shown any longer.
    #[test]
    fn a_look_that_hangs_holds_up_nobody_and_no_old_answer_stands() {
        let looker = looker(Duration::from_millis(300));
        assert_eq!(looker.anew(1, || "ready"), Held::Known("ready"));
        let (release, stuck) = mpsc::channel::<()>();
        looker.look_again();
        let hanging = move || {
            let _ = stuck.recv();
            "late"
        };
        assert_eq!(looker.held(1, hanging), Held::Known("ready"));
        until(|| looker.held(1, || "never"), &Held::NotAnswering);
        let asked = Instant::now();
        assert_eq!(looker.anew(2, || "never"), Held::NotAnswering);
        assert!(asked.elapsed() < Duration::from_millis(250));
        // It answers after all.
        release.send(()).unwrap();
        until(|| looker.held(1, || "next"), &Held::Known("late"));
        assert_eq!(looker.anew(2, || "two"), Held::Known("two"));
    }

    #[test]
    fn a_waiting_thread_gives_up_when_its_own_look_hangs() {
        let looker = looker(Duration::from_millis(100));
        let (_release, stuck) = mpsc::channel::<()>();
        let hanging = move || {
            let _ = stuck.recv();
            "late"
        };
        assert_eq!(looker.anew(1, hanging), Held::NotAnswering);
    }

    #[test]
    fn a_look_that_breaks_off_leaves_no_old_answer_and_the_next_one_begins() {
        let looker = looker(Duration::from_secs(20));
        assert_eq!(looker.anew(1, || "ready"), Held::Known("ready"));
        looker.look_again();
        looker.held(1, || panic!("made up"));
        until(|| looker.held(1, || "never"), &Held::BrokeOff);
        assert_eq!(looker.anew(1, || "ready again"), Held::Known("ready again"));
    }
}
