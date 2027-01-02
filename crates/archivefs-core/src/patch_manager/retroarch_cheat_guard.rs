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
    /// the file is exactly what EmuWiz last wrote there (every cheat in it, on
    /// or off, including the player's own, is as EmuWiz left it).
    Ours(std::path::PathBuf),
    /// A cheat file exists for this game, but nothing proves it is as EmuWiz
    /// left it for these contents: it was written by an earlier version, or
    /// changed afterwards outside EmuWiz. The player is asked once
    /// ([`tie_to_current_contents`]).
    Ask(std::path::PathBuf),
    /// EmuWiz wrote no cheat file for this game (nothing to say).
    None,
    /// EmuWiz did write one, but it cannot be used as it is: the words say why.
    Unusable {
        file: std::path::PathBuf,
        why: String,
    },
}

/// The largest game file whose contents are fingerprinted. Reading is done on a
/// worker, in a stream; a larger file says so instead of asking forever.
pub const MAX_FINGERPRINT_BYTES: u64 = 1024 * 1024 * 1024;

/// Disc sheets name tracks the sheet does not contain: hashing the sheet alone
/// would tie the cheats to a text file, so they are refused with a reason.
const SHEET_EXTENSIONS: [&str; 6] = ["cue", "gdi", "m3u", "ccd", "toc", "mds"];

/// SHA-256 of a game file's contents, streamed from the opened handle (a link
/// to a regular file is followed; anything else is refused with the reason).
/// Reads the file: never call it on the window's thread.
pub fn game_fingerprint(game: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read as _;
    if game.extension().is_some_and(|e| {
        SHEET_EXTENSIONS
            .iter()
            .any(|sheet| e.eq_ignore_ascii_case(sheet))
    }) {
        return Err("this game is a disc sheet, and its tracks are not checked yet".into());
    }
    let file =
        std::fs::File::open(game).map_err(|e| format!("the game file cannot be read ({e})"))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("the game file cannot be read ({e})"))?;
    if !meta.is_file() {
        return Err("the game is not a single file".into());
    }
    if meta.len() > MAX_FINGERPRINT_BYTES {
        return Err("the game file is too large to check".into());
    }
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 20];
    let mut reader = file.take(MAX_FINGERPRINT_BYTES + 1);
    loop {
        let n = reader
            .read(&mut buffer)
            .map_err(|e| format!("the game file cannot be read ({e})"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect())
}

/// [`game_fingerprint`], not read again while the file is provably the same:
/// a game's page asks every few seconds, and a game can be a gigabyte. Only
/// where storage shows every change, and never for a file changed a moment
/// ago, when a second change could still carry the same times.
fn remembered_fingerprint(game: &Path) -> Result<String, String> {
    use crate::database::{FileStamp, file_stamp};
    type Kept = Option<(std::path::PathBuf, FileStamp, String)>;
    static KEPT: std::sync::Mutex<Kept> = std::sync::Mutex::new(None);
    const SETTLED_SECONDS: i64 = 5;
    let kept = || KEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    // The file behind a link, which is what is read.
    let real =
        std::fs::canonicalize(game).map_err(|e| format!("the game file cannot be read ({e})"))?;
    let before = file_stamp(&real);
    if let (Some(now), Some((path, stamp, sha))) = (before, &*kept())
        && *path == real
        && *stamp == now
    {
        return Ok(sha.clone());
    }
    let sha = game_fingerprint(game)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    if let Some(stamp) = before
        && file_stamp(&real) == before
        && now - stamp.3.0.max(stamp.4.0) > SETTLED_SECONDS
    {
        *kept() = Some((real, stamp, sha.clone()));
    }
    Ok(sha)
}

/// Counts every write EmuWiz makes to a RetroArch cheat file, by either route,
/// so that a page showing what is on can tell its answer is out of date the
/// moment one happens.
pub static CHEAT_FILE_WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn bindings_dir(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("retroarch-cheat-bindings")
}

fn binding_name(game: &Path, cht: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut key = game.as_os_str().as_bytes().to_vec();
    key.push(0);
    key.extend_from_slice(cht.as_os_str().as_bytes());
    format!("{}.json", sha_hex(&key))
}

/// Records, after an EmuWiz write of `cht` (add, switch, bring back, Undo), the
/// game's contents and the file as it is now. Kept beside the history, never
/// inside it, so every version reads the history as before. Reads the game
/// file: call it on the worker that wrote.
pub fn record_tie(data_dir: &Path, game: &Path, cht: &Path) -> Result<(), String> {
    use std::io::Write as _;
    let game_sha = game_fingerprint(game)?;
    let bytes = read_cht(cht).map_err(|e| format!("the cheat file cannot be read: {e}"))?;
    let dir = bindings_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let name = binding_name(game, cht);
    let text = serde_json::json!({
        "game_path": game.to_string_lossy(),
        "cht_path": cht.to_string_lossy(),
        "game_sha256": game_sha,
        "cht_sha256": sha_hex(&bytes),
        "at": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    })
    .to_string();
    let temporary = dir.join(format!(".{name}.tmp"));
    let _ = std::fs::remove_file(&temporary);
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| e.to_string())?;
    out.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    out.sync_all().map_err(|e| e.to_string())?;
    std::fs::rename(&temporary, dir.join(name)).map_err(|e| e.to_string())
}

