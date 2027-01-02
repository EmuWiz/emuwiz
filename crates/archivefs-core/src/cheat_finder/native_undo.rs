//! EXCALIBUR W8.1: RetroArch cheat file exports and updates as History &
//! Undo shows them. No undo engine of its own: the records are the cheat
//! installer's journals ([`discover_cheat_history`]) and Undo is the
//! existing rollback ([`execute_cheat_rollback_run`], the same one as
//! `emuwiz-cli retroarch-cheat-rollback`), exact-match rule included.
//!
//! RetroArch rewrites its cheat file whenever a game closes, so after a play
//! session the file is never the exact one any more. Undo then takes out only
//! the cheats EmuWiz added ([`take_out`]): each must be found exactly once,
//! and everything else in the file stays. That is an ordinary update through
//! the same installer, with its own backup, journal and History entry. Undo in
//! an emulator added later should follow the same rule.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::code_export::same_code;
use super::native_export::{
    self, CATALOGUE_SOURCE, FileChange, StagedCht, describe_change, field, number, read_certain,
    recounted, same_entries, sha_hex, write_staged,
};
use crate::patch_manager::{
    CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME, CHEAT_INSTALL_RUNS_DIRECTORY_NAME,
    CHEAT_ROLLBACK_RUNS_DIRECTORY_NAME, CheatDestinationAssessment, CheatHistoryEntry,
    CheatHistoryOptions, CheatInstallEntrySettlement, CheatInstallOutcome,
    CheatRollbackAvailability, CheatRollbackOptions, CheatRollbackOutcome, ChtEntry,
    discover_cheat_history, execute_cheat_rollback_run, parse_cheat_install_run,
};

/// Whether one change can be undone now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoState {
    Available,
    AlreadyUndone,
    /// Nothing of it remains (or nothing was written).
    NothingToUndo,
    /// It stays as it is; `why` says what changed.
    Refused,
}

/// One export or update, from its install record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheatFileRecord {
    pub run_id: String,
    pub journal: PathBuf,
    /// The cheat file's own name (the game file's name).
    pub game: String,
    pub destination: PathBuf,
    /// RetroArch's cheat folder as recorded.
    pub root: PathBuf,
    pub at: u64,
    /// An update of an existing file (otherwise a new file).
    pub update: bool,
    /// What it did, in words.
    pub did: Vec<String>,
    pub state: UndoState,
    pub why: Vec<String>,
    /// The file changed since, so Undo takes out only what was added.
    pub only_added: bool,
    /// An Undo was started before and the cheat is in the file: the Undo did not
    /// finish, RetroArch wrote it back, or the player added it.
    pub back_again: bool,
    /// This record is itself such an Undo.
    pub took_out: bool,
    /// It added nothing: it only switched one cheat on (`true`) or off.
    pub switched: Option<bool>,
    taken: Option<TakenOut>,
    installed_hash: Option<String>,
    observed_hash: Option<String>,
}

/// The file without the cheats one change added, or with the cheat it
/// switched on or off switched back.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TakenOut {
    names: Vec<String>,
    text: String,
    /// The state the cheat goes back to, for a switch.
    back_to: Option<bool>,
}

/// What one change was made from, what it wrote, and the file now.
struct Sides {
    before: Option<Vec<u8>>,
    written: Option<Vec<u8>>,
    current: Vec<u8>,
}

/// Run ids of an Undo that took cheats out name the run they undo.
const TOOK_OUT: &str = "cheat-undo-";

fn run_mark(run_id: &str) -> String {
    // Short, so the backup's file name is no longer than the first one's.
    sha_hex(run_id.as_bytes())[..10].to_string()
}

