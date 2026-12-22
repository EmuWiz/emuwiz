//! Emulators whose chosen installation the player asked EmuWiz to keep:
//! EmuWiz never switches such an emulator to another copy by itself.
//!
//! A file of its own (`installation_keep.json`, a list of emulator ids) so
//! the installation choices file keeps exactly the format older versions
//! read. A missing file means nothing is kept; a file that exists but cannot
//! be read is reported, never read as "nothing kept", and never saved over.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const FILE_NAME: &str = "installation_keep.json";

/// The keep file exists but cannot be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadableKeep {
    pub file: PathBuf,
}

/// The kept emulator ids (lower case). Missing file: none.
pub fn load_at(file: &Path) -> Result<BTreeSet<String>, UnreadableKeep> {
    let unreadable = || UnreadableKeep {
        file: file.to_path_buf(),
    };
    match std::fs::read_to_string(file) {
        Ok(text) => serde_json::from_str::<BTreeSet<String>>(&text)
            .map(|ids| ids.into_iter().map(|id| id.to_ascii_lowercase()).collect())
            .map_err(|_| unreadable()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(_) => Err(unreadable()),
    }
}

/// Saves the kept ids, flushed to disk before replacing the old file.
pub fn save_at(file: &Path, kept: &BTreeSet<String>) -> std::io::Result<()> {
    use std::io::Write;
    let text = serde_json::to_string_pretty(kept).map_err(std::io::Error::other)?;
    let temporary = file.with_extension("json.part");
    let mut part = std::fs::File::create(&temporary)?;
    part.write_all(text.as_bytes())?;
    part.sync_all()?;
    drop(part);
    std::fs::rename(&temporary, file)
}

/// Whether `emulator_id`'s choice is kept. An unreadable file answers
/// `Err`: callers must then not switch, exactly as if it were kept.
pub fn is_kept(emulator_id: &str) -> Result<bool, UnreadableKeep> {
    #[cfg(test)]
    if let Some(kept) = TEST_KEPT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
    {
        return kept.map(|kept| kept.contains(&emulator_id.to_ascii_lowercase()));
    }
    let Ok(file) = crate::app_dirs::config_path(FILE_NAME) else {
        return Ok(false);
    };
    load_at(&file).map(|kept| kept.contains(&emulator_id.to_ascii_lowercase()))
}

/// Keeps or releases one emulator's choice. Refused when the file cannot
/// be read, so a damaged file is never overwritten.
pub fn set_kept(emulator_id: &str, keep: bool) -> Result<(), UnreadableKeep> {
    let Ok(file) = crate::app_dirs::config_path(FILE_NAME) else {
        return Ok(());
    };
    let mut kept = load_at(&file)?;
    let id = emulator_id.to_ascii_lowercase();
    if keep {
        kept.insert(id);
    } else {
        kept.remove(&id);
    }
    save_at(&file, &kept).map_err(|_| UnreadableKeep { file })
}

/// Tests set the keep list here instead of the real config folder.
#[cfg(test)]
pub(crate) static TEST_KEPT: std::sync::Mutex<Option<Result<BTreeSet<String>, UnreadableKeep>>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_for_test(kept: Option<Result<BTreeSet<String>, UnreadableKeep>>) {
    *TEST_KEPT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = kept;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_is_nothing_kept_and_damaged_is_never_nothing_kept() {
        let folder = tempfile::TempDir::new().unwrap();
        let file = folder.path().join(FILE_NAME);
        assert_eq!(load_at(&file), Ok(BTreeSet::new()));
        save_at(&file, &BTreeSet::from(["xemu".to_string()])).unwrap();
        assert_eq!(load_at(&file), Ok(BTreeSet::from(["xemu".to_string()])));
        std::fs::write(&file, b"[\"xem").unwrap();
        assert!(load_at(&file).is_err());
    }
}
