//! The WHDLoad name list for Game Details: read once, off the UI thread.
//!
//! The list is the copy the "Get WHDLoad names" button keeps in the data
//! folder (see `archivefs_core::identity_source::whdload::names_source`).
//! Nothing is fetched here. Until the first read is done, and when no copy was
//! ever fetched, a game simply has no such row. After the button keeps a new
//! copy, [`reload`] makes the next lookup read it.

use std::path::Path;
use std::sync::{Arc, Mutex};

use archivefs_core::identity_source::whdload::names::{WhdloadName, WhdloadNameIndex};
use archivefs_core::identity_source::whdload::names_source;

#[derive(Default)]
struct State {
    /// A read has been started and has not finished.
    reading: bool,
    /// A read is wanted (never read yet, or a new copy was kept).
    wanted: bool,
    index: Option<Arc<WhdloadNameIndex>>,
}

static STATE: Mutex<State> = Mutex::new(State {
    reading: false,
    wanted: true,
    index: None,
});

/// True while a read is going on (the caller repaints).
pub(super) fn reading() -> bool {
    STATE.lock().is_ok_and(|state| state.reading)
}

/// A new copy was kept: the next lookup reads it.
pub(super) fn reload() {
    if let Ok(mut state) = STATE.lock() {
        state.wanted = true;
    }
}

fn read_kept_copy() -> Option<WhdloadNameIndex> {
    let root = archivefs_core::app_dirs::data_dir().ok()?;
    names_source::load_index(&names_source::store_in(&root).ok()?)
}

/// What the list says about `path`, or `None` (no copy kept, still reading, no
/// entry that names exactly this install).
pub(super) fn name_for(path: &Path) -> Option<WhdloadName> {
    let index = {
        let mut state = STATE.lock().ok()?;
        if state.wanted && !state.reading {
            state.wanted = false;
            state.reading = true;
            std::thread::spawn(|| {
                let index = read_kept_copy().map(Arc::new);
                if let Ok(mut state) = STATE.lock() {
                    state.index = index;
                    state.reading = false;
                }
            });
        }
        state.index.clone()?
    };
    index.lookup(path).cloned()
}
