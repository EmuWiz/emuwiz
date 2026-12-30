//! Writes and removes the records [`super::super::follow_settled`] reads.

use super::super::follow_settled::file;
use super::super::follow_waiting::{Waiting, note_of};
use super::super::playlist_follow::{mark_follow_pending, record_folder};
use super::{RepairPlan, StepKind};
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

fn of_the_rename(journal_dir: &Path, operation: &str) -> Vec<String> {
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    journals
        .iter()
        .filter(|journal| {
            crate::dat::rom_organisation::game_rename::rename_group_of(journal)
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
        match std::fs::remove_file(file(journal_dir, &id, "pending")) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(fail(error)),
            _ => {}
        }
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
