//! The WHDLoad name list for Game Details: read once, off the UI thread.
//!
//! The list is a file the person (or the existing downloader) put in the data
//! folder (`whdload/whdload_db.json`). Nothing is fetched here. Until the
//! first read is done, and when there is no file, a game simply has no such
//! row.

use std::path::Path;
use std::sync::OnceLock;

use archivefs_core::identity_source::whdload::names::{
    DATA_FILE_NAME, WhdloadName, WhdloadNameIndex,
};

/// The list once read (`None` inside: no file or an unreadable one).
static INDEX: OnceLock<Option<WhdloadNameIndex>> = OnceLock::new();
/// Set when the one read has been started.
static STARTED: OnceLock<()> = OnceLock::new();

/// The list's place: the `whdload` folder of the data folder.
fn data_file() -> Option<std::path::PathBuf> {
    Some(
        archivefs_core::app_dirs::data_dir()
            .ok()?
            .join("whdload")
            .join(DATA_FILE_NAME),
    )
}

/// True while the first read is still going on (the caller repaints).
pub(super) fn reading() -> bool {
    STARTED.get().is_some() && INDEX.get().is_none()
}

/// What the list says about `path`, or `None` (no list, still reading, no
/// entry that names exactly this install).
pub(super) fn name_for(path: &Path) -> Option<WhdloadName> {
    if STARTED.set(()).is_ok() {
        std::thread::spawn(|| {
            let index = data_file()
                .and_then(|file| WhdloadNameIndex::from_file(&file))
                .and_then(Result::ok);
            let _ = INDEX.set(index);
        });
    }
    INDEX.get()?.as_ref()?.lookup(path).cloned()
}
