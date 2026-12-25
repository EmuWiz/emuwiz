//! A live count of finished entries for a progress bar, in both directions:
//! an entry is told once when it is applied and once when it is put back.
//! Telling changes nothing about what is done, or about the order of the
//! journal, the move and the save.

use std::cell::RefCell;
use std::sync::Arc;

use super::model::TransactionEntry;

/// Told of each entry as it finishes (applied, or put back by Undo).
pub type EntryDoneObserver = Arc<dyn Fn(&TransactionEntry) + Send + Sync>;

thread_local! {
    static ON_ENTRY_DONE: RefCell<Option<EntryDoneObserver>> = const { RefCell::new(None) };
}

/// While the returned guard lives, every entry that THIS thread applies or
/// puts back is passed to `observer`. Create it on the thread that runs the
/// apply or the Undo (the GUI's worker). The previous observer comes back
/// when the guard is dropped, so guards may nest.
#[must_use = "the observer is removed again when the guard is dropped"]
pub fn observe_entries_done(observer: Option<EntryDoneObserver>) -> EntriesDoneGuard {
    EntriesDoneGuard(ON_ENTRY_DONE.with(|cell| cell.replace(observer)))
}

/// See [`observe_entries_done`].
pub struct EntriesDoneGuard(Option<EntryDoneObserver>);

impl Drop for EntriesDoneGuard {
    fn drop(&mut self) {
        let previous = self.0.take();
        ON_ENTRY_DONE.with(|cell| cell.replace(previous));
    }
}

/// Called by the executor and by Undo once an entry has finished.
pub(crate) fn entry_done(entry: &TransactionEntry) {
    // Cloned out first, so an observer that itself applies or undoes cannot
    // hit a borrowed cell.
    let observer = ON_ENTRY_DONE.with(|cell| cell.borrow().clone());
    if let Some(observer) = observer {
        observer(entry);
    }
}
