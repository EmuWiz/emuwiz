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

/// What a plain Play may do with the cheat file EmuWiz wrote for a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WrittenCht {
    /// EmuWiz's record ties this file to the exact contents of this game, and
    /// the file is still exactly what EmuWiz last wrote there.
    Ours(std::path::PathBuf),
    /// Written by a version that did not record the game's contents. The file
    /// is unchanged, but nothing proves which game it was chosen for: the
    /// player is asked once ([`tie_to_current_contents`]).
    Earlier(std::path::PathBuf),
    /// EmuWiz wrote no cheat file for this game (nothing to say).
    None,
    /// EmuWiz did write one, but it cannot be used as it is: the words say why.
    Unusable {
        file: std::path::PathBuf,
        why: String,
    },
}

/// The largest game file whose contents are fingerprinted (the cartridge
/// machines with cheat rules are all far smaller).
const MAX_GAME_BYTES: u64 = 8 * 1024 * 1024;

/// SHA-256 of a plain game file's contents. Reads the file: never call it on
/// the window's thread.
#[must_use]
pub fn game_fingerprint(game: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(game).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_GAME_BYTES {
        return None;
    }
    std::fs::read(game).ok().map(|bytes| sha_hex(&bytes))
}

/// Where the records that tie a written cheat file to a game's contents are
/// kept: beside the history, never inside it, so every version reads the
/// history as before.
fn bindings_dir(history_root: &Path) -> Option<std::path::PathBuf> {
    Some(history_root.parent()?.join("retroarch-cheat-bindings"))
}

fn binding_path(history_root: &Path, operation_id: &str) -> Option<std::path::PathBuf> {
    let safe = operation_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !operation_id.is_empty();
    safe.then(|| bindings_dir(history_root).map(|d| d.join(format!("{operation_id}.json"))))
        .flatten()
}

fn write_binding(
    history_root: &Path,
    operation_id: &str,
    game_sha256: &str,
    cht_sha256: &str,
) -> Result<(), String> {
    use std::io::Write as _;
    let path = binding_path(history_root, operation_id).ok_or("no place for the record")?;
    let dir = path.parent().ok_or("no place for the record")?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let text = serde_json::json!({
        "operation_id": operation_id,
        "game_sha256": game_sha256,
        "cht_sha256": cht_sha256,
    })
    .to_string();
    let temporary = dir.join(format!(".{operation_id}.tmp"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| e.to_string())?;
    file.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    std::fs::rename(&temporary, &path).map_err(|e| e.to_string())
}

fn read_binding(history_root: &Path, operation_id: &str) -> Option<(String, String)> {
    let text = std::fs::read_to_string(binding_path(history_root, operation_id)?).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some((
        value.get("game_sha256")?.as_str()?.to_string(),
        value.get("cht_sha256")?.as_str()?.to_string(),
    ))
}

/// The newest RetroArch `.cht` written for exactly this game file, from the
/// history: (journal id, file, digest EmuWiz recorded).
fn newest_written(
    game: &Path,
    history_root: &Path,
) -> Option<(String, std::path::PathBuf, Option<String>)> {
    let history = discover_shared_apply_history(history_root);
    let mut newest: Option<(u64, String, std::path::PathBuf, Option<String>)> = None;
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
                    journal.operation_id.clone(),
                    file,
                    entry.final_destination_digest.clone(),
                ));
            }
        }
    }
    newest.map(|(_, id, file, digest)| (id, file, digest))
}

/// The RetroArch cheat file that Cheats & Mods wrote for exactly `game`. Reads
/// the game file (to fingerprint it): never on the window's thread.
#[must_use]
pub fn written_cht_for_game(game: &Path, history_root: &Path) -> WrittenCht {
    let Some((id, file, digest)) = newest_written(game, history_root) else {
        return WrittenCht::None;
    };
    let unusable = |why: &str| WrittenCht::Unusable {
        file: file.clone(),
        why: why.into(),
    };
    let Ok(bytes) = read_cht(&file) else {
        return unusable("EmuWiz's cheat file for this game cannot be read now");
    };
    let now = sha_hex(&bytes);
    if digest.as_deref() != Some(now.as_str()) {
        return unusable(
            "this game's cheat file has changed since EmuWiz wrote it, so EmuWiz will not decide for it",
        );
    }
    let Some((game_sha, cht_sha)) = read_binding(history_root, &id) else {
        return WrittenCht::Earlier(file);
    };
    if cht_sha != now {
        return unusable("the record of this game's cheat file does not match the file");
    }
    match game_fingerprint(game) {
        Some(sha) if sha == game_sha => WrittenCht::Ours(file),
        Some(_) => unusable("this is not the game file the cheats were chosen for"),
        None => unusable("the game file cannot be checked"),
    }
}

/// After the player agreed: ties the unchanged cheat file of an earlier version
/// to the game's contents as they are now. Refused when the file changed.
pub fn tie_to_current_contents(game: &Path, history_root: &Path) -> Result<(), String> {
    let (id, file, digest) =
        newest_written(game, history_root).ok_or("EmuWiz wrote no cheat file for this game")?;
    let bytes = read_cht(&file).map_err(|e| format!("the cheat file cannot be read: {e}"))?;
    let now = sha_hex(&bytes);
    if digest.as_deref() != Some(now.as_str()) {
        return Err("the cheat file has changed since EmuWiz wrote it".into());
    }
    let sha = game_fingerprint(game).ok_or("the game file cannot be checked")?;
    write_binding(history_root, &id, &sha, &now)
}

/// Records, for a finished Cheats & Mods write, which game's contents the file
/// was written for. A failure to record leaves the file an "earlier version"
/// one (the player is asked once); it never fails the write.
fn record_bindings(
    plan: &SharedTransactionPlan,
    options: &SharedApplyOptions,
    result: &SharedApplyResult,
) {
    if plan.context.adapter != PreviewAdapter::RetroArch {
        return;
    }
    let Ok(game) = plan.context.selected_archive.to_path_buf() else {
        return;
    };
    let Some(game_sha) = game_fingerprint(&game) else {
        return;
    };
    for entry in &result.journal.entries {
        let wrote = matches!(
            entry.outcome,
            SharedApplyOutcome::InstalledNew | SharedApplyOutcome::ReplacedExisting
        );
        if let (true, Some(digest), Ok(below)) = (
            wrote && entry.verification_succeeded,
            entry.final_destination_digest.as_deref(),
            entry.plan_entry.destination_relative_path.to_path_buf(),
        ) && is_cht(&below)
        {
            let _ = write_binding(
                &options.history_root,
                &result.journal.operation_id,
                &game_sha,
                digest,
            );
        }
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
    let result = execute_shared_apply(plan, options);
    if !options.dry_run {
        record_bindings(plan, options, &result);
    }
    Ok(result)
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
