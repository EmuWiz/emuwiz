//! Writes and removes the records [`super::super::follow_settled`] reads.

use super::super::follow_left::{a_name_clash, first_failure};
use super::super::follow_settled::file;
use super::super::follow_waiting::{Waiting, keep_failed, note_of};
use super::super::playlist_follow::{
    FollowKind, PlaylistEvent, Target, append_event, events_of, mark_follow_pending, record_folder,
};
use super::{LEFT_UNKNOWN, RepairPlan, StepKind, there, under_temporary_name};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    pub repair_operation: String,
    /// The waiting mark as it was, to be put back by Undo.
    #[serde(default)]
    pub mark: String,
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
/// list, or for anything else, stay. A rename with a file that failed for a
/// reason of its own keeps (or gets) a mark that names it.
/// Returns the files History no longer shows as waiting though the repair left
/// them where they are.
pub(super) fn settle(journal_dir: &Path, plan: &RepairPlan) -> Result<BTreeSet<PathBuf>, String> {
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
    let fail = |error: std::io::Error| format!("The repair could not be recorded: {error}");
    let mut dropped = BTreeSet::new();
    for id in of_the_rename(journal_dir, &plan.operation) {
        dropped.extend(leftovers_repaired(journal_dir, &id, plan)?);
        let waits_for_a_picture = note_of(journal_dir, &id)
            .is_some_and(|note| matches!(note.why, Waiting::Artwork(_) | Waiting::Failed { .. }));
        let failed = followed(journal_dir, &id).and_then(|event| {
            let failure = first_failure(&event.skipped)?.clone();
            Some((failure, event.moves))
        });
        if !waits_for_a_picture && failed.is_none() {
            continue;
        }
        // The mark as it was before any repair: an earlier round's record has
        // it, else the mark itself.
        record.mark = match std::fs::read(file(journal_dir, &id, "settled")) {
            Ok(text) => {
                serde_json::from_slice::<Settled>(&text)
                    .map_err(|error| error.to_string())?
                    .mark
            }
            Err(_) => {
                std::fs::read_to_string(file(journal_dir, &id, "pending")).unwrap_or_default()
            }
        };
        let text = serde_json::to_vec(&record).map_err(|error| error.to_string())?;
        let path = file(journal_dir, &id, "settled");
        let partial = file(journal_dir, &id, "settled-partial");
        let mut out = std::fs::File::create(&partial).map_err(fail)?;
        out.write_all(&text).map_err(fail)?;
        out.sync_all().map_err(fail)?;
        std::fs::rename(&partial, &path).map_err(fail)?;
        std::fs::File::open(record_folder(journal_dir))
            .and_then(|folder| folder.sync_all())
            .map_err(fail)?;
        if let Some(((failed, why), moves)) = failed {
            let why = Waiting::Failed { file: failed, why };
            keep_failed(journal_dir, &id, &why, &moves.into_iter().collect());
            continue;
        }
        match std::fs::remove_file(file(journal_dir, &id, "pending")) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(fail(error)),
            _ => {}
        }
    }
    Ok(dropped)
}

/// After the repair was undone: its renames wait again.
pub(super) fn unsettle(journal_dir: &Path, operation: &str) -> Result<(), String> {
    for id in of_the_rename(journal_dir, operation) {
        // The mark as it was is put back last, over the plain one.
        leftovers_wait_again(journal_dir, &id)?;
        match std::fs::remove_file(file(journal_dir, &id, "untouched")) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("The repair's note could not be cleared: {error}"));
            }
            _ => {}
        }
        wait_again(journal_dir, &id)?;
    }
    Ok(())
}

/// History's latest word on `id`'s pictures beside the games.
fn followed(journal_dir: &Path, id: &str) -> Option<PlaylistEvent> {
    events_of(journal_dir, id).into_iter().rev().find(|event| {
        event.target == Target::RomMedia && event.kind == FollowKind::Follow && !event.planned
    })
}

