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
}

impl Default for GatePause {
    fn default() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            waiting: Arc::new(Mutex::new(None)),
            bound: DEFAULT_BOUND,
            poll: DEFAULT_POLL,
        }
    }
}

thread_local! {
    static CURRENT: RefCell<Option<GatePause>> = const { RefCell::new(None) };
}

/// Runs `work` with `pause` in force for the journal checkpoints made on
/// this thread; the previous setting comes back afterwards.
pub fn during<T>(pause: GatePause, work: impl FnOnce() -> T) -> T {
    struct Restore(Option<GatePause>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            CURRENT.with(|cell| *cell.borrow_mut() = previous);
        }
    }
    let _restore = Restore(CURRENT.with(|cell| cell.borrow_mut().replace(pause)));
    work()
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
    struct Clear(Arc<Mutex<Option<String>>>);
    impl Drop for Clear {
        fn drop(&mut self) {
            if let Ok(mut waiting) = self.0.lock() {
                *waiting = None;
            }
        }
    }
    let _clear = Clear(pause.waiting.clone());
    loop {
        let refusal = match &last {
            Err(error) if super::writer_gate::is_older_writer_refusal(&error.to_string()) => {
                error.to_string()
            }
            _ => return last,
        };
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