/// Whether `now` is the cheat EmuWiz wrote as `ours`. On or off does not
/// matter, nor do the settings RetroArch adds to every cheat it saves.
pub(super) fn same_cheat(ours: &ChtEntry, now: &ChtEntry) -> bool {
    let code = |e: &ChtEntry| e.code.clone().unwrap_or_default();
    let handler = |e: &ChtEntry| field(e, "handler").unwrap_or(0);
    ours.description == now.description
        && code(ours) == code(now)
        && handler(ours) == handler(now)
        && ours.extra_fields.iter().all(|(key, value)| {
            now.extra_fields.iter().any(|(k, v)| {
                k == key && (v == value || number(v).is_some_and(|n| number(value) == Some(n)))
            })
        })
}

/// It may be our cheat after someone changed it.
fn resembles(ours: &ChtEntry, now: &ChtEntry) -> bool {
    let code = |e: &ChtEntry| same_code(e.code.as_deref().unwrap_or_default());
    // A memory cheat has no code, only its address.
    let address = |e: &ChtEntry| {
        field(e, "address").filter(|_| field(e, "handler").is_some_and(|handler| handler != 0))
    };
    ours.description == now.description
        || (!code(ours).is_empty() && code(ours) == code(now))
        || (address(ours).is_some() && address(ours) == address(now))
}

/// The file as it is now without the cheats this change added, everything else
/// kept line for line. `None` when none of them is in it any more.
fn take_out(sides: &Sides) -> Result<Option<TakenOut>, String> {
    let (Some(before), Some(written)) = (&sides.before, &sides.written) else {
        return Err("EmuWiz's own copy of the change is missing or was altered".into());
    };
    let unknown = |_| "what EmuWiz added could not be read back".to_string();
    let before = read_certain(before).map_err(unknown)?;
    let written = read_certain(written).map_err(unknown)?;
    let kept = before.entries.len();
    if let Some(ours) = switched_entry(&before.entries, &written.entries) {
        return switch_back(ours, &sides.current);
    }
    if !same_entries(&before.entries, &written.entries) || written.entries.len() == kept {
        return Err("this change did not only add cheats".into());
    }
    let now = read_certain(&sides.current)
        .map_err(|why| format!("the file there now cannot be read with certainty ({why})"))?;
    let mut out: Vec<&ChtEntry> = Vec::new();
    for ours in &written.entries[kept..] {
        let name = ours.effective_description();
        let mut found = now.entries.iter().filter(|e| same_cheat(ours, e));
        match (found.next(), found.next()) {
            (Some(e), None) if out.iter().all(|o| o.index != e.index) => out.push(e),
            (Some(_), _) => return Err(format!("\"{name}\" is in the file more than once")),
            (None, _) if now.entries.iter().any(|e| resembles(ours, e)) => {
                return Err(format!("\"{name}\" was changed since it was added"));
            }
            (None, _) => {}
        }
    }
    if out.is_empty() {
        return Ok(None);
    }
    let gone = |index: u32| out.iter().any(|e| e.index == index);
    let left: Vec<&ChtEntry> = now.entries.iter().filter(|e| !gone(e.index)).collect();
    let mut text = String::with_capacity(sides.current.len());
    let current = std::str::from_utf8(&sides.current).map_err(|e| e.to_string())?;
    let mut counted = false;
    for line in current.split_inclusive('\n') {
        if let Some(new) = recounted(line, left.len()).filter(|_| !counted) {
            text.push_str(&new);
            counted = true;
            continue;
        }
        let Some((lead, index, rest)) = entry_line(line) else {
            text.push_str(line);
            continue;
        };
        if !gone(index) {
            let earlier = out.iter().filter(|e| e.index < index).count() as u32;
            text.push_str(&format!("{lead}cheat{}{rest}", index - earlier));
        }
    }
    // It must read back as every other cheat unchanged, and nothing else.
    let same = |a: &ChtEntry, b: &ChtEntry| {
        let values = |e: &ChtEntry| {
            e.source_fields
                .iter()
                .map(|f| (f.value.clone(), f.full_value_sha256))
                .collect::<Vec<_>>()
        };
        a.description == b.description
            && a.code == b.code
            && a.enabled_by_default == b.enabled_by_default
            && a.extra_fields == b.extra_fields
            && values(a) == values(b)
    };
    let good = counted
        && read_certain(text.as_bytes()).is_ok_and(|new| {
            new.declared_count == u32::try_from(left.len()).ok()
                && new.global_fields == now.global_fields
                && new.preserved_comments == now.preserved_comments
                && new.entries.len() == left.len()
                && left.iter().zip(&new.entries).all(|(a, b)| same(a, b))
        });
    if !good {
        return Err("the file without it could not be checked".into());
    }
    let names = out.iter().map(|e| e.effective_description()).collect();
    Ok(Some(TakenOut {
        names,
        text,
        back_to: None,
    }))
}