/// The follow left pictures of this step behind and the repair has dealt with
/// some of them: History gets a later entry, which is what the follow goes by,
/// naming only those still there that the repair did not take, with why. The
/// first entry replaced is kept for the repair's Undo.
fn leftovers_repaired(
    journal_dir: &Path,
    id: &str,
    plan: &RepairPlan,
) -> Result<Vec<PathBuf>, String> {
    let Some(left) = followed(journal_dir, id).filter(|event| !event.skipped.is_empty()) else {
        return Ok(Vec::new());
    };
    let taken: BTreeSet<&PathBuf> = plan.steps.iter().map(|step| &step.from).collect();
    let why: std::collections::BTreeMap<&PathBuf, &String> =
        plan.left.iter().map(|(file, why)| (file, why)).collect();
    let remaining: Vec<(PathBuf, String)> = left
        .skipped
        .iter()
        .filter(|(file, _)| there(file) && !taken.contains(file))
        .filter_map(|(file, said)| match why.get(file) {
            Some(why) => Some((file.clone(), (*why).clone())),
            None if under_temporary_name(file) => Some((file.clone(), LEFT_UNKNOWN.into())),
            // A name the repair has no quarrel with: the follow's clash over
            // it is over. Anything else it said still stands.
            None => (!a_name_clash(said)).then(|| (file.clone(), said.clone())),
        })
        .collect();
    if remaining == left.skipped {
        return Ok(Vec::new());
    }
    let still: BTreeSet<&PathBuf> = remaining.iter().map(|(file, _)| file).collect();
    let dropped: Vec<PathBuf> = left
        .skipped
        .iter()
        .map(|(file, _)| file)
        .filter(|file| there(file) && !taken.contains(file) && !still.contains(file))
        .cloned()
        .collect();
    let same_size: BTreeSet<&PathBuf> = plan.same_size_there.iter().collect();
    let untouched = dropped
        .iter()
        .filter(|file| same_size.contains(file))
        .count();
    if untouched > 0 {
        // Beside the record, as a number with its reason.
        let note = serde_json::json!({
            "files": untouched,
            "why": "not touched: a same-size picture is already at the wanted name",
        });
        std::fs::write(file(journal_dir, id, "untouched"), note.to_string())
            .map_err(|error| format!("The repair could not be recorded: {error}"))?;
    }
    let kept = file(journal_dir, id, "repaired");
    if !kept.exists() {
        // Said so for Undo, which must not give this rename a mark it never had.
        if !file(journal_dir, id, "pending").exists() {
            std::fs::write(file(journal_dir, id, "unmarked"), "")
                .map_err(|error| format!("The repair could not be recorded: {error}"))?;
        }
        let text = serde_json::to_vec(&left).map_err(|error| error.to_string())?;
        std::fs::write(kept, text)
            .map_err(|error| format!("The repair could not be recorded: {error}"))?;
    }
    let cleared = PlaylistEvent {
        at_unix: crate::dat::sources::now_unix(),
        items: 0,
        rewritten: Vec::new(),
        identities: Vec::new(),
        moved_entries: Vec::new(),
        skipped: remaining,
        ..left
    };
    append_event(&record_folder(journal_dir), id, &cleared)?;
    Ok(dropped)
}

