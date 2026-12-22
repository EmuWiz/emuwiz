//! Adds any number of ordinary cheats to a game's RetroArch cheat file and
//! keeps everything already in it. The one way in for the older cheat pages,
//! the import page and the command line, instead of writing a whole new file.
//!
//! No writer or Undo of its own: [`write_staged`] writes (backup, journal,
//! atomic exchange, refused while RetroArch runs) and [`super::native_undo`]
//! takes out exactly what was added, also after RetroArch rewrote the file.
//!
//! [`lost_cheats`] finds cheats that EmuWiz versions before 2026-12-21
//! replaced, in the backups those versions kept, and cheats those versions put
//! in a folder RetroArch does not read (named after the core's file). Bringing
//! them back is an ordinary addition to the file RetroArch reads: what the
//! player has now stays, the old file stays, and Undo works.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;

use super::native_export::{
    CATALOGUE_SOURCE, FileChange, StagedCht, append, fold, read_certain, read_cht, same_entries,
    sha_hex, write_staged,
};
use super::native_undo::{history_options, read_known, same_cheat};
use crate::patch_manager::{
    CheatAvailabilityEntry, CheatCatalogueFormat, CheatDestinationRequest, CheatGameRecord,
    CheatInstallOutcome, CheatStagingAction, ChtDocument, ChtEntry, ChtInstallEntry,
    DestinationState, PreviewAdapter, SharedApplyOutcome, assess_destination,
    discover_cheat_history, discover_shared_apply_history, render_cht_file,
    render_installable_cheat_document,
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

/// The place RetroArch reads for the game of `request`. `core_name` is the
/// name the core gives itself ([`super::native_export::core_own_name`]), never
/// its file name: RetroArch names the folder after it.
pub fn place_for(request: &CheatDestinationRequest, core_name: &str) -> Result<ChtPlace, String> {
    let root = &request.profile_cheat_root;
    if !root.is_dir() {
        return Err(format!(
            "RetroArch's cheat folder ({}) cannot be used from here. In RetroArch, choose a \
             folder of your own under Settings, Directory, Cheat Files, then try again.",
            root.display()
        ));
    }
    let game = request
        .content_basename
        .as_deref()
        .ok_or("The name of the game's file is not known, so nothing was changed.")?;
    Ok(ChtPlace {
        cheat_root: root.clone(),
        folder: core_name.to_string(),
        // An ending of its own, so a dot in the name is not taken for one.
        file_name: super::native_export::cht_file_name(Path::new(&format!("{game}.game")))?,
    })
}

/// Every usable cheat of a RetroArch cheat file, as it is, on or off.
pub fn cheats_in_file(path: &Path) -> Result<Vec<ChtInstallEntry>, String> {
    let bytes = read_cht(path).map_err(|e| format!("{} could not be read: {e}", path.display()))?;
    let read = read_certain(&bytes).map_err(|why| format!("{}: {why}", path.display()))?;
    Ok((read.entries.iter().filter(|e| e.is_selectable()))
        .map(to_add)
        .collect())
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

impl AddPlan {
    /// The game's file is exactly what this plan writes: also after a write
    /// that failed later, at its record.
    pub fn is_written(&self) -> bool {
        read_cht(&self.place.path()).is_ok_and(|now| now == self.text.as_bytes())
    }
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

/// A cheat read from a file, to go into another as it is.
fn to_add(entry: &ChtEntry) -> ChtInstallEntry {
    ChtInstallEntry {
        description: entry.effective_description(),
        code: entry.code.clone().unwrap_or_default(),
        enabled: entry.enabled_by_default,
        extra_fields: entry.extra_fields.clone(),
    }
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
    write(
        &plan.place,
        &plan.text,
        plan.previous_sha256.clone(),
        plan.added.len(),
        evidence,
        data_dir,
        idle,
    )
}

fn write(
    place: &ChtPlace,
    text: &str,
    previous_sha256: Option<String>,
    cheats: usize,
    evidence: &str,
    data_dir: &Path,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    idle(&place.cheat_root)?;
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let run_id = format!("cheat-install-{:x}-{}", now.as_nanos(), std::process::id());
    let staged = StagedCht {
        file_name: &place.file_name,
        destination: &place.path(),
        text,
        platform: None,
        emulator: "retroarch",
        cheats,
        change: match previous_sha256 {
            Some(previous) => FileChange::Update(previous),
            None => FileChange::New,
        },
        game_sha256: None,
        evidence: evidence.into(),
    };
    let into = (place.cheat_root.as_path(), place.folder.as_str());
    write_staged(staged, into, data_dir, (&run_id, now.as_secs()), idle)?;
    Ok(run_id)
}

/// What happened to one cheat file that was there already.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileAddition {
    pub destination: PathBuf,
    pub added: Vec<String>,
    pub already_there: Vec<String>,
    /// Left out: the file has a different cheat of that name.
    pub name_taken: Vec<String>,
    /// The cheats that were in the file, all kept.
    pub kept: usize,
    /// The run its Undo needs; `None` when nothing had to be written.
    pub run_id: Option<String>,
    /// Why this file was left exactly as it was.
    pub refused: Option<String>,
}

impl FileAddition {
    fn new(destination: PathBuf) -> Self {
        Self {
            destination,
            added: Vec::new(),
            already_there: Vec::new(),
            name_taken: Vec::new(),
            kept: 0,
            run_id: None,
            refused: None,
        }
    }

    fn done(mut self, work: Result<(AddPlan, Option<String>), String>) -> Self {
        match work {
            Ok((ready, run)) => {
                self.added = ready.added;
                self.already_there = ready.there;
                self.name_taken = ready.clash;
                self.kept = ready.kept;
                self.run_id = run;
            }
            Err(why) => self.refused = Some(why),
        }
        self
    }
}

/// Where the records go, and whether RetroArch is closed.
pub type Write<'a> = (&'a Path, &'a dyn Fn(&Path) -> Result<(), String>);

/// For a catalogue install for one core: each surely matched game that `file_of`
/// knows (the game's file, only when this core plays it) gets its cheats in the
/// file RetroArch reads for it, beside the player's own. Only looks without
/// `write`.
pub fn add_for_core(
    entries: &[CheatAvailabilityEntry],
    file_of: &dyn Fn(i64) -> Option<PathBuf>,
    cheat_root: &Path,
    core_name: &str,
    write: Option<Write>,
) -> Vec<FileAddition> {
    let mut out = Vec::new();
    for entry in entries.iter().filter(|entry| entry.staging_candidate) {
        let [game] = entry.game_match.candidates.as_slice() else {
            continue;
        };
        let Some(file) = file_of(game.archive_id) else {
            continue;
        };
        let request = CheatDestinationRequest {
            profile_cheat_root: cheat_root.to_path_buf(),
            retroarch_core: None,
            retroarch_core_required: false,
            platform: game.platform.clone(),
            content_basename: (file.file_stem())
                .and_then(OsStr::to_str)
                .map(str::to_string),
            playlist_name: None,
            catalogue_name: entry.game.source_game_name.clone(),
        };
        let place = match place_for(&request, core_name) {
            Ok(place) => place,
            Err(why) => {
                out.push(FileAddition::new(file).done(Err(why)));
                continue;
            }
        };
        let work = || {
            let cheats =
                catalogue_cheats(&entry.game, entry.staging_plan.source_file_hash.as_deref())?;
            let ready = plan(&cheats, &place)?;
            let run = match write {
                Some((data_dir, idle)) if !ready.added.is_empty() => {
                    Some(apply(&ready, "cheat catalogue", data_dir, idle)?)
                }
                _ => None,
            };
            Ok((ready, run))
        };
        out.push(FileAddition::new(place.path()).done(work()));
    }
    out
}

/// For a catalogue install: every matched game whose cheat file is there with
/// other content gets the catalogue's cheats added to it. Each file is its own
/// change with its own backup and Undo; one that is refused stops no other.
pub fn add_to_existing(
    entries: &[CheatAvailabilityEntry],
    cheat_root: &Path,
    data_dir: &Path,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Vec<FileAddition> {
    let root = std::path::absolute(cheat_root).unwrap_or_else(|_| cheat_root.to_path_buf());
    let mut out: Vec<FileAddition> = Vec::new();
    for entry in entries {
        let staging = &entry.staging_plan;
        if staging.planned_action != CheatStagingAction::ReplaceDifferent {
            continue;
        }
        let Some(path) = staging.proposed_destination_path.as_ref() else {
            continue;
        };
        let destination = std::path::absolute(&path.display).unwrap_or_default();
        let work = || -> Result<(AddPlan, Option<String>), String> {
            let place = (!path.lossy)
                .then(|| destination.strip_prefix(&root).ok())
                .flatten()
                .and_then(|below| place_of(&root, below))
                .ok_or("its place in RetroArch's cheat folder is not certain")?;
            let source = catalogue_cheats(&entry.game, staging.source_file_hash.as_deref())?;
            let ready = plan(&source, &place)?;
            let run = if ready.added.is_empty() {
                None
            } else {
                Some(apply(&ready, "cheat catalogue", data_dir, idle)?)
            };
            Ok((ready, run))
        };
        let work = work();
        out.push(FileAddition::new(destination).done(work));
    }
    out
}

/// The catalogue's cheats for one game, only while it is what was previewed.
fn catalogue_cheats(
    game: &CheatGameRecord,
    previewed: Option<&str>,
) -> Result<Vec<ChtInstallEntry>, String> {
    let bytes = match game.format {
        CheatCatalogueFormat::RetroarchChtDirectory => {
            read_cht(Path::new(&game.source_file_path.display)).map_err(|e| e.to_string())?
        }
        CheatCatalogueFormat::JsonManifest => {
            render_installable_cheat_document(game).ok_or("it lists no cheat with a code")?
        }
    };
    if Some(sha_hex(&bytes).as_str()) != previewed {
        return Err("the catalogue changed since it was looked at".into());
    }
    let read = read_certain(&bytes).map_err(|why| format!("the catalogue's file: {why}"))?;
    Ok((read.entries.iter().filter(|e| e.is_selectable()))
        .map(to_add)
        .collect())
}

/// Cheats an earlier EmuWiz replaced, or put where RetroArch does not look,
/// that are not in the file RetroArch reads now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LostCheats {
    /// The file RetroArch reads.
    pub place: ChtPlace,
    /// When they were replaced or misplaced (Unix time).
    pub at: u64,
    /// Where they are now: EmuWiz's untouched copy of the file from before, or
    /// the file in the wrong folder.
    pub backup: PathBuf,
    /// In the wrong folder, rather than replaced.
    pub misplaced: bool,
    pub cheats: Vec<ChtInstallEntry>,
    /// What the file RetroArch reads has now; shown beside `cheats`.
    pub now: Vec<ChtInstallEntry>,
}

/// Every recoverable loss, newest first, and what could not be checked. Reads
/// only EmuWiz's records and backups and the cheat files they name. The player
/// may have removed a cheat on purpose, so this is only ever offered.
///
/// `own_folder` gives, for a cheat folder and a folder in it named after a
/// core's file, the folder that core really reads; `None` when it is no such
/// folder or the core cannot say.
pub fn lost_cheats(
    data_dir: &Path,
    own_folder: &dyn Fn(&Path, &str) -> Option<String>,
) -> (Vec<LostCheats>, Vec<String>) {
    let (mut found, mut notes) = (Vec::<LostCheats>::new(), Vec::new());
    // `backup`: what was replaced, or `None` for the written file itself.
    let mut look = |root: &Path, below: &Path, at: u64, backup: Option<(&Path, Option<&str>)>| {
        let Some(mut place) = place_of(root, below) else {
            return;
        };
        let written = place.path();
        let moved = own_folder(root, &place.folder).filter(|own| *own != place.folder);
        let misplaced = backup.is_none();
        if misplaced && moved.is_none() {
            return;
        }
        if let Some(own) = moved {
            place.folder = own;
        }
        let from = backup.map_or(written.as_path(), |(path, _)| path);
        if (found.iter()).any(|lost| lost.backup == from && lost.place == place) {
            return;
        }
        let bad = format!(
            "The earlier cheats for {} could not be checked: ",
            place.file_name
        );
        let bytes = match backup {
            Some((path, hash)) => read_known(path, hash),
            // Gone, or never there: nothing to offer.
            None if !from.exists() => return,
            None => read_cht(from).ok(),
        };
        let Some(bytes) = bytes else {
            notes.push(if misplaced {
                format!("{bad}{} could not be read.", from.display())
            } else {
                format!("{bad}the backup is missing or was altered.")
            });
            return;
        };
        let before = match read_certain(&bytes) {
            Ok(before) => before,
            Err(why) => {
                notes.push(format!("{bad}{why}. The file is {}.", from.display()));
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
            .map(to_add)
            .collect();
        if !cheats.is_empty() {
            found.push(LostCheats {
                place,
                at,
                backup: from.to_path_buf(),
                misplaced,
                cheats,
                now: now.iter().map(to_add).collect(),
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
            let replaced = entry.outcome == SharedApplyOutcome::ReplacedExisting;
            if !replaced && entry.outcome != SharedApplyOutcome::InstalledNew {
                continue;
            }
            let (Ok(root), Ok(below)) = (
                journal.destination_root.to_path_buf(),
                entry.plan_entry.destination_relative_path.to_path_buf(),
            ) else {
                continue;
            };
            let at = journal.timestamp_unix_seconds;
            look(&root, &below, at, None);
            if replaced
                && let Some(Ok(backup)) = entry.backup_path.as_ref().map(|b| b.to_path_buf())
            {
                let known = (backup.as_path(), entry.backup_digest.as_deref());
                look(&root, &below, at, Some(known));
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
            let replaced = entry.original_outcome == CheatInstallOutcome::ReplacedWithBackup;
            if !(replaced || entry.original_outcome == CheatInstallOutcome::InstalledNew)
                || !entry.applied
            {
                continue;
            }
            let Some(Ok(below)) = (entry.destination_path.as_ref())
                .filter(|to| !to.lossy)
                .map(|to| Path::new(&to.display).strip_prefix(root))
            else {
                continue;
            };
            let at = run.started_at_unix_seconds;
            look(root, below, at, None);
            if replaced && let Some(backup) = entry.backup_path.as_ref().filter(|p| !p.lossy) {
                let backup = Path::new(&backup.display);
                let known = (backup, entry.previous_hash.as_deref());
                look(root, below, at, Some(known));
            }
        }
    }
    found.sort_by_key(|lost| std::cmp::Reverse(lost.at));
    (found, notes)
}

/// A cheat's name with whether it is on, so that nobody is surprised by one
/// that comes back switched on.
pub fn named(cheat: &ChtInstallEntry) -> String {
    let state = if cheat.enabled { "on" } else { "off" };
    format!("{} ({state})", cheat.description)
}

const CHANGED: &str =
    "This game's cheat file has changed since it was shown. Look at it again, then choose.";

/// Every cheat of a game's file, each with its number there.
pub type Numbered = Vec<(u32, ChtInstallEntry)>;

fn read_now(place: &ChtPlace) -> Result<(Numbered, Vec<u8>), String> {
    let path = place.path();
    if !path.exists() {
        return Ok(Default::default());
    }
    let bytes = read_cht(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let read = read_certain(&bytes).map_err(|why| format!("{}: {why}", path.display()))?;
    let cheats = read.entries.iter().map(|e| (e.index, to_add(e))).collect();
    Ok((cheats, bytes))
}

/// The cheats RetroArch has for the game of `place`, on and off.
pub fn cheats_of(place: &ChtPlace) -> Result<Numbered, String> {
    read_now(place).map(|(cheats, _)| cheats)
}

/// Switches the cheat numbered `index` on or off, only while the file has what
/// was `shown`, and returns the run its Undo needs.
pub fn switch(
    place: &ChtPlace,
    shown: &Numbered,
    index: u32,
    on: bool,
    data_dir: &Path,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    let (now, bytes) = read_now(place)?;
    if now != *shown {
        return Err(CHANGED.into());
    }
    let text = super::native_undo::with_switch(&bytes, index, on)?;
    let evidence = format!("switched {}", if on { "on" } else { "off" });
    let previous = Some(sha_hex(&bytes));
    write(place, &text, previous, 1, &evidence, data_dir, idle)
}

/// Adds `lost` to the file RetroArch reads, only while that file has what was
/// shown beside it. Returns what was done and the run its Undo needs.
pub fn bring_back(
    lost: &LostCheats,
    data_dir: &Path,
    idle: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(AddPlan, String), String> {
    let (now, _) = read_now(&lost.place)?;
    if !now.iter().map(|(_, cheat)| cheat).eq(&lost.now) {
        return Err(CHANGED.into());
    }
    let ready = plan(&lost.cheats, &lost.place)?;
    let run = apply(&ready, "recovered cheats", data_dir, idle)?;
    Ok((ready, run))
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