/// The one cheat, as written, that a change switched on or off without
/// changing anything else.
fn switched_entry<'a>(before: &[ChtEntry], written: &'a [ChtEntry]) -> Option<&'a ChtEntry> {
    if before.len() != written.len() {
        return None;
    }
    let mut found = None;
    for (a, b) in before.iter().zip(written) {
        if a.description != b.description || a.code != b.code || a.extra_fields != b.extra_fields {
            return None;
        }
        if a.enabled_by_default != b.enabled_by_default && found.replace(b).is_some() {
            return None;
        }
    }
    found
}

/// The file now with the cheat that was switched as `ours` switched back.
/// `None` when it is not in that state any more, or not there.
fn switch_back(ours: &ChtEntry, current: &[u8]) -> Result<Option<TakenOut>, String> {
    let now = read_certain(current)
        .map_err(|why| format!("the file there now cannot be read with certainty ({why})"))?;
    let name = ours.effective_description();
    let mut found = now.entries.iter().filter(|e| same_cheat(ours, e));
    let entry = match (found.next(), found.next()) {
        (Some(e), None) => e,
        (Some(_), _) => return Err(format!("\"{name}\" is in the file more than once")),
        (None, _) if now.entries.iter().any(|e| resembles(ours, e)) => {
            return Err(format!("\"{name}\" was changed since it was switched"));
        }
        (None, _) => return Ok(None),
    };
    if entry.enabled_by_default != ours.enabled_by_default {
        return Ok(None);
    }
    let back_to = !ours.enabled_by_default;
    Ok(Some(TakenOut {
        text: with_switch(current, entry.index, back_to)?,
        names: vec![name],
        back_to: Some(back_to),
    }))
}

/// `current` with cheat `index` on or off and every other byte kept. The
/// result is read back and compared; anything unexpected is refused.
pub(super) fn with_switch(current: &[u8], index: u32, on: bool) -> Result<String, String> {
    let old = read_certain(current)?;
    let text = std::str::from_utf8(current).map_err(|e| e.to_string())?;
    let mut new = String::with_capacity(text.len() + 1);
    let mut changed = 0;
    for line in text.split_inclusive('\n') {
        let value = entry_line(line)
            .filter(|(_, i, _)| *i == index)
            .and_then(|(_, _, rest)| rest.strip_prefix("_enable"))
            .and_then(|rest| rest.trim_start().strip_prefix('='))
            .map(str::trim_start);
        let word = value.and_then(|v| {
            let v = v.strip_prefix('"').unwrap_or(v);
            ["true", "false"]
                .into_iter()
                .find(|w| v.starts_with(w))
                .map(|w| (v, w))
        });
        let Some((value, word)) = word else {
            new.push_str(line);
            continue;
        };
        new.push_str(&line[..line.len() - value.len()]);
        new.push_str(if on { "true" } else { "false" });
        new.push_str(&value[word.len()..]);
        changed += 1;
    }
    if changed == 0 {
        return Err(
            "The file does not say whether this cheat is on or off, so nothing was changed. \
             Switch it once in RetroArch (Quick Menu, then Cheats), then look again."
                .into(),
        );
    }
    let good = changed == 1
        && read_certain(new.as_bytes()).is_ok_and(|read| {
            read.declared_count == old.declared_count
                && read.global_fields == old.global_fields
                && read.preserved_comments == old.preserved_comments
                && read.entries.len() == old.entries.len()
                && old.entries.iter().zip(&read.entries).all(|(a, b)| {
                    a.index == b.index
                        && a.description == b.description
                        && a.code == b.code
                        && a.extra_fields == b.extra_fields
                        && b.enabled_by_default
                            == if a.index == index {
                                on
                            } else {
                                a.enabled_by_default
                            }
                })
        });
    if good {
        Ok(new)
    } else {
        Err("the file with the cheat switched could not be checked".into())
    }
}

