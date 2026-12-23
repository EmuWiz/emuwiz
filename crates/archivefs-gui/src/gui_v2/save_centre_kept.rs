//! The Save Centre's last finished check, kept so the next opening shows it
//! at once (owner's library, 2026-12-23). It is only a picture of the past:
//! the page says when it is from and that it is being checked again, and no
//! action (restore, delete, move, back up) is offered on it. The fresh check
//! replaces it whole, so a save that has gone since disappears then.

use archivefs_core::persistent_state_inventory::PersistentStateInventory;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FORMAT: u32 = 2;
/// A larger file is not read (a kept list is a few MB at most).
const MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct KeptCheck {
    pub format_version: u32,
    /// When the check finished (Unix seconds).
    pub taken_unix: i64,
    pub inventory: PersistentStateInventory,
    pub modified: super::save_centre_rows::Modified,
    /// Each listed state's file-name match, as the check found it: the kept
    /// list never works one out on the window thread (review C B1).
    pub name_matches: super::saves_states::NameMatches,
}

/// Where the last check is kept, in EmuWiz's own data folder.
pub(super) fn default_path() -> Option<PathBuf> {
    archivefs_core::app_dirs::data_path("save-centre-last-check.json").ok()
}

/// Keeps a finished check, written whole (0600). Worker thread only.
pub(super) fn keep(
    path: &Path,
    taken_unix: i64,
    inventory: &PersistentStateInventory,
    modified: &super::save_centre_rows::Modified,
    name_matches: &super::saves_states::NameMatches,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let kept = KeptCheck {
        format_version: FORMAT,
        taken_unix,
        inventory: inventory.clone(),
        modified: modified.clone(),
        name_matches: name_matches.clone(),
    };
    archivefs_core::save_library::state_origin::save_json(path, &kept)
}

/// Keeps an accepted check on a short thread of its own. Checks are kept in
/// the order they were accepted: a slower write of an older one never
/// replaces a newer one.
#[cfg(not(test))]
pub(super) fn keep_in_background(
    inventory: PersistentStateInventory,
    modified: super::save_centre_rows::Modified,
    name_matches: super::saves_states::NameMatches,
) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ACCEPTED: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
    let number = ACCEPTED.fetch_add(1, Ordering::SeqCst) + 1;
    let taken = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |after| i64::try_from(after.as_secs()).unwrap_or(0));
    let _ = std::thread::Builder::new()
        .name("save-centre-keep".into())
        .spawn(move || {
            let mut written = WRITTEN
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *written > number {
                return;
            }
            if let Some(path) = default_path()
                && let Err(error) = keep(&path, taken, &inventory, &modified, &name_matches)
            {
                log::debug!("save centre: the last check was not kept: {error}");
                return;
            }
            *written = number;
        });
}

/// The kept check, if there is a readable one of this format. A missing,
/// linked, oversized or unreadable file is none. Never on the page's thread.
pub(super) fn read(path: &Path) -> Option<KeptCheck> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    if file.metadata().ok()?.len() > MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut bytes).ok()?;
    let kept: KeptCheck = serde_json::from_slice(&bytes).ok()?;
    (kept.format_version == FORMAT).then_some(kept)
}

/// "From 19:20 today" in the person's words, for the kept check's note.
pub(super) fn from_words(taken_unix: i64, now_unix: i64) -> String {
    let age = now_unix.saturating_sub(taken_unix).max(0);
    if age < 60 {
        "from just now".into()
    } else if age < 3600 {
        format!(
            "from {} minute{} ago",
            age / 60,
            if age / 60 == 1 { "" } else { "s" }
        )
    } else if age < 86_400 {
        format!(
            "from {} hour{} ago",
            age / 3600,
            if age / 3600 == 1 { "" } else { "s" }
        )
    } else {
        let days = age / 86_400;
        format!("from {days} day{} ago", if days == 1 { "" } else { "s" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inventory() -> PersistentStateInventory {
        PersistentStateInventory {
            records: Vec::new(),
            warnings: vec!["a warning".into()],
            roots_inspected: 3,
            read_only: true,
        }
    }

    #[test]
    fn a_kept_check_comes_back_as_it_was_and_a_link_or_other_format_is_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data").join("save-centre-last-check.json");
        let mut modified = super::super::save_centre_rows::Modified::new();
        modified.insert(PathBuf::from("/saves/a.srm"), 1_700_000_000);
        let mut matches = super::super::saves_states::NameMatches::new();
        matches.insert(
            PathBuf::from("/states/a.state"),
            archivefs_core::save_library::state_names::FilenameMatch::Unique(7),
        );
        keep(&path, 1_766_500_000, &inventory(), &modified, &matches).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let kept = read(&path).unwrap();
        assert_eq!(kept.taken_unix, 1_766_500_000);
        assert_eq!(kept.inventory, inventory());
        assert_eq!(kept.modified, modified);
        assert_eq!(
            kept.name_matches, matches,
            "matches are kept, not worked out again"
        );

        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read(&link).is_none(), "a link is not followed");
        std::fs::write(&path, b"{\"format_version\":99}").unwrap();
        assert!(read(&path).is_none());
        assert!(read(&dir.path().join("missing.json")).is_none());
    }

    #[test]
    fn the_note_says_how_old_the_kept_check_is() {
        assert_eq!(from_words(1000, 1030), "from just now");
        assert_eq!(from_words(1000, 1000 + 60), "from 1 minute ago");
        assert_eq!(from_words(1000, 1000 + 7200), "from 2 hours ago");
        assert_eq!(from_words(1000, 1000 + 86_400 * 3), "from 3 days ago");
        assert_eq!(from_words(2000, 1000), "from just now");
    }
}
