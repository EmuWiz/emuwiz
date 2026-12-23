//! A path gate whose every look has a time limit, local or remote.
//!
//! A path's text cannot say whether it leads to a hung mount (a local-looking
//! link may), and a share that needs time to wake would be given up on too soon
//! by a shorter wait. Every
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

/// What a look is about. The BIOS itself and the places only the permission
/// rules mention (a folder named in an override, a linked Documents) have their
/// own time, their own budget and their own stuck list: a dead place that has
/// nothing to do with the BIOS never keeps the BIOS folder from being looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    Bios,
    Entries,
    /// Tests only: a class of its own, so a test that fills a stuck list
    /// cannot disturb another test.
    #[cfg(test)]
    Probe,
}

/// A look at the BIOS folder may take long: a drive that sleeps needs time to
/// wake, and the look runs on a worker, never on the window thread.
pub const BIOS_LOOK_LIMIT: Duration = Duration::from_secs(40);
pub const BIOS_TOTAL_BUDGET: Duration = Duration::from_secs(60);
/// The longest one permission-rule look may take, and all of them together.
pub const LOOK_LIMIT: Duration = Duration::from_secs(5);
pub const TOTAL_BUDGET: Duration = Duration::from_secs(10);

/// At most this many looks are stuck at one time, in the whole program.
pub const MAX_STUCK: usize = 8;

/// The places whose last look did not answer and has not ended yet. A place
/// here is refused at once, by every answer, so a hung place holds one stuck
/// thread at most, however many games or answers ask about it.
static STUCK: Mutex<Option<HashSet<(Class, PathBuf)>>> = Mutex::new(None);

fn stuck<R>(f: impl FnOnce(&mut HashSet<(Class, PathBuf)>) -> R) -> R {
    let mut held = STUCK.lock().unwrap_or_else(|held| held.into_inner());
    f(held.get_or_insert_with(HashSet::new))
}

pub struct BoundedGate {
    class: Class,
    look: Duration,
    budget: Duration,
    spent: Mutex<Duration>,
}

/// Ends a look's stuck listing however the look ends: by its answer, by
/// returning, or by a panic.
struct LookEnded {
    key: (Class, PathBuf),
    done: Arc<AtomicBool>,
}

impl Drop for LookEnded {
    fn drop(&mut self) {
        stuck(|places| {
            self.done.store(true, Ordering::SeqCst);
            places.remove(&self.key);
        });
    }
}

impl Default for BoundedGate {
    fn default() -> Self {
        Self::new()
    }
}

impl BoundedGate {
    /// For the BIOS folder and what its links lead to.
    pub fn new() -> Self {
        Self::with_limits_for(Class::Bios, BIOS_LOOK_LIMIT, BIOS_TOTAL_BUDGET)
    }

    /// For places only the permission rules mention.
    pub fn for_entries() -> Self {
        Self::with_limits_for(Class::Entries, LOOK_LIMIT, TOTAL_BUDGET)
    }

    pub fn with_limits(look: Duration, budget: Duration) -> Self {
        Self::with_limits_for(Class::Bios, look, budget)
    }

    pub fn with_limits_for(class: Class, look: Duration, budget: Duration) -> Self {
        Self {
            class,
            look,
            budget,
            spent: Mutex::new(Duration::ZERO),
        }
    }

