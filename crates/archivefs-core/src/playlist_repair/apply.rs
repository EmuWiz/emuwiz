//! Writing what a playlist-repair preview showed, and taking it back.
//!
//! Only the ticked moves of each list are written, by the same function that
//! follows a rename ([`crate::retroarch_playlist_relink::relink_text`]): only
//! the game path of a matched entry changes, every other byte of the list
//! (order, labels, core, checksum, unknown fields) stays as RetroArch wrote it.
//!
//! Before a list is touched, what is about to happen is written to a record
//! of its own (with the fingerprint of the bytes it will have), and a backup
//! of the list is made beside it, never over anything. A list that is not
//! exactly what the preview read is left alone. Nothing is written while the
//! front end runs, because it rewrites its lists when it closes. Undo puts the
//! backup back byte for byte while the list is still as the repair left it.

use super::logs::{self, LogMove};
use super::{Preview, Proof, sha256_hex};
use crate::retroarch_playlist_relink::relink_paths_only;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const RECORD_EXTENSION: &str = "playlist-repair";

/// One list's share of a repair: what to write into it if it is still what
/// the preview read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPlan {
    pub playlist: PathBuf,
    /// SHA-256 of the list as the preview read it.
    pub before_sha256: String,
    pub moves: BTreeMap<PathBuf, PathBuf>,
}

/// The plans for every list with something ticked, with `unticked` tiers of
/// proof left out.
#[must_use]
pub fn plans(
    preview: &Preview,
    lists: &[super::PlaylistRead],
    unticked: &BTreeSet<Proof>,
) -> Vec<ListPlan> {
    let mut out: Vec<ListPlan> = lists
        .iter()
        .filter_map(|list| {
            let moves = preview.chosen_moves_for(&list.path, unticked);
            (!moves.is_empty()).then(|| ListPlan {
                playlist: list.path.clone(),
                before_sha256: list.sha256.clone(),
                moves,
            })
        })
        .collect();
    out.sort_by(|a, b| a.playlist.cmp(&b.playlist));
    out
}

/// What an apply will do, as one checksum: the lists (by the bytes they have)
/// and every move. An apply given a different fingerprint than the preview
/// printed is refused, so it writes exactly what was shown.
#[must_use]
pub fn fingerprint(plans: &[ListPlan]) -> String {
    let mut text = String::new();
    for plan in plans {
        text.push_str(&format!(
            "{}\t{}\n",
            plan.playlist.display(),
            plan.before_sha256
        ));
        for (old, new) in &plan.moves {
            text.push_str(&format!("{}\t{}\n", old.display(), new.display()));
        }
    }
    sha256_hex(text.as_bytes())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    /// Planned and recorded; the list may or may not have been replaced.
    Started,
    /// The list was replaced; the backup is there.
    Written,
    /// Put back.
    Undone,
    /// Not written, and why is in the report.
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListRecord {
    pub playlist: PathBuf,
    pub before_sha256: String,
    /// What the list's bytes are once written.
    pub after_sha256: String,
    /// The copy beside the list, as it was before.
    pub backup: PathBuf,
    pub moves: BTreeMap<PathBuf, PathBuf>,
    pub entries: usize,
    pub state: State,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub version: u32,
    pub operation: String,
    pub at_unix: u64,
    pub lists: Vec<ListRecord>,
    /// Play-time logs renamed with the games; put back by Undo.
    #[serde(default)]
    pub logs: Vec<LogMove>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub operation: String,
    pub written: Vec<PathBuf>,
    pub entries: usize,
    /// (list, why) of the lists left exactly as they are.
    pub skipped: Vec<(PathBuf, String)>,
    pub logs_moved: usize,
    /// (log, why) of the play-time logs left where they are.
    pub logs_left: Vec<(PathBuf, String)>,
    /// Why the repair ended before it was done. What it had changed by then
    /// is in its record, for Undo.
    pub stopped: Option<String>,
}

pub const RUNNING: &str = "RetroArch is running and rewrites its playlists when it closes: close it and try again. Nothing was changed.";

/// Whether `after` is `before` with only `"path"` lines changed (same number
/// of lines, every other line, labels included, byte for byte the same).
pub(crate) fn only_paths_and_labels_differ(before: &str, after: &str) -> bool {
    let (mut old, mut new) = (before.split('\n'), after.split('\n'));
    loop {
        match (old.next(), new.next()) {
            (None, None) => return true,
            (Some(a), Some(b)) => {
                if a != b {
                    let key = |line: &str| {
                        let line = line.trim_start();
                        line.starts_with("\"path\":")
                    };
                    if !(key(a) && key(b)) {
                        return false;
                    }
                }
            }
            _ => return false,
        }
    }
}

fn valid_operation(operation: &str) -> bool {
    !operation.is_empty()
        && operation
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn record_path(folder: &Path, operation: &str) -> Result<PathBuf, String> {
    if !valid_operation(operation) {
        return Err("that is not the name of a playlist repair".into());
    }
    Ok(folder.join(format!("{operation}.{RECORD_EXTENSION}")))
}

/// Writes the record in one piece (temporary name, then rename).
fn save(folder: &Path, record: &Record) -> Result<(), String> {
    let path = record_path(folder, &record.operation)?;
    let text = serde_json::to_string_pretty(record).map_err(|error| error.to_string())?;
    crate::atomic_write_text(&path, &text)
        .map_err(|error| format!("The repair could not be recorded: {error}"))
}

/// The record of `operation`, when there is one.
pub fn load(folder: &Path, operation: &str) -> Result<Record, String> {
    let path = record_path(folder, operation)?;
    let bytes = std::fs::read(&path).map_err(|error| format!("The repair's record: {error}"))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("The repair's record: {error}"))
}

/// Every playlist repair recorded in `folder`, newest first.
#[must_use]
pub fn records(folder: &Path) -> Vec<Record> {
    let mut found: Vec<Record> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|ext| ext == RECORD_EXTENSION)
        })
        .filter_map(|entry| serde_json::from_slice(&std::fs::read(entry.path()).ok()?).ok())
        .collect();
    found.sort_by(|a: &Record, b: &Record| {
        (b.at_unix, &b.operation).cmp(&(a.at_unix, &a.operation))
    });
    found
}