/// A `cheat<N>_…` line as what comes before it, `N`, and the rest.
fn entry_line(line: &str) -> Option<(&str, u32, &str)> {
    let start = line.len() - line.trim_start().len();
    let after = line[start..].strip_prefix("cheat")?;
    let digits = after.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &after[digits..];
    let index = after[..digits].parse().ok()?;
    rest.starts_with('_')
        .then_some((&line[..start], index, rest))
}

pub(crate) fn history_options(data_dir: &Path) -> CheatHistoryOptions {
    CheatHistoryOptions {
        journal_root: data_dir.join(CHEAT_INSTALL_RUNS_DIRECTORY_NAME),
        backup_root: data_dir.join(CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME),
        rollback_journal_root: data_dir.join(CHEAT_ROLLBACK_RUNS_DIRECTORY_NAME),
    }
}

/// A file read only when its content is the recorded one.
pub(super) fn read_known(path: &Path, hash: Option<&str>) -> Option<Vec<u8>> {
    let bytes = native_export::read_cht(path).ok()?;
    (Some(sha_hex(&bytes).as_str()) == hash).then_some(bytes)
}

/// The copy of what was written, kept in EmuWiz's own export folder.
fn written(data_dir: &Path, e: &CheatHistoryEntry) -> Option<Vec<u8>> {
    let copy = Path::new(&e.source_path.display);
    if e.source_path.lossy || copy.parent()? != data_dir.join("cheat-exports/retroarch") {
        return None;
    }
    read_known(copy, e.installed_hash.as_deref())
}

