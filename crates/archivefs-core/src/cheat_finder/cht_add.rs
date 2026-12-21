//! Adds any number of ordinary cheats to a game's RetroArch cheat file and
//! keeps everything already in it. The one way in for the older cheat pages,
//! the import page and the command line, instead of writing a whole new file.
//!
//! No writer or Undo of its own: [`write_staged`] writes (backup, journal,
//! atomic exchange, refused while RetroArch runs) and [`super::native_undo`]
//! takes out exactly what was added, also after RetroArch rewrote the file.
//!
//! [`lost_cheats`] finds cheats that EmuWiz versions before 2026-12-21
//! replaced, in the backups those versions kept. Bringing them back is an
//! ordinary addition: what the player has now stays, and Undo works.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use super::native_export::{
    CATALOGUE_SOURCE, FileChange, StagedCht, append, fold, read_certain, read_cht, same_entries,
    sha_hex, write_staged,
};
use super::native_undo::{history_options, read_known, same_cheat};
use crate::patch_manager::{
    CheatInstallOutcome, ChtDocument, ChtEntry, ChtInstallEntry, DestinationState, PreviewAdapter,
    SharedApplyOutcome, assess_destination, discover_cheat_history, discover_shared_apply_history,
    render_cht_file,
};

/// Where one game's cheat file is, below RetroArch's cheat folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChtPlace {
    pub cheat_root: PathBuf,
    /// The core's folder.
    pub folder: String,
    pub file_name: String,
}

impl ChtPlace {
    pub fn path(&self) -> PathBuf {
        self.cheat_root.join(&self.folder).join(&self.file_name)
    }
}

/// One checked addition, exactly as it will be written.
#[derive(Debug, Clone)]
pub struct AddPlan {
    pub place: ChtPlace,
    /// Names of the cheats that go in.
    pub added: Vec<String>,
    /// Already in the file, on or off; left as they are.
    pub there: Vec<String>,
    /// The file has a different cheat of that name, which is kept instead.
    pub clash: Vec<String>,
    /// How many cheats the file has now; all are kept.
    pub kept: usize,
    text: String,
    previous_sha256: Option<String>,
}

/// The entry's text at file index `i`, as the catalogue pages render it.
fn entry_text(entry: &ChtInstallEntry, i: usize) -> String {
    render_cht_file(std::slice::from_ref(entry), &[])
        .lines()
        .filter_map(|line| line.strip_prefix("cheat0_"))
        .map(|rest| format!("cheat{i}_{rest}\n"))
        .collect()
}

fn code(entry: &ChtEntry) -> String {
    super::code_export::same_code(entry.code.as_deref().unwrap_or_default())
}

/// `entry` is in `all` already, whatever its name or state.
fn is_there(entry: &ChtEntry, all: &[ChtEntry]) -> bool {
    all.iter()
        .any(|e| same_cheat(entry, e) || (!code(entry).is_empty() && code(entry) == code(e)))
}

fn same_name(entry: &ChtEntry, all: &[ChtEntry]) -> bool {
    all.iter()
        .any(|e| fold(&e.effective_description()) == fold(&entry.effective_description()))
}

