//! A rename whose waiting artwork was dealt with by a repair: recorded beside
//! its mark, saying what was done and what was kept both. History is not
//! touched. A mark made after the record (an Undo, say) waits again.

use super::follow_waiting::{Waiting, note_of};
use super::picture_repair::{RepairPlan, StepKind};
use super::playlist_follow::{mark_follow_pending, record_folder};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    pub repair_operation: String,
    pub created: Vec<PathBuf>,
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// (original, where it is kept, the identical copy under its correct name)
    pub quarantined: Vec<(PathBuf, PathBuf, PathBuf)>,
    /// (the name, the different picture kept beside it)
    pub alternatives: Vec<(PathBuf, PathBuf)>,
    /// Kept both: the file that stayed, and the name it could not take.
    pub conflicts: Vec<(PathBuf, PathBuf)>,
}

fn file(journal_dir: &Path, history_id: &str, kind: &str) -> PathBuf {
    record_folder(journal_dir).join(format!("{history_id}.{kind}"))
}

/// Whether `history_id` was settled and nothing has marked it since.
#[must_use]
pub fn is_settled(journal_dir: &Path, history_id: &str) -> bool {
    let written = |kind| {
        std::fs::metadata(file(journal_dir, history_id, kind))
            .and_then(|meta| meta.modified())
            .ok()
    };
    written("settled").is_some_and(|settled| written("pending").is_none_or(|mark| mark <= settled))
}

fn of_the_rename(journal_dir: &Path, operation: &str) -> Vec<String> {
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    journals
        .iter()
        .filter(|journal| {
            super::game_rename::rename_group_of(journal)
                .is_some_and(|group| group.operation() == operation)
        })
        .map(|journal| journal.transaction_id.clone())
        .collect()
}

/// Settles the marks of `plan`'s rename that wait for a picture: the record is
/// made durable first, and only then is the mark removed. Marks waiting for a
/// list, or for anything else, stay.
pub(super) fn settle(journal_dir: &Path, plan: &RepairPlan) -> Result<usize, String> {
    let mut record = Settled {
        repair_operation: plan.operation.clone(),
        conflicts: plan.conflicts.clone(),
        alternatives: plan.alternatives.clone(),
        ..Settled::default()
    };
    for step in &plan.steps {
        match step.kind {
            StepKind::Copy => record.created.push(step.to.clone()),
            StepKind::Move => record.moved.push((step.from.clone(), step.to.clone())),
            StepKind::GiveWay => record.quarantined.extend(
                step.quarantine
                    .clone()
                    .map(|kept| (step.from.clone(), kept, step.to.clone())),
            ),
        }
    }
    let text = serde_json::to_vec(&record).map_err(|error| error.to_string())?;
    let fail = |error: std::io::Error| format!("The repair could not be recorded: {error}");
    let mut settled = 0;
    for id in of_the_rename(journal_dir, &plan.operation) {
        let waits_for_a_picture =
            note_of(journal_dir, &id).is_some_and(|note| matches!(note.why, Waiting::Artwork(_)));
        if !waits_for_a_picture {
            continue;
        }
        let path = file(journal_dir, &id, "settled");
        let partial = file(journal_dir, &id, "settled-partial");
        let mut out = std::fs::File::create(&partial).map_err(fail)?;
        out.write_all(&text).map_err(fail)?;
        out.sync_all().map_err(fail)?;
        std::fs::rename(&partial, &path).map_err(fail)?;
        std::fs::File::open(record_folder(journal_dir))
            .and_then(|folder| folder.sync_all())
            .map_err(fail)?;
        std::fs::remove_file(file(journal_dir, &id, "pending")).map_err(fail)?;
        settled += 1;
    }
    Ok(settled)
}

/// After the repair was undone: its renames wait again.
pub(super) fn unsettle(journal_dir: &Path, operation: &str) -> Result<(), String> {
    for id in of_the_rename(journal_dir, operation) {
        match std::fs::remove_file(file(journal_dir, &id, "settled")) {
            Ok(()) => mark_follow_pending(journal_dir, &id),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("The repair record could not be removed: {error}")),
        }
    }
    Ok(())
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
