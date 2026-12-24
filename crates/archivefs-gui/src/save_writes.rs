//! Save writes made outside the background worker's commands: the PS2 Save
//! Vault's restores and the Save Editor's Apply and Undo run on their own
//! threads. Each holds a [`Writing`] while it writes, so the Save Centre can
//! treat it like its own save changes: a check running meanwhile is dropped
//! and the list is checked again afterwards (review C, R6).

use std::sync::atomic::{AtomicU64, Ordering};

static ACTIVE: AtomicU64 = AtomicU64::new(0);
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// Held for as long as a save is being written; dropping it (also when the
/// writer fails or panics) counts the write as finished.
#[must_use = "the write counts as finished as soon as this is dropped"]
pub(crate) struct Writing(());

pub(crate) fn writing() -> Writing {
    ACTIVE.fetch_add(1, Ordering::SeqCst);
    Writing(())
}

impl Drop for Writing {
    fn drop(&mut self) {
        // Finished first, so a reader never sees neither running nor done.
        FINISHED.fetch_add(1, Ordering::SeqCst);
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// (writes running now, writes finished so far).
pub(crate) fn status() -> (u64, u64) {
    // Tests run side by side in one process: a Save Editor test writing
    // must not make another test's Save Centre drop its check. The page's
    // handling is tested with explicit values instead.
    #[cfg(test)]
    return (0, 0);
    #[cfg(not(test))]
    (
        ACTIVE.load(Ordering::SeqCst),
        FINISHED.load(Ordering::SeqCst),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_write_is_running_while_held_and_finished_once_dropped() {
        let before = FINISHED.load(Ordering::SeqCst);
        let held = writing();
        assert!(ACTIVE.load(Ordering::SeqCst) >= 1);
        drop(held);
        assert!(FINISHED.load(Ordering::SeqCst) > before);
        // Also when the writer fails with a panic.
        let after = FINISHED.load(Ordering::SeqCst);
        let _ = std::panic::catch_unwind(|| {
            let _held = writing();
            panic!("writer failed");
        });
        assert!(FINISHED.load(Ordering::SeqCst) > after);
    }
}