/// The Cheat Finder's RetroArch exports and updates, newest first, and any
/// record that could not be read.
pub fn records(data_dir: &Path) -> (Vec<CheatFileRecord>, Vec<String>) {
    let report = discover_cheat_history(&history_options(data_dir));
    let warnings = report
        .warnings
        .iter()
        .map(|w| format!("{}: {}", w.path.display, w.message))
        .collect();
    let mut out: Vec<CheatFileRecord> = Vec::new();
    let mut now: Vec<Option<Sides>> = Vec::new();
    // The untouched copy of each file from before its change.
    let mut kept: Vec<Option<(String, bool)>> = Vec::new();
    // Runs whose cheats a later Undo took out, unless that was undone too.
    let mut taken_out: Vec<String> = Vec::new();
    // The same, only for an Undo recorded as finished.
    let mut finished: Vec<String> = Vec::new();
    for j in &report.entries {
        if j.catalogue_source != CATALOGUE_SOURCE || j.dry_run {
            continue;
        }
        let (Some(e), Some(root)) = (j.entries.first(), j.destination_root.as_ref()) else {
            continue;
        };
        let Some(dest) = e.destination_path.as_ref() else {
            continue;
        };
        if root.lossy || dest.lossy || j.journal_path.lossy {
            continue;
        }
        let destination = PathBuf::from(&dest.display);
        let update = e.original_outcome == CheatInstallOutcome::ReplacedWithBackup;
        let copy = written(data_dir, e);
        let mut did = Vec::new();
        // `cheats = 0` stands for "no file before".
        let before = match (&e.backup_path, update) {
            (Some(b), true) if !b.lossy => {
                read_known(Path::new(&b.display), e.previous_hash.as_deref())
            }
            (_, false) => Some(b"cheats = 0\n".to_vec()),
            _ => None,
        };
        // Only a backup with the recorded checksum is called the old file.
        let proven = before.is_some();
        let mut switched = None;
        if let (Some(before), Some(new)) = (&before, &copy) {
            did = describe_change(before, new).lines;
            if let (Ok(a), Ok(b)) = (read_certain(before), read_certain(new)) {
                switched = switched_entry(&a.entries, &b.entries).map(|e| e.enabled_by_default);
            }
        }
        let took_out = j.run_id.starts_with(TOOK_OUT);
        if took_out
            && update
            && e.applied
            && e.settlement == CheatInstallEntrySettlement::Settled
            && e.rollback_availability != CheatRollbackAvailability::AlreadyCompleted
            && let Some((_, mark)) = j.run_id.rsplit_once('-')
        {
            finished.push(mark.to_string());
            taken_out.push(mark.to_string());
        } else if took_out
            && update
            // Undone again, or stopped before it changed anything.
            && !matches!(
                e.rollback_availability,
                CheatRollbackAvailability::AlreadyCompleted | CheatRollbackAvailability::Unnecessary
            )
            && let Some((_, mark)) = j.run_id.rsplit_once('-')
        {
            taken_out.push(mark.to_string());
        }
        let (state, why) = match e.rollback_availability {
            CheatRollbackAvailability::Available => (UndoState::Available, Vec::new()),
            CheatRollbackAvailability::AlreadyCompleted => (UndoState::AlreadyUndone, Vec::new()),
            CheatRollbackAvailability::Unnecessary => (
                UndoState::NothingToUndo,
                vec![
                    if e.destination == CheatDestinationAssessment::Missing {
                        "The file is no longer there, so there is nothing to undo."
                    } else {
                        "Nothing of this change is in the file now."
                    }
                    .to_string(),
                ],
            ),
            CheatRollbackAvailability::BlockedDestinationChanged
                if e.destination == CheatDestinationAssessment::Missing =>
            {
                (
                    UndoState::Refused,
                    vec!["The file no longer has this name: it was removed, or renamed with its game. EmuWiz leaves it as it is.".to_string()],
                )
            }
            CheatRollbackAvailability::BlockedDestinationChanged => {
                (UndoState::Refused, Vec::new())
            }
            _ => (UndoState::Refused, e.rollback_reasons.clone()),
        };
        // Both sides of a changed file, for the words below.
        let sides = (state == UndoState::Refused && why.is_empty())
            .then(|| {
                let current = read_known(&destination, e.destination_observed_hash.as_deref())?;
                Some(Sides {
                    before,
                    written: copy,
                    current,
                })
            })
            .flatten();
        now.push(sides);
        kept.push(
            (e.backup_path.as_ref())
                .filter(|b| update && !b.lossy && Path::new(&b.display).is_file())
                .map(|b| (b.display.clone(), proven)),
        );
        out.push(CheatFileRecord {
            run_id: j.run_id.clone(),
            journal: PathBuf::from(&j.journal_path.display),
            game: destination
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            destination,
            root: PathBuf::from(&root.display),
            at: j
                .completed_at_unix_seconds
                .unwrap_or(j.started_at_unix_seconds),
            update,
            did,
            state,
            why,
            only_added: false,
            back_again: false,
            took_out,
            switched,
            taken: None,
            installed_hash: e.installed_hash.clone(),
            observed_hash: e.destination_observed_hash.clone(),
        });
    }
    let was_taken_out =
        |r: &CheatFileRecord| !r.took_out && taken_out.contains(&run_mark(&r.run_id));
    let already = |r: &mut CheatFileRecord| {
        r.state = UndoState::AlreadyUndone;
        r.why.clear();
    };
    for i in 0..out.len() {
        // Undone once is undone: the same state later is another change's or
        // the player's own doing.
        if out[i].switched.is_some()
            && !out[i].took_out
            && finished.contains(&run_mark(&out[i].run_id))
        {
            already(&mut out[i]);
            continue;
        }
        if was_taken_out(&out[i]) && out[i].state != UndoState::Available {
            // Unless it is in the file again: RetroArch, started during the
            // Undo, can write it back.
            match now[i].as_ref().map(take_out) {
                Some(Ok(Some(_))) => {}
                _ => {
                    already(&mut out[i]);
                    continue;
                }
            }
        }
        if out[i].state != UndoState::Refused || !out[i].why.is_empty() {
            continue;
        }
        let by_emuwiz = out.iter().enumerate().any(|(k, o)| {
            k != i
                && (!o.took_out || out[i].took_out)
                && !o.only_added
                && o.destination == out[i].destination
                && o.state == UndoState::Available
                && o.installed_hash.is_some()
                && o.installed_hash == out[i].observed_hash
        });
        if by_emuwiz && was_taken_out(&out[i]) {
            already(&mut out[i]);
            continue;
        }
        if by_emuwiz {
            out[i].why =
                vec!["A later EmuWiz update changed this file. Undo that one first.".to_string()];
            continue;
        }
        if out[i].took_out {
            out[i].why = vec![
                if out[i].switched.is_some() {
                    "The file has changed since, so it is left as it is now."
                } else {
                    "The file has changed since, so it is left as it is now. To have the cheat \
                     back, add it again."
                }
                .to_string(),
            ];
            continue;
        }
        let sides = now[i].take();
        match sides.as_ref().map(take_out) {
            Some(Ok(Some(taken))) => {
                out[i].state = UndoState::Available;
                out[i].only_added = true;
                out[i].back_again = was_taken_out(&out[i]);
                out[i].why = vec![
                    if out[i].switched.is_some() {
                        "The file has changed since; RetroArch saves it whenever a game closes. \
                         Undo switches only this cheat back and keeps everything else."
                    } else if out[i].back_again {
                        "An Undo was started for this before, but the same cheat is in the file. \
                         The Undo may not have finished, RetroArch may have written the cheat \
                         back, or you may have added it yourself. Undo takes out only that cheat."
                    } else {
                        "The file has changed since; RetroArch saves it whenever a game closes. \
                         Undo takes out only what EmuWiz added and keeps everything else."
                    }
                    .to_string(),
                ];
                out[i].taken = Some(taken);
            }
            Some(Ok(None)) => {
                out[i].state = UndoState::NothingToUndo;
                out[i].why = vec![
                    if out[i].switched.is_some() {
                        "The cheat is not in the file any more, or was switched back since."
                    } else {
                        "What EmuWiz added is not in the file any more."
                    }
                    .to_string(),
                ];
            }
            Some(Err(why)) => out[i].why = refusal(sides, &why),
            None => out[i].why = refusal(None, ""),
        }
        if out[i].state == UndoState::Refused
            && let Some((backup, proven)) = &kept[i]
        {
            out[i].why.push(if *proven {
                format!(
                    "The file as it was before this change is kept here, if you want to go back \
                     to it yourself: {backup}"
                )
            } else {
                format!(
                    "There is a backup here, but EmuWiz could not confirm that it is the file \
                     from before this change, so look at it before you use it: {backup}"
                )
            });
        }
    }
    // Times are whole seconds; run ids carry the order within one.
    out.sort_by(|a, b| (b.at, &b.run_id).cmp(&(a.at, &a.run_id)));
    // Two records whose files are byte-identical both match: newest first,
    // so an Undo always goes back one step (found in the live run).
    for i in 0..out.len() {
        let newer = out[..i].iter().any(|o| {
            o.state == UndoState::Available
                && (!o.took_out || out[i].took_out)
                && o.destination == out[i].destination
                // Taking out one change's cheats does not depend on another's.
                && (!(o.only_added || out[i].only_added)
                    || o.did.iter().any(|line| out[i].did.contains(line)))
        });
        if newer && out[i].state == UndoState::Available && was_taken_out(&out[i]) {
            already(&mut out[i]);
        } else if newer && out[i].state == UndoState::Available {
            out[i].state = UndoState::Refused;
            out[i].only_added = false;
            out[i].why =
                vec!["A later EmuWiz change made this file. Undo that one first.".to_string()];
        }
    }
    (out, warnings)
}