/// The record of this very game under an earlier name or place: a rename
/// takes the cheat file along, and the record names both by path. Only when
/// the contents it holds are this game's; the newest of several. Found again
/// each time, so an Undo of the rename needs nothing put back here.
fn tie_of_earlier_name(game: &Path, data_dir: &Path) -> Option<WrittenCht> {
    let mut name = game.file_stem()?.to_os_string();
    name.push(".cht");
    let beside: Vec<(Tie, std::path::PathBuf)> = all_ties(data_dir)
        .into_iter()
        .filter(|(of, _)| of != game)
        .filter_map(|(_, tie)| {
            let file = tie.cht.with_file_name(&name);
            file.is_file().then_some((tie, file))
        })
        .collect();
    if beside.is_empty() {
        return None;
    }
    let sha = remembered_fingerprint(game).ok()?;
    let (tie, file) = beside
        .into_iter()
        .filter(|(tie, _)| tie.game_sha == sha)
        .max_by_key(|(tie, _)| tie.at)?;
    let bytes = read_cht(&file).ok()?;
    Some(if sha_hex(&bytes) == tie.cht_sha {
        WrittenCht::Ours(file)
    } else {
        WrittenCht::Ask(file)
    })
}

struct Tie {
    cht: std::path::PathBuf,
    game_sha: String,
    cht_sha: String,
    at: u64,
}

/// The records for exactly this game path, newest first.
fn ties_for(game: &Path, data_dir: &Path) -> Vec<Tie> {
    let mut out: Vec<Tie> = all_ties(data_dir)
        .into_iter()
        .filter_map(|(of, tie)| (of == game).then_some(tie))
        .collect();
    out.sort_by_key(|t| std::cmp::Reverse(t.at));
    out
}

/// Every record, with the game path it was made for.
fn all_ties(data_dir: &Path) -> Vec<(std::path::PathBuf, Tie)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(bindings_dir(data_dir)) else {
        return out;
    };
    for entry in entries.flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let get = |k: &str| value.get(k).and_then(|v| v.as_str());
        if let (Some(of), Some(cht), Some(game_sha), Some(cht_sha)) = (
            get("game_path"),
            get("cht_path"),
            get("game_sha256"),
            get("cht_sha256"),
        ) {
            out.push((
                of.into(),
                Tie {
                    cht: cht.into(),
                    game_sha: game_sha.into(),
                    cht_sha: cht_sha.into(),
                    at: value.get("at").and_then(|v| v.as_u64()).unwrap_or(0),
                },
            ));
        }
    }
    out
}

/// The newest RetroArch `.cht` the older Cheats & Mods route wrote for exactly
/// this game file, from the history (no record of the game's contents).
fn legacy_written(game: &Path, data_dir: &Path) -> Option<std::path::PathBuf> {
    let history = discover_shared_apply_history(&data_dir.join("shared-cheat-history"));
    let mut newest: Option<(u64, std::path::PathBuf)> = None;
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
                newest = Some((journal.timestamp_unix_seconds, file));
            }
        }
    }
    newest.map(|(_, file)| file)
}

