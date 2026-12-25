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

/// How long a step waits for the gate before it stops.
pub const DEFAULT_BOUND: Duration = Duration::from_secs(120);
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

/// What a page says while a change waits for the writer gate.
pub fn paused_sentence(refusal: &str) -> String {
    let who = refusal
        .split_once(": ")
        .map(|(_, rest)| {
            rest.split(". It does not")
                .next()
                .unwrap_or(rest)
                .to_string()
        })
        .unwrap_or_else(|| refusal.to_string());
    format!(
        "Paused: another EmuWiz that is already running ({who}) keeps this from being recorded safely. It goes on by itself when that EmuWiz is closed; after two minutes it stops part-way and says which games have their new names. Cancel stops waiting now."
    )
}

impl Default for GatePause {
    fn default() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            waiting: Arc::new(Mutex::new(None)),
            bound: DEFAULT_BOUND,
            poll: DEFAULT_POLL,
            on_wait: None,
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

/// Calls `attempt` (one journal checkpoint); while it is refused by the
/// writer gate and a pause is in force, waits and tries again.
pub(crate) fn retry_while_gate_closed<T>(
    mut attempt: impl FnMut() -> Result<T, crate::ArchiveFsError>,
) -> Result<T, crate::ArchiveFsError> {
    #[cfg(any(test, feature = "test-support"))]
    hooks::BEFORE_CHECKPOINT.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
    let first = attempt();
    let Err(error) = &first else {
        return first;
    };
    if !super::writer_gate::is_older_writer_refusal(&error.to_string()) {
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
        }
    }
    let _clear = Clear(pause.clone());
    let mut told = false;
    loop {
        let refusal = match &last {
            Err(error) if super::writer_gate::is_older_writer_refusal(&error.to_string()) => {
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
        /// Called each time a paused checkpoint is about to look again.
        pub static ON_WAIT: RefCell<Option<Box<dyn FnMut()>>> =
            const { RefCell::new(None) };
    }
}