fn refusal(sides: Option<Sides>, reason: &str) -> Vec<String> {
    let Some((Some(recorded), current)) = sides.map(|s| (s.written, s.current)) else {
        return vec![
            "The file is not the one EmuWiz wrote, so it is left exactly as it is. What changed \
             could not be worked out."
                .into(),
        ];
    };
    let change = describe_change(&recorded, &current);
    let mut why = vec![if change.retroarch_like {
        "The file is not exactly the one EmuWiz wrote. This is what RetroArch does by itself: it \
         rewrites the file when it closes and saves which cheats are on."
            .to_string()
    } else {
        "The file was changed outside EmuWiz (by hand, in RetroArch's menu or by another program)."
            .to_string()
    }];
    why.extend(change.lines);
    why.push(format!(
        "Undo cannot be sure which cheat to take out: {reason}. Nothing is changed."
    ));
    why
}

/// Undoes one record through the existing rollback: a dry run first, then
/// the same run for real. It acts in the folder its own record names, never one
/// looked up now: the player may have another RetroArch selected since. Every check is the
/// engine's, made again on the file as it is at that moment. `idle` says
/// whether RetroArch is closed ([`super::running_guard::retroarch_idle`]);
/// it is asked first, again right before the change, and after it.
pub fn undo(
    data_dir: &Path,
    run_id: &str,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    let (all, _) = records(data_dir);
    let mut found = all.into_iter().filter(|r| r.run_id == run_id);
    let record = match (found.next(), found.next()) {
        (Some(r), None) => r,
        _ => return Err("this change's record could not be found".into()),
    };
    if record.state != UndoState::Available {
        return Err(if record.why.is_empty() {
            "this change was already undone".to_string()
        } else {
            record.why.join(" ")
        });
    }
    let target_root = record.root.as_path();
    idle(target_root)?;
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    if record.only_added {
        return undo_added(data_dir, &record, now, idle);
    }
    let run = |dry_run: bool| {
        execute_cheat_rollback_run(
            &record.journal,
            &CheatRollbackOptions {
                journal_path: record.journal.clone(),
                destination_root: target_root.to_path_buf(),
                backup_directory: data_dir.join(CHEAT_INSTALL_BACKUPS_DIRECTORY_NAME),
                rollback_journal_directory: data_dir.join(CHEAT_ROLLBACK_RUNS_DIRECTORY_NAME),
                dry_run,
                confirmed: !dry_run,
                run_id: format!("cheat-rollback-{:x}-{}", now.as_nanos(), std::process::id()),
                started_at_unix_seconds: now.as_secs(),
            },
        )
    };
    let failed = |o: CheatRollbackOutcome, message: &str| {
        if o == CheatRollbackOutcome::FailedDestinationChanged {
            // It changed after the page was read: say what changed.
            let again = records(data_dir).0;
            again
                .into_iter()
                .find(|r| r.run_id == run_id)
                .filter(|r| r.state == UndoState::Refused && !r.why.is_empty())
                .map_or_else(
                    || "the file changed, so nothing was undone".to_string(),
                    |r| r.why.join(" "),
                )
        } else {
            format!("nothing was undone ({o:?}: {message})")
        }
    };
    let dry = run(true);
    match dry.run.entries.as_slice() {
        [e] if matches!(
            e.outcome,
            CheatRollbackOutcome::WouldRemoveInstalledFile
                | CheatRollbackOutcome::WouldRestoreBackup
        ) => {}
        [e] => return Err(failed(e.outcome, &e.message)),
        _ => return Err("the record does not describe exactly one file".into()),
    }
    idle(target_root)?;
    let done = run(false);
    let entry = done
        .run
        .entries
        .first()
        .ok_or("the rollback reported nothing")?;
    let said = match entry.outcome {
        CheatRollbackOutcome::RemovedInstalledFile => format!(
            "Undone: {} was removed. There was no file before it.",
            record.destination.display()
        ),
        CheatRollbackOutcome::RestoredBackup => format!(
            "Undone: {} is exactly the file it was before the update.",
            record.destination.display()
        ),
        CheatRollbackOutcome::AlreadyRestored => "It was already undone.".to_string(),
        other => return Err(failed(other, &entry.message)),
    };
    let said = match idle(target_root) {
        Ok(()) => said,
        Err(_) => format!(
            "{said} But RetroArch was started meanwhile and may write its own version back when \
             it closes; check the file then."
        ),
    };
    match done.journal_error {
        None => Ok(said),
        Some(e) => Ok(format!("{said} But its record could not be completed: {e}")),
    }
}

