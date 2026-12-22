//! The older RetroArch cheat routes (Cheats & Mods, and importing a local
//! cheat file) write a whole new `.cht` holding only the chosen cheats. This
//! guard stands in front of every such write and its Undo:
//!
//! * a file that may hold cheats EmuWiz did not write is never replaced. The
//!   backup alone is not enough: RetroArch rewrites the file when a game
//!   closes, and Undo then rightly refuses the changed file (measured
//!   2026-12-21);
//! * nothing is written or undone while RetroArch is running, because it
//!   writes its own list back when it closes.

use std::path::Path;

use super::shared_preview::{PreviewAdapter, PreviewProposedAction, SharedPreviewReport};
use super::shared_transaction::{
    SharedApplyOptions, SharedApplyOutcome, SharedApplyResult, SharedRollbackOptions,
    SharedRollbackPreview, SharedRollbackResult, SharedTransactionPath, SharedTransactionPlan,
    discover_shared_apply_history, execute_shared_apply, execute_shared_rollback, read_journal,
};
use crate::cheat_finder::native_export::{read_certain, read_cht, sha_hex};
use crate::cheat_finder::running_guard::retroarch_idle;

/// What the player is told when their file is left alone.
pub const OWN_CHEATS_KEPT: &str = "This game already has cheats of its own, or its cheat file has \
     changed since EmuWiz wrote it. EmuWiz won't replace them, so nothing was changed";

type Idle<'a> = &'a dyn Fn(&Path) -> Result<(), String>;

fn is_cht(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cht"))
}

/// `Ok` only when replacing `destination` loses no cheat of the player's: it
/// certainly holds none, or it is byte for byte what EmuWiz last wrote there.
pub fn retroarch_cheat_replaceable(destination: &Path, history_root: &Path) -> Result<(), String> {
    let bytes = read_cht(destination).map_err(|why| {
        format!("This game's cheat file could not be read ({why}), so nothing was changed")
    })?;
    if read_certain(&bytes).is_ok_and(|document| document.entries.is_empty())
        || written_by_emuwiz(destination, &sha_hex(&bytes), history_root)
    {
        Ok(())
    } else {
        Err(OWN_CHEATS_KEPT.into())
    }
}

fn written_by_emuwiz(destination: &Path, digest: &str, history_root: &Path) -> bool {
    let history = discover_shared_apply_history(history_root);
    history.journals.iter().any(|(_, journal)| {
        journal.context.adapter == PreviewAdapter::RetroArch
            && journal.entries.iter().any(|entry| {
                matches!(
                    entry.outcome,
                    SharedApplyOutcome::InstalledNew | SharedApplyOutcome::ReplacedExisting
                ) && entry.final_destination_digest.as_deref() == Some(digest)
                    && journal
                        .destination_root
                        .to_path_buf()
                        .ok()
                        .zip(
                            entry
                                .plan_entry
                                .destination_relative_path
                                .to_path_buf()
                                .ok(),
                        )
                        .is_some_and(|(root, below)| root.join(below) == destination)
            })
    })
}

/// Why a plain Play does not use the cheat file EmuWiz wrote for a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WrittenCht {
    /// EmuWiz's own record names this game, and the file is still exactly what
    /// EmuWiz last wrote there.
    Ours(std::path::PathBuf),
    /// EmuWiz wrote no cheat file for this game (nothing to say).
    None,
    /// EmuWiz did write one, but it cannot be used as it is: the words say why.
    Unusable {
        file: std::path::PathBuf,
        why: String,
    },
}

