//! A writer gate that closes while a rename or Undo is running pauses it
//! instead of abandoning it part-way (review 2026-12-25, F4).
//!
//! The gate refuses a journal write when another EmuWiz program it cannot
//! show to be separate is running. Before, the first refused checkpoint
//! ended the run: files of the window in flight were renamed but not on
//! record, and the journal stayed `applying`. Now a caller that can wait
//! (the window's Rename Games and Undo workers) installs a [`GatePause`] for
//! the thread doing the work; a checkpoint refused by the gate then writes
//! nothing, waits, looks again every `poll`, and retries the same
//! checkpoint when the gate opens. The retry goes through every check again
//! (the seal check still refuses a journal somebody else rewrote meanwhile).
//! Cancel, or the gate still closed after `bound`, returns the gate's own
//! refusal, with nothing written. No gate check is removed or skipped.
//! Without an installed pause (command line, tests) nothing changes.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a step waits where nothing on the page says that it waits, or
/// offers to stop it: enough for a program that is just passing.
pub const BRIEF_BOUND: Duration = Duration::from_secs(10);

/// How long a step waits for the gate before it stops, where the page says
/// what it is waiting for (see [`GatePause::told`]).
pub const DEFAULT_BOUND: Duration = Duration::from_secs(120);

/// It was off in dev.10.7 (ORACLE review B2, 2026-12-25) until two things
/// held, which the callers now see to:
///
/// - a checkpoint never waits while a library transaction is open: only
///   [`super::journal::checkpoint_journal_waiting`] waits, and it is used only
///   where none is; a refused checkpoint that has one open gives the library
///   back first and starts that file over ([`wait_until_open`]);
/// - no file is moved on a check made before a wait: after one, the next file
///   is checked again before it moves.
///
/// Test builds can switch it off per thread ([`hooks::PAUSE_ON`]).
pub const PAUSE_IN_PRODUCT: bool = true;

fn pause_on() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    {
        hooks::PAUSE_ON.with(|on| on.get())
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        PAUSE_IN_PRODUCT
    }
}
/// How often a paused step looks again.
pub const DEFAULT_POLL: Duration = Duration::from_secs(2);

/// Told `Some(refusal)` when a wait starts and `None` when it ends.
pub type WaitTold = Arc<dyn Fn(Option<&str>) + Send + Sync>;

/// What a waiting caller shares with its window.
#[derive(Clone)]
pub struct GatePause {
    /// Set by the window: stop waiting now (nothing is written).
    pub cancel: Arc<AtomicBool>,
    /// While paused: the gate's refusal (which program, which PID); else
    /// `None`. The window says it is waiting and for what.
    pub waiting: Arc<Mutex<Option<String>>>,
    pub bound: Duration,
    pub poll: Duration,
    /// Told when the wait starts (with the gate's refusal) and when it ends
    /// (`None`): a job line can say it is paused, and for what.
    pub on_wait: Option<WaitTold>,
}

/// What a page says while a change waits for the writer gate (MORPHEUS
/// 2026-12-25). Which program it is, by path and process number, is for
/// Advanced only: [`paused_detail`].
pub fn paused_sentence(refusal: &str) -> String {
    let which = if refusal.contains(super::writer_gate::OLDER_WRITER_RUNNING) {
        "another EmuWiz that could write to this library's folders is open"
    } else {
        "another EmuWiz may be open, and it cannot be checked"
    };
    format!(
        "Paused: {which}. It carries on by itself when that one is closed; after two minutes it stops part-way. Cancel stops it now."
    )
}

/// The program that keeps the gate closed, as the gate names it (path and
/// process number): shown under Advanced.
pub fn paused_detail(refusal: &str) -> String {
    refusal
        .split_once(": ")
        .map(|(_, rest)| {
            rest.split(". It could rewrite")
                .next()
                .unwrap_or(rest)
                .to_string()
        })
        .unwrap_or_else(|| refusal.to_string())
}

/// Told the record of a change each time it is written, on the thread doing
/// the change, so a page can count what is already true on disk.
pub type RecordTold = Arc<dyn Fn(&super::model::RenameTransaction) + Send + Sync>;

thread_local! {
    static WATCH: RefCell<Option<RecordTold>> = const { RefCell::new(None) };
}

/// Runs `work` with `watch` told of every record checkpoint it writes.
pub fn watching_records<T>(watch: RecordTold, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<RecordTold>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            WATCH.with(|slot| *slot.borrow_mut() = previous);
        }
    }
    let _restore = Restore(WATCH.with(|slot| slot.borrow_mut().replace(watch)));
    work()
}

/// Called by the checkpoint seam with the record about to be written.
pub(super) fn told_record(transaction: &super::model::RenameTransaction) {
    let watch = WATCH.with(|slot| slot.borrow().clone());
    if let Some(watch) = watch {
        watch(transaction);
    }
}

impl Default for GatePause {
    fn default() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            waiting: Arc::new(Mutex::new(None)),
            bound: BRIEF_BOUND,
            poll: DEFAULT_POLL,
            on_wait: None,
        }
    }
}

impl GatePause {
    /// The long wait, for a caller that shows [`paused_sentence`] while it
    /// lasts and lets the person stop it.
    pub fn told() -> Self {
        Self {
            bound: DEFAULT_BOUND,
            ..Self::default()
        }
    }
}