/// Takes out only what `record` added, or switches its cheat back, from the file exactly as it was when the
/// record was read (the installer refuses any other), backed up and recorded.
fn undo_added(
    data_dir: &Path,
    record: &CheatFileRecord,
    now: std::time::Duration,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    let target_root = record.root.as_path();
    let name = |path: Option<&Path>| Some(path?.file_name()?.to_str()?.to_string());
    let (Some(folder), Some(file_name), Some(taken), Some(current)) = (
        name(record.destination.parent()),
        name(Some(&record.destination)),
        &record.taken,
        &record.observed_hash,
    ) else {
        return Err("this change's record is not complete".into());
    };
    if record.destination != target_root.join(&folder).join(&file_name) {
        return Err("this change's file is not in RetroArch's cheat folder".into());
    }
    let run_id = format!(
        "{TOOK_OUT}{:x}-{}",
        now.as_nanos(),
        run_mark(&record.run_id)
    );
    let staged = StagedCht {
        file_name: &file_name,
        destination: &record.destination,
        text: &taken.text,
        // The folder is the one the file is in already.
        platform: None,
        emulator: "retroarch",
        cheats: taken.names.len(),
        change: FileChange::Update(current.clone()),
        game_sha256: None,
        evidence: format!("undo of {}", record.run_id),
    };
    let into = (target_root, folder.as_str());
    write_staged(staged, into, data_dir, (&run_id, now.as_secs()), idle)?;
    let what = match taken.back_to {
        None => "taken out",
        Some(true) => "switched on again",
        Some(false) => "switched off again",
    };
    let said = format!(
        "Undone: {} was {what}. Everything else in {} was kept, and the file was backed up \
         first.",
        taken
            .names
            .iter()
            .map(|n| format!("\"{n}\""))
            .collect::<Vec<_>>()
            .join(", "),
        record.destination.display()
    );
    Ok(match idle(target_root) {
        Ok(()) => said,
        Err(_) => format!(
            "{said} But RetroArch was started meanwhile and may write its own version back when \
             it closes; check the file then."
        ),
    })
}

/// For the CLI rollback: `Err` when `journal` is a Cheat Finder record and
/// RetroArch is running. Other journals keep their own rules.
pub fn check_cli_rollback(journal: &Path, cheat_root: &Path) -> Result<(), String> {
    cli_rollback(journal, cheat_root, &super::running_guard::retroarch_idle)
}

fn cli_rollback(
    journal: &Path,
    cheat_root: &Path,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let ours = std::fs::read_to_string(journal)
        .ok()
        .and_then(|t| parse_cheat_install_run(&t).ok())
        .is_some_and(|run| run.catalogue_source == CATALOGUE_SOURCE);
    if ours { idle(cheat_root) } else { Ok(()) }
}

#[cfg(test)]
mod tests;