    /// The answer of `look`, or `None` when it did not answer in time (or the
    /// budget of this answer is used up, in which case it is not even started).
    /// The wait is this gate's own, local or remote alike: a share that needs
    /// time to wake is given the same time as a local disk.
    pub fn ask<T: Send + 'static>(
        &self,
        path: &Path,
        look: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let key = (self.class, path.to_path_buf());
        let class = self.class;
        // The BIOS folder itself is never refused because other places are
        // stuck; the cap of stuck looks protects against the other classes.
        if stuck(|places| {
            places.contains(&key)
                || (class != Class::Bios
                    && places.iter().filter(|(c, _)| *c == class).count() >= MAX_STUCK)
        }) {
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
        let ended = LookEnded {
            key: key.clone(),
            done: done.clone(),
        };
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _ended = ended;
            let _ = sender.send(look());
        });
        let answer = receiver.recv_timeout(allowed).ok();
        if answer.is_none() {
            // Listed as stuck only when its look really was started and has
            // not ended; the look's own guard removes it, even after a panic.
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
        let gate = BoundedGate::with_limits(Duration::from_millis(150), Duration::from_millis(300));
        let started = Instant::now();
        // A local-looking path whose look hangs (as a link to a dead mount would).
        for place in ["/mnt/t/hung-one", "/mnt/t/hung-two"] {
            let answer = gate.ask(Path::new(place), || {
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
            let gate = BoundedGate::with_limits(Duration::from_millis(50), Duration::from_secs(1));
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
    fn dead_places_of_another_kind_never_keep_the_bios_folder_from_being_looked_at() {
        // Fill the stuck list of another class to its limit.
        let other = BoundedGate::with_limits_for(
            Class::Probe,
            Duration::from_millis(20),
            Duration::from_secs(5),
        );
        for n in 0..MAX_STUCK {
            let place = PathBuf::from(format!("/mnt/t/other-dead-{n}"));
            assert_eq!(
                other.ask(&place, || std::thread::sleep(Duration::from_secs(4))),
                None
            );
        }
        // Its next place is refused at once (the list is full)...
        let started = Instant::now();
        assert_eq!(
            other.ask(Path::new("/mnt/t/other-dead-extra"), || 1u8),
            None
        );
        assert!(started.elapsed() < Duration::from_millis(15));
        // ...but a healthy BIOS folder is still looked at and answers.
        let bios = BoundedGate::with_limits(Duration::from_secs(1), Duration::from_secs(2));
        assert_eq!(bios.ask(Path::new("/mnt/t/healthy-bios"), || 7u8), Some(7));
    }

    #[test]
    fn a_slow_but_healthy_drive_still_gives_its_answer() {
        // A drive that needs a moment to wake up: the look takes longer than a
        // quick one but ends inside the limit, and its answer is the answer.
        let gate = BoundedGate::with_limits(Duration::from_secs(3), Duration::from_secs(6));
        let answer = gate.ask(Path::new("/mnt/t/waking-drive"), || {
            std::thread::sleep(Duration::from_millis(400));
            9u8
        });
        assert_eq!(answer, Some(9));
    }

    #[test]
    fn a_remote_looking_place_that_needs_a_while_is_waited_for_not_given_up_at_3_seconds() {
        let gate = BoundedGate::with_limits(Duration::from_secs(10), Duration::from_secs(20));
        let answer = gate.ask(Path::new("/net-nas/bios-wake"), || {
            std::thread::sleep(Duration::from_millis(3300));
            5u8
        });
        assert_eq!(answer, Some(5));
        // And asked again, it answers again: it was never listed as stuck.
        assert_eq!(gate.ask(Path::new("/net-nas/bios-wake"), || 6u8), Some(6));
    }

    #[test]
    fn a_place_that_answers_late_is_not_refused_afterwards() {
        let gate = BoundedGate::with_limits(Duration::from_millis(100), Duration::from_secs(5));
        assert_eq!(
            gate.ask(Path::new("/mnt/t/late-answer"), || {
                std::thread::sleep(Duration::from_millis(400));
                1u8
            }),
            None
        );
        // Listed while its look runs, refused at once...
        assert_eq!(gate.ask(Path::new("/mnt/t/late-answer"), || 2u8), None);
        std::thread::sleep(Duration::from_millis(600));
        // ...and answered again once the look has ended.
        assert_eq!(gate.ask(Path::new("/mnt/t/late-answer"), || 3u8), Some(3));
    }

    #[test]
    fn a_look_that_panics_is_not_listed_as_stuck() {
        let gate = BoundedGate::with_limits(Duration::from_secs(2), Duration::from_secs(5));
        let place = Path::new("/mnt/t/panicking-look");
        assert_eq!(
            gate.ask(place, || -> u8 { panic!("a look that fails") }),
            None
        );
        assert_eq!(gate.ask(place, || 4u8), Some(4));
    }

    #[test]
    fn the_bios_folder_is_looked_at_even_when_eight_other_looks_are_stuck() {
        let gate = BoundedGate::with_limits(Duration::from_millis(10), Duration::from_secs(5));
        for n in 0..MAX_STUCK + 2 {
            let place = PathBuf::from(format!("/mnt/t/bios-class-stuck-{n}"));
            let _ = gate.ask(&place, || std::thread::sleep(Duration::from_secs(3)));
        }
        let fresh = BoundedGate::with_limits(Duration::from_secs(1), Duration::from_secs(2));
        assert_eq!(
            fresh.ask(Path::new("/mnt/t/the-bios-folder"), || 8u8),
            Some(8)
        );
    }

    #[test]
    fn a_look_that_answers_gives_its_answer_and_costs_no_budget() {
        let gate = BoundedGate::with_limits(Duration::from_millis(200), Duration::from_millis(200));
        for n in 0..5u8 {
            assert_eq!(gate.ask(Path::new("/mnt/t/ok"), move || n), Some(n));
        }
    }
}
