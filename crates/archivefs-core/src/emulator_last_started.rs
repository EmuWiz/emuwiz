//! Which installation of an emulator EmuWiz last started.
//!
//! Used for one thing: when the player has made no choice and several copies
//! of an emulator are installed, the copy they last played with is the one
//! Play starts, and the card says so. It is a separate file from the saved
//! choices and is never shown as the player's choice (it never appears in
//! `emulator_install_choice::get`); an explicit choice always wins over it.
//!
//! A file that is missing or cannot be read means "no automatic pick", never
//! an error for the player, and an unreadable file is never written over.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::emulator_install_choice::{Choice, load_checked, save_at};

#[cfg_attr(any(test, feature = "test-support"), allow(dead_code))]
const FILE_NAME: &str = "emulator_last_started.json";

/// The file as read once; `None` until first read. Replaced on every write.
static CACHE: Mutex<Option<BTreeMap<String, Choice>>> = Mutex::new(None);

fn key(emulator_id: &str) -> String {
    emulator_id.to_ascii_lowercase()
}

/// The installation of `emulator_id` last started, if known.
#[must_use]
pub fn last_started(emulator_id: &str) -> Option<Choice> {
    // Test builds never read the player's real file: only what a test noted.
    #[cfg(any(test, feature = "test-support"))]
    let found = TEST_LAST.with(|last| last.borrow().get(&key(emulator_id)).cloned());
    #[cfg(not(any(test, feature = "test-support")))]
    let found = {
        let mut cache = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache
            .get_or_insert_with(|| {
                crate::app_dirs::config_path(FILE_NAME)
                    .ok()
                    .and_then(|file| load_checked(&file).ok())
                    .unwrap_or_default()
            })
            .get(&key(emulator_id))
            .cloned()
    };
    found
}

/// Notes that `emulator_id` was started as `started`. Best effort: a failure
/// is silent, and a file that cannot be read is left as it is.
pub fn note_started(emulator_id: &str, started: Choice) {
    #[cfg(any(test, feature = "test-support"))]
    {
        TEST_LAST.with(|last| last.borrow_mut().insert(key(emulator_id), started));
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        let Ok(file) = crate::app_dirs::config_path(FILE_NAME) else {
            return;
        };
        note_started_at(&file, emulator_id, started);
    }
}

/// [`note_started`] for the file `file`: written whole, flushed and renamed
/// into place; a file that exists but cannot be read is never replaced.
pub fn note_started_at(file: &Path, emulator_id: &str, started: Choice) {
    let Ok(mut known) = load_checked(file) else {
        return;
    };
    if known.get(&key(emulator_id)) == Some(&started) {
        return;
    }
    known.insert(key(emulator_id), started);
    if save_at(file, &known).is_ok() {
        *CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(known);
    }
}

/// The program or Flatpak a started process is, as a choice. A native program
/// is the path it was started with; a Flatpak is its application id.
#[must_use]
pub fn started_as(executable: &Path, arguments: &[String], flatpak_app_id: Option<&str>) -> Choice {
    match flatpak_app_id {
        Some(app_id) => Choice::Flatpak {
            app_id: app_id.to_string(),
        },
        None => {
            let _ = arguments;
            Choice::Path {
                path: PathBuf::from(executable),
            }
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_LAST: std::cell::RefCell<BTreeMap<String, Choice>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
}

/// Tests only: forget what was noted on this thread.
#[cfg(any(test, feature = "test-support"))]
pub fn forget_for_test() {
    TEST_LAST.with(|last| last.borrow_mut().clear());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_noted_start_is_written_atomically_and_a_bad_file_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE_NAME);
        let one = Choice::Path {
            path: PathBuf::from("/apps/one"),
        };
        note_started_at(&file, "PPSSPP", one.clone());
        assert_eq!(load_checked(&file).unwrap().get("ppsspp"), Some(&one));
        // A second emulator is added beside the first.
        let two = Choice::Flatpak {
            app_id: "org.ppsspp.PPSSPP".into(),
        };
        note_started_at(&file, "xemu", two.clone());
        let known = load_checked(&file).unwrap();
        assert_eq!(known.get("ppsspp"), Some(&one));
        assert_eq!(known.get("xemu"), Some(&two));
        // A file that cannot be read is left exactly as it is.
        std::fs::write(&file, b"{ not json").unwrap();
        note_started_at(&file, "PPSSPP", two);
        assert_eq!(std::fs::read(&file).unwrap(), b"{ not json");
    }
}