/// The repair was undone: what had been left is left again, and waits.
fn leftovers_wait_again(journal_dir: &Path, id: &str) -> Result<(), String> {
    let kept = file(journal_dir, id, "repaired");
    let fail = |error: std::io::Error| format!("The warning could not be put back: {error}");
    let left: PlaylistEvent = match std::fs::read(&kept) {
        Ok(text) => serde_json::from_slice(&text).map_err(|error| error.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(fail(error)),
    };
    // Only what it skipped is said again: its moves were recorded already.
    let again = PlaylistEvent {
        at_unix: crate::dat::sources::now_unix(),
        items: 0,
        rewritten: Vec::new(),
        identities: Vec::new(),
        moved_entries: Vec::new(),
        ..left
    };
    append_event(&record_folder(journal_dir), id, &again)?;
    // A mark that is there stays as it reads; none is made where none was.
    let unmarked = file(journal_dir, id, "unmarked");
    if unmarked.exists() {
        std::fs::remove_file(unmarked).map_err(fail)?;
    } else if !file(journal_dir, id, "pending").exists() {
        mark_follow_pending(journal_dir, id);
    }
    std::fs::remove_file(kept).map_err(fail)
}

/// Puts `id`'s mark back as it was, reason and all, then drops the record.
fn wait_again(journal_dir: &Path, id: &str) -> Result<(), String> {
    let settled = file(journal_dir, id, "settled");
    let fail = |error: std::io::Error| format!("The warning could not be put back: {error}");
    let record: Settled = match std::fs::read(&settled) {
        Ok(text) => serde_json::from_slice(&text).map_err(|error| error.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(fail(error)),
    };
    // The mark first: cut short, the newer mark already counts as waiting.
    if record.mark.is_empty() {
        // There was none before the repair.
        match std::fs::remove_file(file(journal_dir, id, "pending")) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(fail(error)),
            _ => {}
        }
    } else {
        mark_follow_pending(journal_dir, id);
        std::fs::write(file(journal_dir, id, "pending"), record.mark).map_err(fail)?;
    }
    std::fs::remove_file(settled).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_puts_the_waiting_mark_back_with_its_reason() {
        let dir = tempfile::tempdir().unwrap();
        mark_follow_pending(dir.path(), "1-1");
        let record = Settled {
            mark: "the reason it waited".to_string(),
            ..Settled::default()
        };
        std::fs::write(
            file(dir.path(), "1-1", "settled"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        std::fs::remove_file(file(dir.path(), "1-1", "pending")).unwrap();
        wait_again(dir.path(), "1-1").unwrap();
        let mark = std::fs::read_to_string(file(dir.path(), "1-1", "pending")).unwrap();
        assert_eq!(mark, "the reason it waited");
        assert!(!file(dir.path(), "1-1", "settled").exists());
    }
}

#[cfg(test)]
mod leftover_tests {
    use super::*;

    #[test]
    fn a_repair_answers_for_what_the_follow_left_and_its_undo_says_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let event = PlaylistEvent {
            target: Target::RomMedia,
            kind: FollowKind::Follow,
            at_unix: 1,
            moves: vec![("/g/a.tap".into(), "/g/b.tap".into())],
            retroarch_running: false,
            items: 1,
            rewritten: vec![("/g/covers/a.png".into(), "/g/covers/b.png".into())],
            skipped: vec![("/g/manuals/a.pdf".into(), "shared".into())],
            planned: false,
            identities: vec![(1, 2, 3)],
            moved_entries: Vec::new(),
            romm: Vec::new(),
            tag_steps: Vec::new(),
        };
        append_event(&record_folder(&journal), "one", &event).unwrap();
        mark_follow_pending(&journal, "one");

        leftovers_repaired(&journal, "one", &RepairPlan::default()).unwrap();
        let latest = followed(&journal, "one").unwrap();
        assert!(latest.skipped.is_empty() && latest.rewritten.is_empty());
        assert_eq!(latest.moves, event.moves);
        // Again changes nothing: there is nothing left to answer for.
        let entries = events_of(&journal, "one").len();
        leftovers_repaired(&journal, "one", &RepairPlan::default()).unwrap();
        assert_eq!(events_of(&journal, "one").len(), entries);

        leftovers_wait_again(&journal, "one").unwrap();
        let latest = followed(&journal, "one").unwrap();
        assert_eq!(latest.skipped, event.skipped);
        assert!(latest.rewritten.is_empty(), "its moves are recorded once");
        assert!(file(&journal, "one", "pending").is_file());
        assert!(!file(&journal, "one", "repaired").exists());
    }
}