/// Checks the file and works out the change. Writes nothing.
pub fn plan(cheats: &[ChtInstallEntry], place: &ChtPlace) -> Result<AddPlan, String> {
    let found = assess_destination(
        &place.cheat_root,
        OsStr::new(&place.folder),
        OsStr::new(&place.file_name),
    )
    .map_err(|e| format!("RetroArch's cheat folder is not safe to write: {e}"))?;
    let path = place.path();
    let existing = match found.destination_state {
        DestinationState::Absent => None,
        DestinationState::RegularFile => Some(
            read_cht(&path).map_err(|e| format!("{} could not be read: {e}", path.display()))?,
        ),
        other => {
            return Err(format!(
                "{} is not a plain file ({other:?})",
                path.display()
            ));
        }
    };
    let left = |why: String| format!("{} is left exactly as it is: {why}.", path.display());
    let bytes = existing.as_deref().unwrap_or(b"cheats = 0\n");
    let old = read_certain(bytes).map_err(left)?;
    let old_text = std::str::from_utf8(bytes).map_err(|e| left(e.to_string()))?;

    let (mut added, mut there, mut clash) = (Vec::new(), Vec::new(), Vec::new());
    let mut wanted: Vec<(&ChtInstallEntry, ChtEntry)> = Vec::new();
    for cheat in cheats {
        // Read back alone first, so it is judged as RetroArch will see it.
        let alone = format!("cheats = 1\n{}", entry_text(cheat, 0));
        let Some(entry) = read_certain(alone.as_bytes())
            .ok()
            .and_then(|read| read.entries.into_iter().next())
            .filter(ChtEntry::is_selectable)
        else {
            return Err(format!(
                "\"{}\" is not a complete cheat, so nothing was changed.",
                cheat.description
            ));
        };
        let name = entry.effective_description();
        let taken: Vec<ChtEntry> = wanted.iter().map(|(_, e)| e.clone()).collect();
        if is_there(&entry, &old.entries) || is_there(&entry, &taken) {
            there.push(name);
        } else if same_name(&entry, &old.entries) || same_name(&entry, &taken) {
            clash.push(name);
        } else {
            added.push(name);
            wanted.push((cheat, entry));
        }
    }
    let kept = old.entries.len();
    let text = append(old_text, kept, wanted.len(), |i, n| {
        entry_text(wanted[n].0, i)
    })
    .map_err(left)?;
    if !reads_back(&old, &wanted, &text) {
        return Err(left("the updated file could not be checked".into()));
    }
    Ok(AddPlan {
        place: place.clone(),
        added,
        there,
        clash,
        kept,
        text,
        previous_sha256: existing.as_deref().map(sha_hex),
    })
}

/// Every old cheat unchanged, then the new ones exactly as asked.
fn reads_back(old: &ChtDocument, wanted: &[(&ChtInstallEntry, ChtEntry)], text: &str) -> bool {
    read_certain(text.as_bytes()).is_ok_and(|new| {
        let count = old.entries.len();
        new.entries.len() == count + wanted.len()
            && new.global_fields == old.global_fields
            && new.preserved_comments == old.preserved_comments
            && same_entries(&old.entries, &new.entries)
            && new.entries[count..].iter().zip(wanted).all(|(e, (_, w))| {
                e.description == w.description
                    && e.code == w.code
                    && e.enabled_by_default == w.enabled_by_default
                    && e.extra_fields == w.extra_fields
            })
    })
}

/// Writes exactly `plan` and returns the run its Undo needs
/// ([`super::native_undo::undo`]).
pub fn apply(
    plan: &AddPlan,
    evidence: &str,
    data_dir: &Path,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    if plan.added.is_empty() {
        return Err("There is nothing to add, so nothing was changed.".into());
    }
    let place = &plan.place;
    idle(&place.cheat_root)?;
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let run_id = format!("cheat-install-{:x}-{}", now.as_nanos(), std::process::id());
    let staged = StagedCht {
        file_name: &place.file_name,
        destination: &place.path(),
        text: &plan.text,
        platform: None,
        emulator: "retroarch",
        cheats: plan.added.len(),
        change: match &plan.previous_sha256 {
            Some(previous) => FileChange::Update(previous.clone()),
            None => FileChange::New,
        },
        game_sha256: None,
        evidence: evidence.into(),
    };
    let into = (place.cheat_root.as_path(), place.folder.as_str());
    write_staged(staged, into, data_dir, (&run_id, now.as_secs()), idle)?;
    Ok(run_id)
}

/// Cheats an earlier EmuWiz replaced that are not in the file now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LostCheats {
    pub place: ChtPlace,
    /// When they were replaced (Unix time).
    pub at: u64,
    /// EmuWiz's untouched copy of the file from before.
    pub backup: PathBuf,
    pub cheats: Vec<ChtInstallEntry>,
}

