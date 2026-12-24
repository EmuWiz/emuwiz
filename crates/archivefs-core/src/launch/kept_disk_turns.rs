//! Whose turn it is with the kept disks: a game's start, or an action that
//! moves one ("Reset this game's changes", "Use this one again").
//!
//! The check for a running emulator cannot see one that is just being
//! started: between pointing RetroArch at the kept disk and RetroArch opening
//! it there is neither a process nor an open file. So both sides ask here, in
//! one place and under one lock, and never both get a yes. A start keeps its
//! turn until EmuWiz has seen that emulator end; an action until it is done.
//!
//! It covers what this EmuWiz starts. An emulator started some other way is
//! seen once it runs or has the disk open.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub(super) const ACTION_WAITS: &str = "A game is being started or is running from EmuWiz. Close \
                                       it and try again. Nothing was changed";
/// Why nothing was started.
pub const START_WAITS: &str = "EmuWiz is still working on a saved disk (a Reset, or a saved disk \
                               brought back). Nothing was started. Press Play again when that is \
                               done.";

#[derive(Default)]
struct Turns {
    starts: usize,
    actions: usize,
}

/// By the root of the kept copies.
static TURNS: Mutex<BTreeMap<PathBuf, Turns>> = Mutex::new(BTreeMap::new());

fn turns() -> MutexGuard<'static, BTreeMap<PathBuf, Turns>> {
    // Counters only: they are right also after a panic elsewhere.
    TURNS.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    Start,
    Action,
}

/// Held for as long as the turn lasts.
#[derive(Debug)]
pub(crate) struct Turn {
    root: PathBuf,
    who: Who,
}

impl Turn {
    fn take(root: &Path, who: Who) -> Option<Self> {
        let mut all = turns();
        let turns = all.entry(root.to_path_buf()).or_default();
        match who {
            Who::Start if turns.actions == 0 => turns.starts += 1,
            Who::Action if turns.starts == 0 => turns.actions += 1,
            _ => return None,
        }
        Some(Self {
            root: root.to_path_buf(),
            who,
        })
    }

    /// For a game about to be started from a kept disk under `root`.
    pub(crate) fn start(root: &Path) -> Result<Self, String> {
        Self::take(root, Who::Start).ok_or_else(|| START_WAITS.to_owned())
    }

    /// For moving a kept disk under `root`.
    pub(crate) fn action(root: &Path) -> Result<Self, String> {
        Self::take(root, Who::Action).ok_or_else(|| ACTION_WAITS.to_owned())
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut all = turns();
        if let Some(turns) = all.get_mut(&self.root) {
            let count = match self.who {
                Who::Start => &mut turns.starts,
                Who::Action => &mut turns.actions,
            };
            *count = count.saturating_sub(1);
            if turns.starts == 0 && turns.actions == 0 {
                all.remove(&self.root);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_start_and_an_action_never_both_have_the_turn() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let start = Turn::start(root).unwrap();
        // A second game is no reason to wait; an action is.
        let second = Turn::start(root).unwrap();
        assert_eq!(Turn::action(root).unwrap_err(), ACTION_WAITS);
        drop(start);
        assert!(Turn::action(root).is_err());
        drop(second);

        let action = Turn::action(root).unwrap();
        assert_eq!(Turn::start(root).unwrap_err(), START_WAITS);
        // Kept disks somewhere else are another matter.
        assert!(Turn::start(&root.join("elsewhere")).is_ok());
        drop(action);
        assert!(Turn::start(root).is_ok());
        assert!(!turns().contains_key(root));
    }

    /// Both ask at the same moment, many times: one of them at most is told
    /// yes while the other holds its turn.
    #[test]
    fn asked_at_the_same_moment_only_one_side_goes_ahead() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (starting, moving) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let together = std::sync::Barrier::new(2);
        // Long enough for the other side to ask while the turn is held.
        let held = std::time::Duration::from_micros(50);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                together.wait();
                for _ in 0..500 {
                    if let Ok(turn) = Turn::start(root) {
                        starting.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(held);
                        assert_eq!(moving.load(Ordering::SeqCst), 0);
                        starting.fetch_sub(1, Ordering::SeqCst);
                        drop(turn);
                    }
                }
            });
            scope.spawn(|| {
                together.wait();
                for _ in 0..500 {
                    if let Ok(turn) = Turn::action(root) {
                        moving.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(held);
                        assert_eq!(starting.load(Ordering::SeqCst), 0);
                        moving.fetch_sub(1, Ordering::SeqCst);
                        drop(turn);
                    }
                }
            });
        });
    }
}
