//! The look at folder names, done before the complete library read.
//!
//! The look gives a system to games whose folder is named for it. Done only
//! after the library is shown, it made the whole library be read a second
//! time at the start. Here the load gives it a short while first, so that one
//! read holds what it changed. A look that takes longer (a drive that does not
//! answer) never holds the library up: it goes on, the window hears of it when
//! it ends, and the library is then read again as before.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// What a look said and changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Looked {
    pub note: Option<String>,
    /// PlayStation packages put back under their folder's system.
    pub packages: usize,
}

impl Looked {
    pub fn changed(&self) -> bool {
        self.note.is_some() || self.packages > 0
    }
}

/// How long a library load waits for the look.
const PATIENCE: Duration = Duration::from_secs(3);

/// A look the load began, until the window has been told of it.
enum Begun {
    Running(Receiver<Looked>),
    /// It ended before the complete read, which holds what it changed.
    InTheRead(Looked),
    /// The window waits for it: the mark stays until it has ended.
    WaitedFor,
}

#[derive(Default)]
struct Shared(Mutex<Option<Begun>>);

static SHARED: Shared = Shared(Mutex::new(None));

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Option<Begun>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Begins `look` and waits at most `patience`. True when it ended and
    /// changed the library, so the rows must be read again. Nothing is begun
    /// while the window has still to hear of an earlier one.
    fn before_read(
        &self,
        patience: Duration,
        look: impl FnOnce() -> Looked + Send + 'static,
    ) -> bool {
        let mut begun = self.lock();
        if begun.is_some() {
            return false;
        }
        let (sender, receiver) = sync_channel(1);
        let started = std::thread::Builder::new()
            .name("folder-names-look".into())
            .spawn(move || {
                let _ = sender.send(look());
            });
        if started.is_err() {
            return false;
        }
        match receiver.recv_timeout(patience) {
            Ok(looked) => {
                // One that set nothing (nothing due, or the library was busy
                // with another save) leaves the window's own look to come.
                let changed = looked.changed();
                *begun = changed.then_some(Begun::InTheRead(looked));
                changed
            }
            Err(_) => {
                *begun = Some(Begun::Running(receiver));
                false
            }
        }
    }

    /// The look for the window, and whether the library must be read again to
    /// show what it changed: the one the load began, or else a new one.
    fn for_window(&self, look: impl FnOnce() -> Looked) -> (Looked, bool) {
        let mut begun = self.lock();
        let looked = match begun.take() {
            Some(Begun::InTheRead(looked)) => return (looked, false),
            // Waited for, never doubled: two looks would write the same games.
            Some(Begun::Running(receiver)) => {
                *begun = Some(Begun::WaitedFor);
                drop(begun);
                let ended = receiver.recv().ok().filter(Looked::changed);
                *self.lock() = None;
                ended.unwrap_or_else(look)
            }
            Some(Begun::WaitedFor) => {
                *begun = Some(Begun::WaitedFor);
                return (
                    Looked {
                        note: None,
                        packages: 0,
                    },
                    false,
                );
            }
            None => {
                drop(begun);
                look()
            }
        };
        let changed = looked.changed();
        (looked, changed)
    }
}

fn look(path: &Path) -> Looked {
    Looked {
        packages: super::confirmed_folders_page::put_packages_back(path),
        note: super::confirmed_folders_page::look_at_folder_names(path),
    }
}

/// For the library load, on its worker, before the complete read. Only the
/// first load of a start: no repair, upgrade or scan has begun then (the load
/// itself is refused during one). Every later look is the window's, under its
/// own conditions. Never while a repair can still be undone: its Undo is
/// refused once the library has changed.
pub(super) fn before_read(path: &Path) -> bool {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::SeqCst) || super::library_repair::holds_automatic_changes_to(path)
    {
        return false;
    }
    let path = path.to_path_buf();
    SHARED.before_read(PATIENCE, move || look(&path))
}

/// For the window's own request, on a worker, once the library is shown.
pub(super) fn for_window(path: &Path) -> (Looked, bool) {
    SHARED.for_window(|| look(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(words: &str) -> Looked {
        Looked {
            note: Some(words.into()),
            packages: 0,
        }
    }

    #[test]
    fn a_quick_look_is_in_the_one_read_and_still_said_once() {
        let shared = Shared::default();
        assert!(shared.before_read(Duration::from_secs(20), || said("two games")));
        // A second load before the window heard of it begins no other look.
        assert!(!shared.before_read(Duration::from_secs(20), || panic!("doubled")));
        let (looked, read_again) = shared.for_window(|| panic!("doubled"));
        assert_eq!(looked, said("two games"));
        assert!(!read_again, "the library is not read a second time");
        // The next request looks for itself, and what it changes is read.
        assert_eq!(shared.for_window(|| said("one")), (said("one"), true));
    }

    #[test]
    fn a_slow_look_does_not_hold_the_load_and_its_change_is_read_later() {
        let shared = Shared::default();
        let (go, wait) = sync_channel::<()>(1);
        let slow = move || {
            let _ = wait.recv();
            said("late")
        };
        assert!(!shared.before_read(Duration::from_millis(20), slow));
        go.send(()).expect("still looking");
        let (looked, read_again) = shared.for_window(|| panic!("doubled"));
        assert_eq!(looked, said("late"));
        assert!(read_again, "the read did not hold it");
    }

    #[test]
    fn a_look_with_nothing_due_asks_for_no_read_at_all() {
        let nothing = || Looked {
            note: None,
            packages: 0,
        };
        let shared = Shared::default();
        assert!(!shared.before_read(Duration::from_secs(20), nothing));
        assert!(!shared.for_window(nothing).1);
        // A look the busy library refused is made again by the window.
        assert!(!shared.before_read(Duration::from_secs(20), nothing));
        assert_eq!(shared.for_window(|| said("now")), (said("now"), true));
    }

    #[test]
    fn no_second_look_begins_while_the_window_waits_for_the_first() {
        let shared = std::sync::Arc::new(Shared::default());
        let (go, wait) = sync_channel::<()>(1);
        assert!(!shared.before_read(Duration::from_millis(20), move || {
            let _ = wait.recv();
            said("late")
        }));
        let window = {
            let shared = shared.clone();
            std::thread::spawn(move || shared.for_window(|| panic!("doubled")))
        };
        while !matches!(*shared.lock(), Some(Begun::WaitedFor)) {
            std::thread::yield_now();
        }
        assert!(!shared.before_read(Duration::from_secs(20), || panic!("doubled")));
        assert!(!shared.for_window(|| panic!("doubled")).1);
        go.send(()).expect("still looking");
        assert_eq!(window.join().expect("window"), (said("late"), true));
        assert!(shared.lock().is_none());
    }
}