/// The cheat file of this game's name that an earlier version switched or
/// added cheats in: its record names the file, not the game, so the player is
/// asked. Files of that name in more than one core's folder say nothing.
fn legacy_switched(game: &Path, data_dir: &Path) -> Option<std::path::PathBuf> {
    use crate::cheat_finder::{native_export::CATALOGUE_SOURCE, native_undo::history_options};
    let name = game.file_stem()?;
    let mut files = std::collections::BTreeSet::new();
    for run in &super::discover_cheat_history(&history_options(data_dir)).entries {
        if run.catalogue_source != CATALOGUE_SOURCE || run.dry_run {
            continue;
        }
        for entry in run.entries.iter().filter(|entry| entry.applied) {
            let Some(to) = entry.destination_path.as_ref().filter(|to| !to.lossy) else {
                continue;
            };
            let file = std::path::PathBuf::from(&to.display);
            if is_cht(&file) && file.file_stem() == Some(name) && file.is_file() {
                files.insert(file);
            }
        }
    }
    let only = files.pop_first()?;
    files.is_empty().then_some(only)
}

/// The RetroArch cheat file EmuWiz keeps for exactly `game`. Reads the game
/// file (to fingerprint it): never on the window's thread.
#[must_use]
pub fn written_cht_for_game(game: &Path, data_dir: &Path) -> WrittenCht {
    let here = written_under_this_name(game, data_dir);
    if matches!(here, Some(WrittenCht::Ours(_))) {
        return here.unwrap_or(WrittenCht::None);
    }
    // Renamed since, or renamed back after a change under the other name.
    match tie_of_earlier_name(game, data_dir) {
        Some(earlier @ WrittenCht::Ours(_)) => earlier,
        Some(earlier) => here.unwrap_or(earlier),
        None => here.unwrap_or_else(|| {
            legacy_written(game, data_dir)
                .filter(|file| file.is_file())
                .or_else(|| legacy_switched(game, data_dir))
                .map_or(WrittenCht::None, WrittenCht::Ask)
        }),
    }
}

/// What the newest record made for exactly this path says.
fn written_under_this_name(game: &Path, data_dir: &Path) -> Option<WrittenCht> {
    let ties = ties_for(game, data_dir);
    let tie = ties.first()?;
    Some(written_by(tie, game))
}

fn written_by(tie: &Tie, game: &Path) -> WrittenCht {
    let file = tie.cht.clone();
    let Ok(bytes) = read_cht(&file) else {
        return WrittenCht::Unusable {
            file,
            why: "the cheat file EmuWiz wrote for this game cannot be read now".into(),
        };
    };
    if sha_hex(&bytes) != tie.cht_sha {
        // Changed outside EmuWiz (RetroArch rewrites a file when a game
        // closes): the player says whether these are still this game's.
        return WrittenCht::Ask(file);
    }
    match remembered_fingerprint(game) {
        Ok(sha) if sha == tie.game_sha => WrittenCht::Ours(file),
        Ok(_) => WrittenCht::Unusable {
            file,
            why: "this is not the game file the cheats were chosen for".into(),
        },
        Err(why) => WrittenCht::Unusable { file, why },
    }
}

/// After the player agreed: ties the cheat file to the game's contents as they
/// are now (names of every cheat that is on were shown first).
pub fn tie_to_current_contents(game: &Path, data_dir: &Path) -> Result<(), String> {
    let file = match written_cht_for_game(game, data_dir) {
        WrittenCht::Ask(file) => file,
        WrittenCht::Ours(file) => file,
        _ => return Err("there is no cheat file to use for this game".into()),
    };
    record_tie(data_dir, game, &file)
}

/// Records a finished Cheats & Mods write made through the guarded route. A
/// failure to record leaves the file one the player is asked about once.
fn record_bindings(
    plan: &SharedTransactionPlan,
    options: &SharedApplyOptions,
    result: &SharedApplyResult,
) {
    if plan.context.adapter != PreviewAdapter::RetroArch {
        return;
    }
    let (Ok(game), Some(data_dir), Ok(root)) = (
        plan.context.selected_archive.to_path_buf(),
        options.history_root.parent(),
        result.journal.destination_root.to_path_buf(),
    ) else {
        return;
    };
    for entry in &result.journal.entries {
        let wrote = matches!(
            entry.outcome,
            SharedApplyOutcome::InstalledNew | SharedApplyOutcome::ReplacedExisting
        );
        if let (true, Ok(below)) = (
            wrote && entry.verification_succeeded,
            entry.plan_entry.destination_relative_path.to_path_buf(),
        ) && is_cht(&below)
        {
            let _ = record_tie(data_dir, &game, &root.join(below));
            CHEAT_FILE_WRITES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
