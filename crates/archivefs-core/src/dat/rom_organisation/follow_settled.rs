//! A rename whose waiting artwork was dealt with by a repair is recorded
//! beside its mark. History is not touched. A mark made after the record (an
//! Undo, say) waits again.

#[cfg(test)]
use super::playlist_follow::mark_follow_pending;
use super::playlist_follow::record_folder;
use std::path::{Path, PathBuf};

pub(super) fn file(journal_dir: &Path, history_id: &str, kind: &str) -> PathBuf {
    record_folder(journal_dir).join(format!("{history_id}.{kind}"))
}

/// Whether `history_id` was settled and nothing has marked it since. A mark
/// that names a failure always counts, whatever the clock says.
#[must_use]
pub fn is_settled(journal_dir: &Path, history_id: &str) -> bool {
    use super::follow_waiting::{Waiting, note_of};
    if note_of(journal_dir, history_id)
        .is_some_and(|note| matches!(note.why, Waiting::Failed { .. }))
    {
        return false;
    }
    let written = |kind| {
        std::fs::metadata(file(journal_dir, history_id, kind))
            .and_then(|meta| meta.modified())
            .ok()
    };
    written("settled").is_some_and(|settled| written("pending").is_none_or(|mark| mark <= settled))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settled_rename_waits_again_only_when_marked_afterwards() {
        let dir = tempfile::tempdir().unwrap();
        let folder = record_folder(dir.path());
        std::fs::create_dir_all(&folder).unwrap();
        mark_follow_pending(dir.path(), "1-1");
        assert!(!is_settled(dir.path(), "1-1"));
        std::fs::write(folder.join("1-1.settled"), "{}").unwrap();
        assert!(is_settled(dir.path(), "1-1"));
        assert_eq!(
            super::super::playlist_follow::pending_follow_count(dir.path()),
            0
        );
        std::fs::remove_file(folder.join("1-1.pending")).unwrap();
        assert!(is_settled(dir.path(), "1-1"));
        std::thread::sleep(std::time::Duration::from_millis(50));
        mark_follow_pending(dir.path(), "1-1");
        assert!(!is_settled(dir.path(), "1-1"));
    }
}