thread_local! {
    static CURRENT: RefCell<Option<GatePause>> = const { RefCell::new(None) };
}

/// Runs `work` with `pause` in force for the journal checkpoints made on
/// this thread; the previous setting comes back afterwards.
pub fn during<T>(pause: GatePause, work: impl FnOnce() -> T) -> T {
    let _restore = install(pause);
    work()
}

/// Puts `pause` in force on this thread until the returned guard is dropped
/// (then the previous setting comes back).
#[must_use = "the pause ends when the guard is dropped"]
pub fn install(pause: GatePause) -> Installed {
    Installed(Some(CURRENT.with(|cell| cell.borrow_mut().replace(pause))))
}

/// See [`install`].
pub struct Installed(Option<Option<GatePause>>);

impl Drop for Installed {
    fn drop(&mut self) {
        if let Some(previous) = self.0.take() {
            CURRENT.with(|cell| *cell.borrow_mut() = previous);
        }
    }
}

/// Whether a refused checkpoint on this thread may wait and try again.
pub(super) fn may_wait() -> bool {
    pause_on() && CURRENT.with(|cell| cell.borrow().is_some())
}

/// Waits, within the pause in force, until the writer gate is open; at once
/// `true` when it is. `false`: still closed, stopped, or no pause in force.
/// The caller holds no library transaction, and checks again whatever it is
/// about to move.
pub(super) fn wait_until_open() -> bool {
    open_or_refused().is_ok()
}

/// [`wait_until_open`], with the gate's refusal when it stays closed. An open
/// gate is looked at again only every two seconds, so asking is cheap.
pub(super) fn open_or_refused() -> Result<(), crate::ArchiveFsError> {
    retry_while_gate_closed(|| super::writer_gate::check().map_err(crate::ArchiveFsError::Config))
}

/// Test seam: called before each journal checkpoint.
pub(super) fn before_checkpoint() {
    #[cfg(any(test, feature = "test-support"))]
    hooks::BEFORE_CHECKPOINT.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

/// Test seam: called before each file moves (forward or back) and before each
/// sheet is rewritten.
pub(crate) fn before_file_change() {
    #[cfg(any(test, feature = "test-support"))]
    hooks::BEFORE_FILE_CHANGE.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
}

/// Calls `attempt` (one journal checkpoint); while it is refused by the
/// writer gate and a pause is in force, waits and tries again.
pub(crate) fn retry_while_gate_closed<T>(
    mut attempt: impl FnMut() -> Result<T, crate::ArchiveFsError>,
) -> Result<T, crate::ArchiveFsError> {
    let first = attempt();
    let Err(error) = &first else {
        return first;
    };
    if !super::writer_gate::is_gate_refusal(&error.to_string()) {
        return first;
    }
    if !pause_on() {
        return first;
    }
    let Some(pause) = CURRENT.with(|cell| cell.borrow().clone()) else {
        return first;
    };
    let deadline = Instant::now() + pause.bound;
    let mut last = first;
    struct Clear(GatePause);
    impl Drop for Clear {
        fn drop(&mut self) {
            if let Ok(mut waiting) = self.0.waiting.lock() {
                *waiting = None;
            }
            if let Some(told) = &self.0.on_wait {
                told(None);
            }
            log::info!("The wait for the other EmuWiz is over.");
        }
    }
    log::warn!(
        "A change waits for another EmuWiz, at most {} s.",
        pause.bound.as_secs()
    );
    let _clear = Clear(pause.clone());
    let mut told = false;
    loop {
        let refusal = match &last {
            Err(error) if super::writer_gate::is_gate_refusal(&error.to_string()) => {
                error.to_string()
            }
            _ => return last,
        };
        if !told && let Some(tell) = &pause.on_wait {
            tell(Some(&refusal));
            told = true;
        }
        if let Ok(mut waiting) = pause.waiting.lock() {
            *waiting = Some(refusal);
        }
        // Wait in short slices so Cancel answers at once.
        let until = (Instant::now() + pause.poll).min(deadline);
        while Instant::now() < until {
            if pause.cancel.load(Ordering::Relaxed) {
                return last;
            }
            std::thread::sleep(Duration::from_millis(50).min(pause.poll));
        }
        #[cfg(any(test, feature = "test-support"))]
        hooks::ON_WAIT.with(|hook| {
            if let Some(hook) = hook.borrow_mut().as_mut() {
                hook();
            }
        });
        if pause.cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return last;
        }
        last = attempt();
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod hooks {
    use std::cell::RefCell;
    thread_local! {
        /// Called before each journal checkpoint on this thread.
        pub static BEFORE_CHECKPOINT: RefCell<Option<Box<dyn FnMut()>>> =
            const { RefCell::new(None) };
        /// Called before each file moves and each sheet is rewritten.
        pub static BEFORE_FILE_CHANGE: RefCell<Option<Box<dyn FnMut()>>> =
            const { RefCell::new(None) };
        /// Called each time a paused checkpoint is about to look again.
        pub static ON_WAIT: RefCell<Option<Box<dyn FnMut()>>> =
            const { RefCell::new(None) };
        /// Whether the pause is in force on this thread: as in the product
        /// ([`super::PAUSE_IN_PRODUCT`]) unless a test of the pause itself
        /// turns it on.
        pub static PAUSE_ON: std::cell::Cell<bool> =
            const { std::cell::Cell::new(super::PAUSE_IN_PRODUCT) };
    }
}