/// A copy of `bytes` beside `list`, created exclusively and never over
/// anything.
fn keep_backup(list: &Path, stamp: u64, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write;
    let name = list
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    for attempt in 0..100 {
        let backup = if attempt == 0 {
            list.with_file_name(format!("{name}.emuwiz-before-{stamp}"))
        } else {
            list.with_file_name(format!("{name}.emuwiz-before-{stamp}-{attempt}"))
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
            .and_then(|mut out| {
                out.write_all(bytes)?;
                out.sync_all()
            }) {
            Ok(()) => return Ok(backup),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("could not keep a backup: {error}")),
        }
    }
    Err("could not keep a backup: no free backup name".into())
}

/// A written list with its old-to-new game paths.
type ListMoves<'a> = (&'a Path, &'a BTreeMap<PathBuf, PathBuf>);

/// One list to write: its text now and as it will be.
struct Work {
    plan: usize,
    before: String,
    after: String,
    after_sha256: String,
    entries: usize,
}

/// Writes what the plans say into their lists. `running` is whether the front
/// end runs now (passed in so tests need no process); `logs_of` names the
/// play-time logs folder a list belongs to.
pub fn apply(
    folder: &Path,
    operation: &str,
    plans: &[ListPlan],
    running: bool,
    now: u64,
    logs_of: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Result<Applied, String> {
    apply_watching(folder, operation, plans, running, &|| false, now, logs_of)
}

/// [`apply`] that asks `opened_since` before each list is written, so a front
/// end started after the repair began is not written under: that list and
/// every later one stay exactly as they are, and what was written stays
/// recorded for Undo. An `Err` means that nothing was changed.
pub fn apply_watching(
    folder: &Path,
    operation: &str,
    plans: &[ListPlan],
    running: bool,
    opened_since: &dyn Fn() -> bool,
    now: u64,
    logs_of: &dyn Fn(&Path) -> Option<PathBuf>,
) -> Result<Applied, String> {
    if running {
        return Err(RUNNING.into());
    }
    // A repair's record is never replaced: two repairs with one name would
    // leave the first without its Undo.
    if record_path(folder, operation)?.exists() {
        return Err(
            "a repair with this name is already recorded: nothing was changed, try again".into(),
        );
    }
    let mut applied = Applied {
        operation: operation.to_string(),
        ..Applied::default()
    };
    // Look at every list first; only lists that are exactly what the preview
    // read and that really change are written.
    let mut work: Vec<Work> = Vec::new();
    for (number, plan) in plans.iter().enumerate() {
        let skip = |applied: &mut Applied, why: String| {
            applied.skipped.push((plan.playlist.clone(), why));
        };
        let regular =
            std::fs::symlink_metadata(&plan.playlist).is_ok_and(|meta| meta.file_type().is_file());
        if !regular {
            skip(&mut applied, "it is not a playlist file".into());
            continue;
        }
        let Ok(bytes) = std::fs::read(&plan.playlist) else {
            skip(&mut applied, "it could not be read".into());
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            skip(
                &mut applied,
                crate::retroarch_playlist_relink::NOT_UTF8_REASON.into(),
            );
            continue;
        };
        if sha256_hex(text.as_bytes()) != plan.before_sha256 {
            skip(
                &mut applied,
                "it changed since the preview was made (RetroArch or you wrote to it); preview again".into(),
            );
            continue;
        }
        match relink_paths_only(&text, &plan.moves) {
            Ok(Some((after, _))) if !only_paths_and_labels_differ(&text, &after) => skip(
                &mut applied,
                "writing it would have re-ordered or re-formatted the list, so it was left exactly as it is".into(),
            ),
            Ok(Some((after, entries))) => work.push(Work {
                plan: number,
                after_sha256: sha256_hex(after.as_bytes()),
                before: text,
                after,
                entries,
            }),
            Ok(None) => skip(&mut applied, "none of its entries is in it any more".into()),
            Err(why) => skip(&mut applied, why),
        }
    }
    if work.is_empty() {
        return Ok(applied);
    }
    // What is about to happen is on disk before anything else is.
    let mut record = Record {
        version: 1,
        operation: operation.to_string(),
        at_unix: now,
        lists: work
            .iter()
            .map(|item| ListRecord {
                playlist: plans[item.plan].playlist.clone(),
                before_sha256: plans[item.plan].before_sha256.clone(),
                after_sha256: item.after_sha256.clone(),
                backup: PathBuf::new(),
                moves: plans[item.plan].moves.clone(),
                entries: item.entries,
                state: State::Started,
            })
            .collect(),
        logs: Vec::new(),
    };
    save(folder, &record)?;
    if let Err(why) = write(
        folder,
        &mut record,
        &work,
        opened_since,
        now,
        logs_of,
        &mut applied,
    ) {
        applied.stopped = Some(why);
    }
    Ok(applied)
}

/// Replaces the lists of `record` one by one, then lets the play-time logs
/// follow. Ends at the first step that cannot be recorded.
fn write(
    folder: &Path,
    record: &mut Record,
    work: &[Work],
    opened_since: &dyn Fn() -> bool,
    now: u64,
    logs_of: &dyn Fn(&Path) -> Option<PathBuf>,
    applied: &mut Applied,
) -> Result<(), String> {
    for (number, item) in work.iter().enumerate() {
        let list = record.lists[number].playlist.clone();
        if opened_since() {
            record.lists[number].state = State::Skipped;
            applied.skipped.push((
                list,
                "RetroArch was opened while the repair ran; left exactly as it is".into(),
            ));
            save(folder, record)?;
            continue;
        }
        let step = keep_backup(&list, now, item.before.as_bytes()).and_then(|backup| {
            record.lists[number].backup = backup;
            // The backup's name is on disk before the list is replaced.
            save(folder, record)?;
            crate::atomic_write_text(&list, &item.after)
                .map_err(|error| format!("not rewritten: {error}"))
        });
        match step {
            Ok(()) => {
                record.lists[number].state = State::Written;
                applied.written.push(list);
                applied.entries += item.entries;
            }
            Err(why) => {
                record.lists[number].state = State::Skipped;
                applied.skipped.push((list, why));
            }
        }
        save(folder, record)?;
    }
    // Each list with the logs of the RetroArch it belongs to.
    let mut by_logs: BTreeMap<PathBuf, Vec<ListMoves<'_>>> = BTreeMap::new();
    for item in &record.lists {
        if item.state == State::Written
            && let Some(logs) = logs_of(&item.playlist)
        {
            by_logs
                .entry(logs)
                .or_default()
                .push((&item.playlist, &item.moves));
        }
    }
    let plans: Vec<logs::LogPlan> = by_logs
        .iter()
        .map(|(logs, lists)| logs::plan(logs, lists))
        .collect();
    for plan in plans {
        applied.logs_left.extend(plan.left);
        for step in plan.moves {
            // The intention is on disk before the log is renamed.
            record.logs.push(step.clone());
            save(folder, record)?;
            match logs::rename_no_replace(&step.from, &step.to) {
                Ok(()) => applied.logs_moved += 1,
                Err(why) => {
                    record.logs.pop();
                    applied.logs_left.push((step.from, why));
                    save(folder, record)?;
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Undone {
    /// Lists put back byte for byte from their backup.
    pub restored: Vec<PathBuf>,
    /// Lists that were written to since: only this repair's paths were put
    /// back in them.
    pub by_path: Vec<PathBuf>,
    /// (list, why) of those left as they are.
    pub left: Vec<(PathBuf, String)>,
    pub logs_back: usize,
}

/// Takes the repair back.
pub fn undo(folder: &Path, operation: &str, running: bool, now: u64) -> Result<Undone, String> {
    if running {
        return Err(RUNNING.into());
    }
    let mut record = load(folder, operation)?;
    let mut done = Undone::default();
    for number in (0..record.lists.len()).rev() {
        let item = record.lists[number].clone();
        if matches!(item.state, State::Undone | State::Skipped) {
            continue;
        }
        let list = &item.playlist;
        if item.state == State::Started && item.backup.as_os_str().is_empty() {
            // Its copy is recorded before it is replaced: it never was.
            record.lists[number].state = State::Skipped;
            continue;
        }
        if !std::fs::symlink_metadata(list).is_ok_and(|meta| meta.file_type().is_file()) {
            done.left
                .push((list.clone(), "it is not a playlist file now".into()));
            continue;
        }
        let Ok(bytes) = std::fs::read(list) else {
            done.left
                .push((list.clone(), "it could not be read".into()));
            continue;
        };
        let now_sha = sha256_hex(&bytes);
        if now_sha == item.before_sha256 {
            // The replacement never happened, or it is already back.
            record.lists[number].state = if item.state == State::Started {
                State::Skipped
            } else {
                State::Undone
            };
            continue;
        }
        if now_sha == item.after_sha256 {
            let backup = std::fs::read(&item.backup)
                .ok()
                .filter(|kept| sha256_hex(kept) == item.before_sha256)
                .and_then(|kept| String::from_utf8(kept).ok());
            let Some(text) = backup else {
                done.left.push((
                    list.clone(),
                    "its backup is gone or not what it was; nothing was changed".into(),
                ));
                continue;
            };
            match crate::atomic_write_text(list, &text) {
                Ok(()) => {
                    record.lists[number].state = State::Undone;
                    done.restored.push(list.clone());
                }
                Err(error) => done
                    .left
                    .push((list.clone(), format!("not put back: {error}"))),
            }
            continue;
        }
        // The list was written to since: only this repair's paths go back.
        let Ok(text) = String::from_utf8(bytes) else {
            done.left
                .push((list.clone(), "it is not readable text now".into()));
            continue;
        };
        if item.moves.iter().any(|(old, new)| {
            crate::retroarch_playlist_relink::is_archive_name(&old.to_string_lossy())
                && !crate::retroarch_playlist_relink::is_archive_name(&new.to_string_lossy())
        }) {
            done.left.push((
                list.clone(),
                "it was written to since and this repair turned archive entries into plain files, so the entries cannot be put back by path; its copy is beside it".into(),
            ));
            continue;
        }
        let back: BTreeMap<PathBuf, PathBuf> = item
            .moves
            .iter()
            .map(|(old, new)| (new.clone(), old.clone()))
            .collect();
        match relink_paths_only(&text, &back) {
            Ok(Some((before, _))) => {
                let result = keep_backup(list, now, text.as_bytes()).and_then(|_| {
                    crate::atomic_write_text(list, &before).map_err(|error| error.to_string())
                });
                match result {
                    Ok(()) => {
                        record.lists[number].state = State::Undone;
                        done.by_path.push(list.clone());
                    }
                    Err(why) => done.left.push((list.clone(), why)),
                }
            }
            Ok(None) => {
                record.lists[number].state = State::Undone;
                done.left.push((
                    list.clone(),
                    "none of this repair's entries is in it any more".into(),
                ));
            }
            Err(why) => done.left.push((list.clone(), why)),
        }
    }
    // The play-time logs go back to the names they had, never over anything,
    // and only with their list: one that keeps the new paths needs them as
    // they are. Those stay in the record for a later Undo.
    let back = |list: &ListRecord| matches!(list.state, State::Undone | State::Skipped);
    let mut still_to_put_back = Vec::new();
    for step in record.logs.clone() {
        let list_is_back = match &step.list {
            Some(list) => record
                .lists
                .iter()
                .all(|item| item.playlist != *list || back(item)),
            None => record.lists.iter().all(back),
        };
        if !list_is_back {
            still_to_put_back.push(step);
            continue;
        }
        if std::fs::symlink_metadata(&step.to).is_ok() {
            match logs::rename_no_replace(&step.to, &step.from) {
                Ok(()) => done.logs_back += 1,
                Err(why) => {
                    done.left.push((step.to.clone(), why));
                    // Kept in the record, so a later Undo can try it again.
                    still_to_put_back.push(step);
                }
            }
        }
    }
    record.logs = still_to_put_back;
    if let Err(why) = save(folder, &record) {
        // The lists are back all the same; Undo can be pressed again.
        done.left.push((record_path(folder, operation)?, why));
    }
    Ok(done)
}