/// Every recoverable loss, newest first, and what could not be checked. Reads
/// only EmuWiz's records and backups and the cheat files they name. The player
/// may have removed a cheat on purpose, so this is only ever offered.
pub fn lost_cheats(data_dir: &Path) -> (Vec<LostCheats>, Vec<String>) {
    let (mut found, mut notes) = (Vec::new(), Vec::new());
    let mut look = |root: &Path, below: &Path, at: u64, backup: &Path, hash: Option<&str>| {
        let Some(place) = place_of(root, below) else {
            return;
        };
        let bad = format!(
            "The earlier cheats for {} could not be checked: ",
            place.file_name
        );
        let Some(bytes) = read_known(backup, hash) else {
            notes.push(format!("{bad}the backup is missing or was altered."));
            return;
        };
        let before = match read_certain(&bytes) {
            Ok(before) => before,
            Err(why) => {
                notes.push(format!("{bad}{why}. The backup is {}.", backup.display()));
                return;
            }
        };
        let path = place.path();
        let now = match read_cht(&path) {
            Ok(bytes) => match read_certain(&bytes) {
                Ok(now) => now.entries,
                Err(why) => {
                    notes.push(format!("{bad}the file there now is unclear ({why})."));
                    return;
                }
            },
            Err(_) if !path.exists() => Vec::new(),
            Err(why) => {
                notes.push(format!("{bad}{why}."));
                return;
            }
        };
        let cheats: Vec<_> = (before.entries.iter())
            .filter(|e| e.is_selectable() && !is_there(e, &now))
            .map(|e| ChtInstallEntry {
                description: e.effective_description(),
                code: e.code.clone().unwrap_or_default(),
                enabled: e.enabled_by_default,
                extra_fields: e.extra_fields.clone(),
            })
            .collect();
        if !cheats.is_empty() {
            found.push(LostCheats {
                place,
                at,
                backup: backup.to_path_buf(),
                cheats,
            });
        }
    };

    // Cheats & Mods and the import page.
    let shared = discover_shared_apply_history(&data_dir.join("shared-cheat-history"));
    for (_, journal) in &shared.journals {
        if journal.context.adapter != PreviewAdapter::RetroArch {
            continue;
        }
        for entry in &journal.entries {
            if entry.outcome == SharedApplyOutcome::ReplacedExisting
                && let Ok(root) = journal.destination_root.to_path_buf()
                && let Ok(below) = entry.plan_entry.destination_relative_path.to_path_buf()
                && let Some(Ok(backup)) = entry.backup_path.as_ref().map(|b| b.to_path_buf())
            {
                let at = journal.timestamp_unix_seconds;
                look(&root, &below, at, &backup, entry.backup_digest.as_deref());
            }
        }
    }
    // The command line. The Cheat Finder's own runs only ever add.
    for run in &discover_cheat_history(&history_options(data_dir)).entries {
        let Some(root) = run.destination_root.as_ref().filter(|r| !r.lossy) else {
            continue;
        };
        if run.catalogue_source == CATALOGUE_SOURCE || run.dry_run {
            continue;
        }
        let root = Path::new(&root.display);
        for entry in &run.entries {
            if entry.original_outcome == CheatInstallOutcome::ReplacedWithBackup
                && entry.applied
                && let Some(to) = entry.destination_path.as_ref().filter(|p| !p.lossy)
                && let Ok(below) = Path::new(&to.display).strip_prefix(root)
                && let Some(backup) = entry.backup_path.as_ref().filter(|p| !p.lossy)
            {
                let at = run.started_at_unix_seconds;
                let backup = Path::new(&backup.display);
                look(root, below, at, backup, entry.previous_hash.as_deref());
            }
        }
    }
    found.sort_by_key(|lost| std::cmp::Reverse(lost.at));
    (found, notes)
}

/// `below` is exactly one core folder and one cheat file.
fn place_of(root: &Path, below: &Path) -> Option<ChtPlace> {
    let mut parts = below.components().map(|part| match part {
        Component::Normal(name) => name.to_str().map(str::to_string),
        _ => None,
    });
    let (folder, file_name) = (parts.next()??, parts.next()??);
    (parts.next().is_none() && file_name.to_ascii_lowercase().ends_with(".cht")).then(|| ChtPlace {
        cheat_root: root.to_path_buf(),
        folder,
        file_name,
    })
}

#[cfg(test)]
mod tests;