/// The RetroArch cheat file that Cheats & Mods wrote for exactly `game`, when
/// it is still byte for byte what EmuWiz last wrote there. The record names
/// the game file (path), not its checksum, so a game file changed after the
/// write (newer than the record) is refused: the cheats were chosen for what
/// the file was then.
#[must_use]
pub fn written_cht_for_game(game: &Path, history_root: &Path) -> WrittenCht {
    let history = discover_shared_apply_history(history_root);
    let mut newest: Option<(u64, std::path::PathBuf, Option<String>)> = None;
    for (_, journal) in &history.journals {
        if journal.context.adapter != PreviewAdapter::RetroArch
            || journal
                .context
                .selected_archive
                .to_path_buf()
                .ok()
                .as_deref()
                != Some(game)
        {
            continue;
        }
        let Ok(root) = journal.destination_root.to_path_buf() else {
            continue;
        };
        for entry in &journal.entries {
            if !matches!(
                entry.outcome,
                SharedApplyOutcome::InstalledNew | SharedApplyOutcome::ReplacedExisting
            ) {
                continue;
            }
            let Ok(below) = entry.plan_entry.destination_relative_path.to_path_buf() else {
                continue;
            };
            let file = root.join(below);
            if is_cht(&file)
                && newest
                    .as_ref()
                    .is_none_or(|n| journal.timestamp_unix_seconds >= n.0)
            {
                newest = Some((
                    journal.timestamp_unix_seconds,
                    file,
                    entry.final_destination_digest.clone(),
                ));
            }
        }
    }
    let Some((at, file, digest)) = newest else {
        return WrittenCht::None;
    };
    let Ok(bytes) = read_cht(&file) else {
        return WrittenCht::Unusable {
            file,
            why: "EmuWiz's cheat file for this game cannot be read now".into(),
        };
    };
    if digest.as_deref() != Some(sha_hex(&bytes).as_str()) {
        return WrittenCht::Unusable {
            file,
            why: "this game's cheat file has changed since EmuWiz wrote it, so EmuWiz will not decide for it"
                .into(),
        };
    }
    let newer = std::fs::metadata(game).and_then(|m| m.modified()).map(|m| {
        m.duration_since(std::time::UNIX_EPOCH)
            .is_ok_and(|d| d.as_secs() > at)
    });
    match newer {
        Ok(false) => WrittenCht::Ours(file),
        Ok(true) => WrittenCht::Unusable {
            file,
            why: "the game file changed after its cheats were chosen".into(),
        },
        Err(_) => WrittenCht::Unusable {
            file,
            why: "the game file cannot be checked".into(),
        },
    }
}

/// The same question for a preview, so that a replacement which would be
/// refused is never offered for approval.
pub fn retroarch_preview_replaceable(
    report: &SharedPreviewReport,
    history_root: &Path,
) -> Result<(), String> {
    for entry in &report.entries {
        if entry.adapter == PreviewAdapter::RetroArch
            && entry.proposed_action == PreviewProposedAction::Replace
            && let Some(destination) = entry.destination_path.as_deref().filter(|p| is_cht(p))
        {
            retroarch_cheat_replaceable(destination, history_root)?;
        }
    }
    Ok(())
}

/// [`execute_shared_apply`], with the guard above for RetroArch cheat files.
/// Every other plan goes straight through.
pub fn execute_guarded_cheat_apply(
    plan: &SharedTransactionPlan,
    options: &SharedApplyOptions,
) -> Result<SharedApplyResult, String> {
    apply_with(plan, options, &retroarch_idle)
}

fn apply_with(
    plan: &SharedTransactionPlan,
    options: &SharedApplyOptions,
    idle: Idle<'_>,
) -> Result<SharedApplyResult, String> {
    if plan.context.adapter == PreviewAdapter::RetroArch {
        let root = path(&plan.destination_root)?;
        let mut cheats = false;
        for entry in &plan.entries {
            let destination = root.join(path(&entry.destination_relative_path)?);
            if !is_cht(&destination) {
                continue;
            }
            if !cheats {
                idle(&root)?;
                cheats = true;
            }
            // The engine writes only while the file still has the bytes of
            // the preview, so what is judged here is what gets replaced.
            if entry.proposed_action == PreviewProposedAction::Replace {
                retroarch_cheat_replaceable(&destination, &options.history_root)?;
            }
        }
        if cheats {
            idle(&root)?;
        }
    }
    Ok(execute_shared_apply(plan, options))
}

/// [`execute_shared_rollback`], refused while RetroArch is running when it
/// would change a RetroArch cheat file.
pub fn execute_guarded_cheat_rollback(
    preview: &SharedRollbackPreview,
    options: &SharedRollbackOptions,
) -> Result<SharedRollbackResult, String> {
    rollback_with(preview, options, &retroarch_idle)
}

fn rollback_with(
    preview: &SharedRollbackPreview,
    options: &SharedRollbackOptions,
    idle: Idle<'_>,
) -> Result<SharedRollbackResult, String> {
    // A journal that cannot be read is refused by the rollback itself.
    if let Ok(journal) = read_journal(&path(&preview.journal_path)?)
        && journal.context.adapter == PreviewAdapter::RetroArch
        && journal.entries.iter().any(|entry| {
            path(&entry.plan_entry.destination_relative_path).is_ok_and(|below| is_cht(&below))
        })
    {
        idle(&path(&preview.destination_root)?)?;
    }
    Ok(execute_shared_rollback(preview, options))
}

fn path(value: &SharedTransactionPath) -> Result<std::path::PathBuf, String> {
    value
        .to_path_buf()
        .map_err(|_| "A path in this change could not be read, so nothing was changed".into())
}

#[cfg(test)]
mod tests;
