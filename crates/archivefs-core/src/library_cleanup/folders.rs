//! Clean up empty and moved folders: one list of the folders whose library
//! records are out of date, and of the folders on disk with nothing in them,
//! for the person to clean up together with one confirmation and one Undo.
//!
//! What a row is:
//! * **Removed from settings**: a folder no longer in the library's settings
//!   whose records are still listed.
//! * **Gone**: a folder of the library that is no longer on storage that is
//!   connected (moved or deleted); **games missing**: a folder still there
//!   with some of its games gone.
//! * **Not connected** or **not fully scanned**: shown, never eligible; a
//!   record is never removed because its drive is away.
//! * **Empty on disk**: a folder with no file of any kind in it
//!   ([`crate::repair::empty_folders`]), ticked separately.
//!
//! What cleaning up a row does, per record:
//! * **Combined** when its move is proven (EmuWiz's own rename history or the
//!   same stored checksum, exactly one current record, and that record first
//!   seen no earlier than the old one was last seen: a copy that existed
//!   beside it is a separate copy, not a move). Combining carries what the old
//!   record holds to the current one ([`crate::database::combine_records`]).
//! * **Retired** otherwise, when Forget's rules allow it: the storage is
//!   there and the file is not, or the folder was removed from the settings,
//!   and the record holds nothing kept (identity, metadata, collection). A
//!   possible match by name and size is named in the confirmation, and nothing
//!   of the record is copied to it. Forget's receipt keeps every row.
//! * **Kept**, with the reason, in every other case.
//!
//! Records only: no game file is ever touched. An empty folder is removed
//! with `rmdir`, which the system refuses for a folder that holds anything.
//!
//! One clean-up is one receipt beside the library database. It is written
//! before the first part starts and records each part as it completes, so a
//! clean-up that stops half-way shows as partly done and its Undo reverses
//! exactly what was done: empty folders made again, retired records put
//! back, combined records separated, in that order.
//!
//! Every function here is for a worker thread.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use super::empty_records::{Candidate, EmptyRecords};
use super::kept_reasons::KeptReasons;
use crate::bounded_paths::PathGate;
use crate::catalogue_health::{MissingClassification, RelatedRows};
use crate::database::combine_records::CombinePair as Pair;
use crate::repair::empty_folders::{self, EmptyFolder};
use crate::{ArchiveFsError, Database, Result};

/// Where the list looks and where Undo records go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    /// The library folders in the settings.
    pub library_roots: Vec<PathBuf>,
    /// Folders where saves and emulators are kept: never looked into for
    /// empty folders.
    pub protected: Vec<PathBuf>,
    /// The rename journal folder; empty-folder removals are recorded beside
    /// it and wait while a rename runs.
    pub journal_dir: PathBuf,
}

impl Places {
    /// The places of this computer's library.
    pub fn live() -> std::result::Result<Self, String> {
        use crate::dat::rom_organisation::game_rename::RetroArchSaveLocations;
        let journal_dir = crate::dat::rename_apply::journal::default_rename_transaction_dir()
            .map_err(|error| error.to_string())?;
        let library_roots = crate::recovery::storage::library_folders()?;
        let mut protected = RetroArchSaveLocations::discover().directories;
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            protected.extend([".var/app", ".config", ".local/share"].map(|name| home.join(name)));
        }
        Ok(Self {
            library_roots,
            protected,
            journal_dir,
        })
    }
}

/// What a folder row is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderKind {
    RemovedFromSettings,
    /// The folder is not on its storage, which is connected.
    Gone,
    /// The folder is there; some of its games are not.
    GamesMissing,
    /// Its storage is not connected or not confirmed: why.
    NotConnected(String),
    /// Its drive did not answer in time: nothing is known yet.
    DriveBusy,
    ScanIncomplete,
    EmptyOnDisk,
}

impl FolderKind {
    pub fn words(&self) -> String {
        match self {
            Self::RemovedFromSettings => "taken out of your settings".into(),
            Self::Gone => "no longer on its drive".into(),
            Self::GamesMissing => "some games are no longer in it".into(),
            Self::NotConnected(why) => format!("storage not connected: {why}"),
            Self::DriveBusy => "its drive is busy: not checked yet".into(),
            Self::ScanIncomplete => "not fully scanned yet".into(),
            Self::EmptyOnDisk => "empty folder on disk".into(),
        }
    }
}

/// A record a clean-up of its folder leaves alone, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptRecord {
    pub path: PathBuf,
    pub why: String,
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRow {
    /// Stable for the same folder between looks: what a selection names.
    pub key: String,
    pub folder: PathBuf,
    pub kind: FolderKind,
    /// Where most of its moved games are now, when the records say so.
    pub moved_to: Option<PathBuf>,
    /// Out-of-date records of this folder.
    pub records: usize,
    /// Of `records`: games the library has now, listed here only because
    /// their storage gave no clear answer just now. No old records.
    pub current: usize,
    /// Rows that go into the receipt with the retired records.
    pub retired_with_them: RelatedRows,
    pub kept: Vec<KeptRecord>,
    /// Retired records with a possible, unproven match elsewhere.
    pub retired_possible_moves: usize,
    /// Of those, records with several equally good matches (unclear).
    pub retired_unclear: usize,
    /// Retired records from a folder whose games left all at once from a
    /// connected drive: choosing the folder confirms they are gone.
    pub retired_whole_folder_loss: usize,
    /// `None` when it can be cleaned up; otherwise why not.
    pub why_not: Option<String>,
    /// Directly in a library folder (empty folders): perhaps a system folder
    /// waiting for its first game, so not chosen beforehand.
    pub top_level: bool,
    combine: Vec<Pair>,
    retire: Vec<i64>,
    /// Of `retire`: records with a possible match elsewhere, or lost with
    /// their whole folder. Only a person who looked at the folder retires them.
    review: BTreeSet<i64>,
    empty: Option<EmptyFolder>,
}

impl FolderRow {
    /// Records whose file is certainly gone, with no possible match anywhere.
    #[cfg(test)]
    fn certain(&self) -> impl Iterator<Item = i64> + '_ {
        let certain = |id: &i64| !self.review.contains(id);
        self.retire.iter().copied().filter(certain)
    }

    pub fn eligible(&self) -> bool {
        self.why_not.is_none()
    }
    /// Nothing in it needs a person's own look: only proven moves, or an
    /// empty folder games left. A folder with records to remove never is:
    /// nothing proves where those games went, and a record may be the only
    /// trace of one. Nor is an empty folder directly in a game folder.
    pub fn is_plain(&self) -> bool {
        self.eligible() && self.retire.is_empty() && !(self.is_empty_folder() && self.top_level)
    }
    /// Records combined with their current record.
    pub fn combine_count(&self) -> usize {
        self.combine.len()
    }
    /// Records retired.
    pub fn retire_count(&self) -> usize {
        self.retire.len()
    }
    pub fn is_empty_folder(&self) -> bool {
        self.empty.is_some()
    }
}

/// The list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderList {
    pub checked_at: String,
    pub rows: Vec<FolderRow>,
    /// What is known of the old records that are no proven move.
    pub kept: KeptReasons,
    /// Of those, the records that hold nothing, and why the others stay.
    pub empty_records: EmptyRecords,
    /// Of the old records, those whose contents several files here have:
    /// copies, not a move. They stay.
    pub copies: usize,
    /// Of the old records that are no proven move, those kept for what they
    /// are: something is on them, or they are the only trace of a game.
    pub preserved: usize,
    /// Moves only the checksums of an earlier RomM import show, with the old
    /// record's folder. Combined only with `use_romm`.
    pub(super) romm: Vec<(PathBuf, Pair)>,
    /// The person chose to combine those too. Off in every new list.
    pub use_romm: bool,
    /// Library folders that are not there now (their drive may be away).
    pub not_there: Vec<PathBuf>,
    /// Empty folders where a drive is mounted when it is connected (the
    /// system's mount list says so): never listed for removal.
    pub drive_places: Vec<PathBuf>,
    /// The look for empty folders was stopped before the end.
    pub stopped: bool,
    /// Folders the look for empty folders went through: only the folders
    /// games left ([`folder_list`]), or every library folder
    /// ([`folder_list_everywhere`]).
    pub looked_everywhere: bool,
    /// How many folders games left were looked in (the total progress
    /// counts towards, when not everywhere).
    pub folders_to_look_in: usize,
}

/// What cleaning up the chosen rows does.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderTotals {
    pub folders: usize,
    pub combine: usize,
    pub retire: usize,
    pub retired_possible_moves: usize,
    pub retired_unclear: usize,
    pub retired_whole_folder_loss: usize,
    pub kept: usize,
    pub empty_folders: usize,
    /// Identities, facts and metadata rows retired with the records (kept in
    /// the receipt). Always 0 today: records holding them are kept.
    pub retired_identities: usize,
}

impl FolderList {
    /// How many moves only RomM's checksums show ([`FolderList::use_romm`]).
    pub fn romm_moves(&self) -> usize {
        self.romm.len()
    }

    pub fn totals(&self, chosen: &BTreeSet<String>) -> FolderTotals {
        let mut totals = FolderTotals::default();
        for row in self
            .rows
            .iter()
            .filter(|row| row.eligible() && chosen.contains(&row.key))
        {
            totals.folders += 1;
            totals.combine += row.combine.len();
            totals.retire += row.retire.len();
            totals.retired_possible_moves += row.retired_possible_moves;
            totals.retired_unclear += row.retired_unclear;
            totals.retired_whole_folder_loss += row.retired_whole_folder_loss;
            totals.kept += row.kept.len();
            totals.empty_folders += usize::from(row.empty.is_some());
            totals.retired_identities += row.retired_with_them.dat_identities
                + row.retired_with_them.verified_identity_facts
                + row.retired_with_them.screenscraper_enrichments;
        }
        totals
    }
}

/// How many moves each kind of proof shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Proofs {
    /// The same stored checksum on both records.
    pub same_checksum: usize,
    /// EmuWiz's rename journals record the move, or this very file.
    pub renamed: usize,
    /// An earlier RomM import read the same contents at the old place.
    pub romm: usize,
}

/// What [`clean_up_everything`] does with a list, and what it leaves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EverythingTotals {
    /// Proven moves: the old record is combined with the current one.
    pub combine: usize,
    /// Of `combine`, what proves them.
    pub proofs: Proofs,
    /// Old records that hold nothing, of the folders chosen: retired.
    pub retire: usize,
    /// Empty folders games left (only when they are asked for).
    pub empty_folders: usize,
    /// Every other old record: left exactly as it is. It is the sum of
    /// `preserved`, `waiting`, `romm_waiting` and `uncertain`.
    pub stays: usize,
    /// Of `stays`: something is on the record, or it is the only trace of a
    /// game.
    pub preserved: usize,
    /// Of `stays`: holds nothing, but its folder was not chosen.
    pub waiting: usize,
    /// Of `stays`: RomM's checksums show where the game is now, and the person
    /// did not choose to use them.
    pub romm_waiting: usize,
    /// Of `stays`: it is not certain enough what became of it.
    pub uncertain: usize,
    /// Of `stays`: the contents are here more than once, as copies.
    pub copies: usize,
    /// Of `stays`: records on storage that is not connected or not confirmed.
    pub not_connected: usize,
    /// Of `stays`: records on a drive that did not answer in time.
    pub drive_busy: usize,
    /// What is known of the old records that are no proven move.
    pub kept: KeptReasons,
}

impl EverythingTotals {
    pub fn records(&self) -> usize {
        self.combine + self.retire
    }
    pub fn nothing_to_do(&self) -> bool {
        self.records() + self.empty_folders == 0
    }
}

impl FolderList {
    /// What cleaning up everything does, with the empty old records of the
    /// folders in `old`.
    pub fn everything(&self, empty_folders: bool, old: &BTreeSet<PathBuf>) -> EverythingTotals {
        let mut totals = EverythingTotals {
            kept: self.kept,
            retire: self.empty_records.count_in(old),
            copies: self.copies,
            ..EverythingTotals::default()
        };
        if self.use_romm {
            totals.combine = self.romm.len();
            totals.proofs.romm = self.romm.len();
        } else {
            totals.romm_waiting = self.romm.len();
        }
        totals.stays = (self.kept.total() + totals.romm_waiting).saturating_sub(totals.retire);
        let offered: usize = self.empty_records.groups.iter().map(|g| g.count()).sum();
        totals.waiting = offered - totals.retire;
        totals.preserved = self.preserved;
        totals.uncertain = totals
            .stays
            .saturating_sub(totals.waiting + totals.preserved + totals.romm_waiting);
        for row in &self.rows {
            if matches!(row.kind, FolderKind::NotConnected(_)) {
                totals.not_connected += row.records - row.current;
            }
            if row.kind == FolderKind::DriveBusy {
                totals.drive_busy += row.records - row.current;
            }
            if !row.eligible() {
                continue;
            }
            for pair in &row.combine {
                use super::relocation::Basis;
                totals.combine += 1;
                match pair.basis {
                    Basis::SameChecksum => totals.proofs.same_checksum += 1,
                    Basis::SameContentsByRomm => totals.proofs.romm += 1,
                    _ => totals.proofs.renamed += 1,
                }
            }
            totals.empty_folders += usize::from(empty_folders && left_empty(row));
        }
        totals
    }
}

/// An empty folder that is not perhaps a system's folder waiting for a game.
fn left_empty(row: &FolderRow) -> bool {
    row.empty.is_some() && !row.top_level
}

/// Looks at the library's records and, for empty folders, only in the
/// folders games left (that are still there): where reorganising leaves
/// empty folders behind. Quick on any library; changes nothing.
pub fn folder_list(
    db: &Database,
    gate: &PathGate,
    places: &Places,
    cancel: &AtomicBool,
    progress: &dyn Fn(super::CleanupProgress),
) -> Result<FolderList> {
    folder_list_with(db, gate, places, false, cancel, progress)
}

/// [`folder_list`], looking through every library folder for empty folders
/// (slow on large drives: every folder is read).
pub fn folder_list_everywhere(
    db: &Database,
    gate: &PathGate,
    places: &Places,
    cancel: &AtomicBool,
    progress: &dyn Fn(super::CleanupProgress),
) -> Result<FolderList> {
    folder_list_with(db, gate, places, true, cancel, progress)
}

/// The folders games left that are still folders on disk, and the folders
/// around them up to the game folder they are in: emptying a system's game
/// folders can leave the system's folder empty too. A folder that still
/// holds a game is answered from its own list of names, so this stays quick.
fn folders_games_left(rows: &[FolderRow], library_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = BTreeSet::new();
    for row in rows
        .iter()
        .filter(|row| row.empty.is_none() && row.records > 0)
    {
        let Some(root) = library_roots
            .iter()
            .filter(|root| row.folder.starts_with(root) && row.folder != **root)
            .max_by_key(|root| root.components().count())
        else {
            continue;
        };
        let mut folder = row.folder.as_path();
        while folder != root.as_path() && folder.starts_with(root) {
            if fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir()) {
                out.insert(folder.to_path_buf());
            }
            match folder.parent() {
                Some(parent) => folder = parent,
                None => break,
            }
        }
    }
    out.into_iter().collect()
}

fn folder_list_with(
    db: &Database,
    gate: &PathGate,
    places: &Places,
    everywhere: bool,
    cancel: &AtomicBool,
    progress: &dyn Fn(super::CleanupProgress),
) -> Result<FolderList> {
    let started = std::time::Instant::now();
    let _once = crate::catalogue_supersession::read_journals_once();
    let follow = super::Follow::new(cancel, progress);
    let Records {
        mut rows,
        kept,
        empty_records,
        copies,
        preserved,
        romm,
        plan: _,
    } = record_rows(db, gate, places, true, &follow)?;
    let records_took = started.elapsed();
    log::info!("folder clean-up records: {}", follow.times());
    let progress = &|done| {
        progress(super::CleanupProgress {
            done,
            total: 0,
            step: "Looking for empty folders",
        });
    };
    let candidates = if everywhere {
        Vec::new()
    } else {
        folders_games_left(&rows, &places.library_roots)
    };
    let found = if everywhere {
        empty_folders::find(&places.library_roots, &places.protected, cancel, progress)
    } else {
        empty_folders::find_within(
            &candidates,
            &places.library_roots,
            &places.protected,
            cancel,
            progress,
        )
    };
    let not_there = found
        .kept
        .iter()
        .filter(|(_, why)| *why == empty_folders::KeptBecause::NotThere)
        .map(|(path, _)| path.clone())
        .collect();
    let drive_places = found
        .kept
        .iter()
        .filter(|(_, why)| *why == empty_folders::KeptBecause::MountPoint)
        .map(|(path, _)| path.clone())
        .collect();
    // Storage (and mounts remembered in the library's storage history) that
    // is away or not confirmed now: an empty folder there may be where a
    // drive is mounted when it is connected, so it is never offered.
    let findings = crate::catalogue_health::storage_findings_or_unconfirmed(db, gate);
    for folder in found.empty {
        let away = crate::catalogue_health::finding_at(&folder.path, &findings)
            .map(|(_, state)| state)
            .filter(|state| {
                !matches!(
                    state,
                    crate::catalogue_health::FolderState::FolderGone
                        | crate::catalogue_health::FolderState::FolderEmpty
                )
            });
        let holds_a_game_folder = places
            .library_roots
            .iter()
            .any(|root| root.starts_with(&folder.path));
        let (kind, why_not) = match away {
            Some(_) => (
                FolderKind::NotConnected("the drive it is on is not confirmed now".into()),
                Some(
                    "its storage is not connected or not confirmed; a drive may be mounted here"
                        .to_string(),
                ),
            ),
            None if holds_a_game_folder => (
                FolderKind::EmptyOnDisk,
                Some("it is one of your game folders, or holds one".to_string()),
            ),
            None => (FolderKind::EmptyOnDisk, None),
        };
        rows.push(FolderRow {
            key: format!("empty:{}", hex(folder.path.as_os_str().as_bytes())),
            folder: folder.path.clone(),
            kind,
            moved_to: None,
            records: 0,
            current: 0,
            retired_with_them: RelatedRows::default(),
            kept: Vec::new(),
            retired_possible_moves: 0,
            retired_unclear: 0,
            retired_whole_folder_loss: 0,
            why_not,
            top_level: folder.top_level,
            combine: Vec::new(),
            retire: Vec::new(),
            review: BTreeSet::new(),
            empty: Some(folder),
        });
    }
    Ok(FolderList {
        checked_at: crate::database::now_utc_string(),
        rows,
        kept,
        empty_records,
        copies,
        preserved,
        romm,
        use_romm: false,
        not_there,
        drive_places,
        stopped: found.stopped,
        looked_everywhere: everywhere,
        folders_to_look_in: candidates.len(),
    })
    .inspect(|_| {
        log::info!(
            "folder clean-up list: records {} ms, empty-folder look {} ms ({} folders games left, everywhere {everywhere})",
            records_took.as_millis(),
            (started.elapsed() - records_took).as_millis(),
            candidates.len()
        )
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The proven moves that are combined: from Library cleanup's own proven
/// pairs (same stored checksum, or EmuWiz's rename history), less any whose
/// current record was already listed while the old one was still seen.
/// A copy that existed beside the old file is a separate copy whose twin was
/// deleted, not a move: seen present in one scan with it, or first seen
/// before the old one was last seen. Unknown dates count as a copy.
pub(super) fn separate_copy(db: &Database, old: i64, twin: i64) -> Result<bool> {
    let (Some((_, _, old_last)), Some((_, new_first, _))) = (
        db.record_place_and_seen(old)?,
        db.record_place_and_seen(twin)?,
    ) else {
        return Ok(true);
    };
    Ok(new_first < old_last || db.seen_present_in_one_scan(old, twin)?)
}

fn proven_pairs(db: &Database, looked: &super::Classified) -> Result<Vec<Pair>> {
    let mut kept = Vec::new();
    for found in looked.clear.iter().filter(|found| found.basis.is_proof()) {
        if !separate_copy(db, found.old, found.twin)? {
            kept.push(super::pair_of(found));
        }
    }
    kept.sort_by_key(|pair| (pair.old, pair.twin));
    Ok(kept)
}

/// The record rows: Forget's classification of every record, with the
/// chosen-retirement rule, grouped by folder. Without `offer_empty` the old
/// records with nothing on them are not sorted, and none is offered.
/// `preserved` then counts only the marked records: never show it from such a
/// look.
fn record_rows(
    db: &Database,
    gate: &PathGate,
    places: &Places,
    offer_empty: bool,
    follow: &super::Follow,
) -> Result<Records> {
    let looked = super::classified(db, gate, None, true, None, follow)?;
    let combine = proven_pairs(db, &looked)?;
    let combined: HashMap<i64, Pair> = combine.iter().map(|pair| (pair.old, *pair)).collect();
    let all = db.all_record_ids()?;
    let plan = db.preview_retire_chosen_records_told(
        &places.library_roots,
        &all,
        &mut |step, done, total| follow.at(step, done, total),
    )?;
    follow.at("Putting the folders together", 0, 0)?;
    // Sources: path, and whether removed from the settings.
    let sources = db.source_folder_places()?;
    // Where possible moves point, for "moved to".
    let mut unclear: HashSet<i64> = HashSet::new();
    // Graded once, by Forget's plan above (the same records it classified).
    let successors = plan
        .successors
        .iter()
        .filter(|(_, found)| found.grade.protects())
        .filter_map(|(id, found)| {
            let to = found
                .candidates
                .first()
                .and_then(|c| plan.successor_places.get(c))?;
            unclear.extend(
                (found.grade == crate::catalogue_supersession::SuccessorGrade::Ambiguous)
                    .then_some(*id),
            );
            Some((*id, to.parent().map(Path::to_path_buf).unwrap_or_default()))
        })
        .collect::<HashMap<i64, PathBuf>>();
    // Folders whose games left all at once from a connected drive (choosing
    // them confirms the loss in the plan above).
    let whole_folder_losses: Vec<&Path> = plan
        .unconfirmed_losses
        .iter()
        .filter(|loss| !loss.maybe_not_connected())
        .map(|loss| loss.folder.as_path())
        .collect();
    // A library folder whose drive gave no answer covers every folder in it.
    let busy: Vec<&Path> = plan
        .unconfirmed_losses
        .iter()
        .filter(|loss| loss.place == crate::database::LossPlace::NotAnswered)
        .map(|loss| loss.folder.as_path())
        .collect();
    let mut twin_paths: HashMap<i64, PathBuf> = HashMap::new();
    for pair in &combine {
        if let Some((path, _, _)) = db.record_place_and_seen(pair.twin)? {
            twin_paths.insert(pair.old, path);
        }
    }
    let removable: HashSet<i64> = plan.removable().map(|e| e.archive_id).collect();

    #[derive(Default)]
    struct Group {
        folder: PathBuf,
        removed: bool,
        records: usize,
        current: usize,
        combine: Vec<Pair>,
        romm: Vec<Pair>,
        retire: Vec<i64>,
        review: BTreeSet<i64>,
        retired_possible_moves: usize,
        retired_unclear: usize,
        retired_whole_folder_loss: usize,
        retired_with_them: RelatedRows,
        kept: Vec<KeptRecord>,
        unavailable: Option<String>,
        incomplete: bool,
        drive_unrecorded: bool,
        to: BTreeMap<PathBuf, usize>,
    }
    let mut groups: BTreeMap<(i64, PathBuf), Group> = BTreeMap::new();
    for entry in &plan.entries {
        let (root, removed) = sources
            .get(&entry.source_folder_id)
            .cloned()
            .unwrap_or_else(|| (entry.source_path.clone(), true));
        let folder = if removed {
            root
        } else {
            entry
                .absolute_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or(root)
        };
        let group = groups
            .entry((entry.source_folder_id, folder.clone()))
            .or_insert_with(|| Group {
                folder,
                removed,
                ..Group::default()
            });
        group.records += 1;
        group.current += usize::from(!removed && entry.historical_missing_at.is_none());
        if let Some(pair) = combined.get(&entry.archive_id) {
            if pair.basis == super::relocation::Basis::SameContentsByRomm {
                group.romm.push(*pair);
            } else {
                group.combine.push(*pair);
            }
            if let Some(to) = twin_paths.get(&entry.archive_id).and_then(|p| p.parent()) {
                *group.to.entry(to.to_path_buf()).or_default() += 1;
            }
            continue;
        }
        if let Some(to) = successors.get(&entry.archive_id) {
            *group.to.entry(to.clone()).or_default() += 1;
        }
        match entry.classification {
            MissingClassification::SourceUnavailable => {
                group
                    .unavailable
                    .get_or_insert_with(|| entry.reason.clone());
                group.kept.push(KeptRecord {
                    path: entry.absolute_path.clone(),
                    why: entry.reason.clone(),
                });
            }
            MissingClassification::ScanIncomplete => {
                group.incomplete = true;
                group.kept.push(KeptRecord {
                    path: entry.absolute_path.clone(),
                    why: entry.reason.clone(),
                });
            }
            // Said in the old records' own list, where a person ticks it.
            _ if entry.drive_unrecorded && removable.contains(&entry.archive_id) => {
                group.drive_unrecorded = true;
                group.kept.push(KeptRecord {
                    path: entry.absolute_path.clone(),
                    why: "EmuWiz did not record which drive this folder was on".into(),
                });
            }
            class
                if removable.contains(&entry.archive_id)
                    && class != MissingClassification::SubsumedBySet =>
            {
                group.retire.push(entry.archive_id);
                // Taking a folder out of the settings says nothing about its
                // games: the person looks at the folder first.
                if group.removed {
                    group.review.insert(entry.archive_id);
                }
                if successors.contains_key(&entry.archive_id) {
                    group.retired_possible_moves += 1;
                    group.review.insert(entry.archive_id);
                }
                if unclear.contains(&entry.archive_id) {
                    group.retired_unclear += 1;
                    group.review.insert(entry.archive_id);
                }
                if whole_folder_losses
                    .iter()
                    .any(|folder| entry.absolute_path.starts_with(folder))
                {
                    group.retired_whole_folder_loss += 1;
                    group.review.insert(entry.archive_id);
                }
                let r = &mut group.retired_with_them;
                r.platform_assignments += entry.removes.platform_assignments;
                r.scan_observations += entry.removes.scan_observations;
                r.dat_identities += entry.removes.dat_identities;
                r.verified_identity_facts += entry.removes.verified_identity_facts;
                r.screenscraper_enrichments += entry.removes.screenscraper_enrichments;
            }
            _ => group.kept.push(KeptRecord {
                path: entry.absolute_path.clone(),
                why: entry.reason.clone(),
            }),
        }
    }
    let (mut rows, mut romm) = (Vec::new(), Vec::new());
    for ((source, _), group) in groups {
        // By the same rule as the row: storage that is away shows nothing.
        if group.unavailable.is_none() && !group.incomplete {
            romm.extend(group.romm.iter().map(|pair| (group.folder.clone(), *pair)));
        }
        if group.combine.is_empty() && group.retire.is_empty() && group.unavailable.is_none() {
            // Nothing out of date that a clean-up could change, and nothing
            // away: a folder of kept records only is Missing review's work.
            if !group.removed && !group.incomplete {
                continue;
            }
        }
        let kind = if group.unavailable.is_some()
            && busy.iter().any(|folder| group.folder.starts_with(folder))
        {
            FolderKind::DriveBusy
        } else if let Some(why) = &group.unavailable {
            FolderKind::NotConnected(why.clone())
        } else if group.incomplete {
            FolderKind::ScanIncomplete
        } else if group.removed {
            FolderKind::RemovedFromSettings
        } else if matches!(
            fs::symlink_metadata(&group.folder),
            Err(ref error) if error.kind() == std::io::ErrorKind::NotFound
        ) {
            FolderKind::Gone
        } else {
            FolderKind::GamesMissing
        };
        let why_not = match &kind {
            FolderKind::NotConnected(_) => Some(
                "its storage is not connected or not confirmed: connect it and scan again".into(),
            ),
            FolderKind::DriveBusy => {
                Some("its drive did not answer in time: look again in a moment".into())
            }
            FolderKind::ScanIncomplete => {
                Some("it has not been fully scanned: scan it again first".into())
            }
            _ if group.combine.is_empty() && group.retire.is_empty() && group.drive_unrecorded => {
                Some(
                    "EmuWiz did not record which drive it was on: see Old records, where you can \
                     say that no drive is missing"
                        .into(),
                )
            }
            _ if group.combine.is_empty() && group.retire.is_empty() => {
                Some("nothing in it can be cleaned up; its records are kept".into())
            }
            _ => None,
        };
        let moved_to = main_destination(&group.to);
        rows.push(FolderRow {
            key: format!(
                "records:{source}:{}",
                hex(group.folder.as_os_str().as_bytes())
            ),
            folder: group.folder,
            kind,
            moved_to,
            records: group.records,
            current: group.current,
            retired_with_them: group.retired_with_them,
            kept: group.kept,
            retired_possible_moves: group.retired_possible_moves,
            retired_unclear: group.retired_unclear,
            retired_whole_folder_loss: group.retired_whole_folder_loss,
            why_not,
            top_level: false,
            combine: group.combine,
            retire: group.retire,
            review: group.review,
            empty: None,
        });
    }
    let settled: HashSet<i64> = rows
        .iter()
        .filter(|row| row.eligible())
        .flat_map(|row| row.combine.iter().map(|pair| pair.old))
        .chain(romm.iter().map(|(_, pair): &(PathBuf, Pair)| pair.old))
        .collect();
    let kept = super::kept_reasons::count(db, &looked.rows, &looked.active, &settled)?;
    // What is gone is offered when it holds nothing and is not the only
    // trace of a game, whatever else is known of it.
    let gone: HashSet<i64> = rows
        .iter()
        .filter(|row| row.eligible())
        .flat_map(|row| row.retire.iter().copied())
        .collect();
    let candidates = plan
        .entries
        .iter()
        .filter(|_| offer_empty)
        .filter(|entry| !looked.copies.contains(&entry.archive_id))
        .filter(|entry| {
            gone.contains(&entry.archive_id)
                || (entry.drive_unrecorded
                    && removable.contains(&entry.archive_id)
                    && !combined.contains_key(&entry.archive_id))
        })
        .map(|entry| {
            let place = sources.get(&entry.source_folder_id);
            Candidate {
                id: entry.archive_id,
                source: entry.source_folder_id,
                root: place.map_or_else(|| entry.source_path.clone(), |(root, _)| root.clone()),
                removed: place.is_none_or(|(_, removed)| *removed),
                scan_title: crate::database::forget_missing::title_from_scan(
                    &entry.display_name,
                    &entry.absolute_path,
                ),
                path: entry.absolute_path.clone(),
            }
        })
        .collect();
    if offer_empty {
        follow.at("Looking for old records with nothing on them", 0, 0)?;
    }
    let marked = db.records_with_marks()?;
    let (mut empty_records, mut held) =
        super::empty_records::sort(db, gate, &looked.rows, &looked.active, &marked, candidates)?;
    held.extend(marked);
    let preserved = looked
        .rows
        .iter()
        .filter(|row| row.is_old(&looked.active) && !settled.contains(&row.id))
        .filter(|row| held.contains(&row.id))
        .count();
    empty_records.not_judged =
        super::empty_records::not_judged(plan.entries.iter().filter_map(|entry| {
            let (root, removed) = sources.get(&entry.source_folder_id)?;
            entry
                .not_judged
                .filter(|_| *removed)
                .map(|state| (root.clone(), state))
        }));
    Ok(Records {
        rows,
        kept,
        empty_records,
        copies: looked.copies.len(),
        preserved,
        romm,
        plan,
    })
}

/// What [`record_rows`] finds.
struct Records {
    rows: Vec<FolderRow>,
    kept: KeptReasons,
    empty_records: EmptyRecords,
    copies: usize,
    preserved: usize,
    romm: Vec<(PathBuf, Pair)>,
    /// What retiring every one of the records would do.
    plan: crate::catalogue_health::ForgetMissingPlan,
}

/// The one folder most of a folder's records seem to have moved to: named
/// only when it holds more than half of them, never the largest of many
/// (a whole old library root spread over every system folder).
pub(crate) fn main_destination(to: &BTreeMap<PathBuf, usize>) -> Option<PathBuf> {
    let total: usize = to.values().sum();
    let (folder, count) = to.iter().max_by_key(|(_, count)| **count)?;
    (count * 2 > total).then(|| folder.clone())
}

// ------------------------------------------------------------------ receipt

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PartState {
    Planned,
    Done,
    /// Stopped part-way: what was done is in its own receipt.
    Partly,
    Undone,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Receipt {
    version: u32,
    id: String,
    created_at: String,
    database_path: PathBuf,
    backup: Option<PathBuf>,
    folders: Vec<PathBuf>,
    combine: Option<(PartState, Option<PathBuf>, usize)>,
    /// State, Forget's receipt, the token it is named by, count.
    retire: Option<(PartState, Option<PathBuf>, String, usize)>,
    /// State, the removal's id, folders removed.
    empty: Option<(PartState, String, usize)>,
    #[serde(default)]
    stopped: Option<String>,
    /// Run by EmuWiz after a scan (proven moves only), not by the person.
    #[serde(default)]
    automatic: bool,
    /// Clean Up Everything, not folders the person ticked.
    #[serde(default)]
    everything: bool,
    /// Files of ScummVM games joined with their game, by EmuWiz after a scan.
    #[serde(default)]
    scummvm_parts: bool,
    undone: bool,
}

fn receipt_error(what: &str, error: impl std::fmt::Display) -> ArchiveFsError {
    ArchiveFsError::Database(format!("folder clean-up receipt: {what}: {error}"))
}

fn write_receipt(path: &Path, receipt: &Receipt) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(receipt).map_err(|e| receipt_error("encode", e))?;
    let tmp = path.with_extension("json.tmp");
    let mut file = fs::File::create(&tmp).map_err(|e| receipt_error("create", e))?;
    file.write_all(&bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| receipt_error("write", e))?;
    fs::rename(&tmp, path).map_err(|e| receipt_error("replace", e))?;
    if let Some(dir) = path.parent().and_then(|dir| fs::File::open(dir).ok()) {
        let _ = dir.sync_all();
    }
    Ok(())
}

fn read_receipt(path: &Path) -> Result<Receipt> {
    let bytes = fs::read(path).map_err(|e| receipt_error("read", e))?;
    serde_json::from_slice(&bytes).map_err(|e| receipt_error("parse", e))
}

const RECEIPT_MARK: &str = ".folder-cleanup-";

/// What a clean-up did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderCleanup {
    pub receipt: PathBuf,
    pub combined: usize,
    pub retired: usize,
    /// Old records left because their drive gave no clear answer.
    pub not_checked: usize,
    /// Records shown before that are not what they were then: left.
    pub changed: usize,
    pub folders_removed: usize,
    /// Empty folders left, each with why (something arrived, it changed).
    pub folders_left: Vec<(PathBuf, String)>,
    /// Why it stopped before the end; what was done can be undone.
    pub stopped: Option<String>,
}

/// Cleans up the chosen rows of `list`. The library is looked at again first
/// and nothing is changed when a chosen folder's records differ from what was
/// shown. One verified backup, then the receipt, then combine, retire and
/// empty folders, each recorded as it completes. Stops between parts when
/// `cancel` is set.
pub fn clean_up_folders(
    db: &mut Database,
    gate: &PathGate,
    places: &Places,
    list: &FolderList,
    chosen: &BTreeSet<String>,
    progress: &mut dyn FnMut(super::CleanupProgress),
    cancel: &AtomicBool,
) -> Result<FolderCleanup> {
    let picked: Vec<&FolderRow> = list
        .rows
        .iter()
        .filter(|row| row.eligible() && chosen.contains(&row.key))
        .collect();
    if picked.is_empty() {
        return Err(ArchiveFsError::Config(
            "No folder that can be cleaned up is chosen. Nothing was changed.".into(),
        ));
    }
    clean_up_rows(db, gate, places, &picked, progress, cancel)
}

/// "Clean Up Everything": one run over the whole of `list`
/// ([`FolderList::everything`] counts it). Proven moves are combined, the old
/// records that hold nothing are retired for the folders in `old`: those the
/// person ticked, which for a folder whose drive was never recorded is their
/// word that no drive is missing
/// ([`EmptyRecords`] says which qualify) and, with `empty_folders`, the empty
/// folders games left are removed. Moves only RomM's checksums show are
/// combined when the person chose that ([`FolderList::use_romm`]). A match by name, size and date is never a
/// proof here. Everything else stays: a record with anything of its own, the
/// only trace of a game or of a version of it, and every record whose storage cannot be judged.
/// One backup, one receipt and so one History entry, and
/// [`undo_folder_cleanup`] puts all of it back. No game file is ever touched.
#[allow(clippy::too_many_arguments)]
pub fn clean_up_everything(
    db: &mut Database,
    gate: &PathGate,
    places: &Places,
    list: &FolderList,
    old: &BTreeSet<PathBuf>,
    empty_folders: bool,
    progress: &mut dyn FnMut(super::CleanupProgress),
    cancel: &AtomicBool,
) -> Result<FolderCleanup> {
    let _once = crate::catalogue_supersession::read_journals_once();
    let changed = || {
        ArchiveFsError::Config(
            "The library changed since you looked, or a drive did not answer. Nothing was changed; look again."
                .into(),
        )
    };
    let proven = |rows: &[FolderRow], romm: &[(PathBuf, Pair)]| -> Vec<Pair> {
        let mut pairs: Vec<Pair> = rows
            .iter()
            .filter(|row| row.eligible())
            .flat_map(|row| row.combine.iter().copied())
            .collect();
        if list.use_romm {
            pairs.extend(romm.iter().map(|(_, pair)| *pair));
        }
        pairs.sort_by_key(|pair| (pair.old, pair.twin));
        pairs
    };
    let picked = |records: &EmptyRecords| -> Vec<super::empty_records::EmptyGroup> {
        let chosen = |group: &&super::empty_records::EmptyGroup| old.contains(&group.folder);
        records.groups.iter().filter(chosen).cloned().collect()
    };
    let (mut combine, retire) = (proven(&list.rows, &list.romm), picked(&list.empty_records));
    let empty: Vec<EmptyFolder> = list
        .rows
        .iter()
        .filter(|row| empty_folders && row.eligible() && left_empty(row))
        .filter_map(|row| row.empty.clone())
        .collect();
    if combine.is_empty() && retire.is_empty() && empty.is_empty() {
        return Err(ArchiveFsError::Config(
            "Nothing certain is left to clean up. Nothing was changed.".into(),
        ));
    }
    let mut folders: BTreeSet<PathBuf> = empty.iter().map(|folder| folder.path.clone()).collect();
    folders.extend(retire.iter().map(|group| group.folder.clone()));
    folders.extend(
        list.rows
            .iter()
            .filter(|row| row.eligible() && !row.combine.is_empty())
            .map(|row| row.folder.clone()),
    );
    if list.use_romm {
        folders.extend(list.romm.iter().map(|(folder, _)| folder.clone()));
    }
    let (mut plan, mut left) = (None, 0);
    if !(combine.is_empty() && retire.is_empty()) {
        // Nothing of the old records was chosen: they are not sorted again.
        let again = look_again(db, gate, places, !retire.is_empty(), progress, cancel)?;
        let ids = |groups: &[super::empty_records::EmptyGroup]| -> BTreeSet<i64> {
            groups.iter().flat_map(|g| g.ids.iter().copied()).collect()
        };
        let shown = (combine.len(), ids(&retire));
        // Only what was shown and still holds; nothing new is added.
        let still = proven(&again.rows, &again.romm);
        combine.retain(|pair| still.contains(pair));
        let hold: Vec<i64> = ids(&picked(&again.empty_records))
            .intersection(&shown.1)
            .copied()
            .collect();
        let narrowed = again.plan.narrowed(&hold);
        let hold: Vec<i64> = narrowed.removable().map(|e| e.archive_id).collect();
        left = shown.0 + shown.1.len() - combine.len() - hold.len();
        if combine.is_empty() && hold.is_empty() && empty.is_empty() {
            return Err(changed());
        }
        if !hold.is_empty() {
            plan = Some(narrowed.narrowed(&hold));
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(ArchiveFsError::Config(
            "Stopped. Nothing was changed.".into(),
        ));
    }
    run_parts(
        db,
        gate,
        places,
        folders.into_iter().collect(),
        combine,
        plan,
        empty,
        false,
        true,
        progress,
        cancel,
    )
    .map(|done| FolderCleanup {
        changed: left + done.changed,
        ..done
    })
}

/// Looks at the records again before they are changed.
fn look_again(
    db: &Database,
    gate: &PathGate,
    places: &Places,
    offer_empty: bool,
    progress: &mut dyn FnMut(super::CleanupProgress),
    cancel: &AtomicBool,
) -> Result<Records> {
    let progress = std::cell::RefCell::new(progress);
    let say = |now: super::CleanupProgress| (progress.borrow_mut())(now);
    let follow = super::Follow::new(cancel, &say);
    let records = record_rows(db, gate, places, offer_empty, &follow)?;
    log::info!("folder clean-up records again: {}", follow.times());
    Ok(records)
}

/// Cleans up `picked`.
fn clean_up_rows(
    db: &mut Database,
    gate: &PathGate,
    places: &Places,
    picked: &[&FolderRow],
    progress: &mut dyn FnMut(super::CleanupProgress),
    cancel: &AtomicBool,
) -> Result<FolderCleanup> {
    let changed = || {
        ArchiveFsError::Config(
            "The library changed since you looked. Nothing was changed; look again.".into(),
        )
    };
    let _once = crate::catalogue_supersession::read_journals_once();
    let wants_records = picked.iter().any(|row| row.empty.is_none());
    let (fresh, plan): (HashMap<String, FolderRow>, _) = if wants_records {
        let again = look_again(db, gate, places, false, progress, cancel)?;
        let rows = again.rows.into_iter().map(|row| (row.key.clone(), row));
        (rows.collect(), Some(again.plan))
    } else {
        (HashMap::new(), None)
    };
    let mut combine: Vec<Pair> = Vec::new();
    let mut retire: Vec<i64> = Vec::new();
    let mut empty: Vec<EmptyFolder> = Vec::new();
    for row in picked {
        if let Some(folder) = &row.empty {
            empty.push(folder.clone());
            continue;
        }
        let now = fresh.get(&row.key).ok_or_else(changed)?;
        if now.combine != row.combine
            || now.retire != row.retire
            || now.review != row.review
            || !now.eligible()
        {
            return Err(changed());
        }
        combine.extend(row.combine.iter().copied());
        retire.extend(row.retire.iter().copied());
    }
    let retire_plan = if retire.is_empty() {
        None
    } else {
        let plan = plan.ok_or_else(changed)?.narrowed(&retire);
        let removable: BTreeSet<i64> = plan.removable().map(|e| e.archive_id).collect();
        if removable != retire.iter().copied().collect() {
            return Err(changed());
        }
        Some(plan)
    };

    let folders = picked.iter().map(|row| row.folder.clone()).collect();
    run_parts(
        db,
        gate,
        places,
        folders,
        combine,
        retire_plan,
        empty,
        false,
        false,
        progress,
        cancel,
    )
}

/// The parts of a clean-up, in order, each recorded as it completes: one
/// verified backup when records change, the receipt, combine, retire, empty
/// folders. `automatic`: run by EmuWiz after a scan, not by the person.
#[allow(clippy::too_many_arguments)]
fn run_parts(
    db: &mut Database,
    gate: &PathGate,
    places: &Places,
    folders: Vec<PathBuf>,
    mut combine: Vec<Pair>,
    retire_plan: Option<crate::catalogue_health::ForgetMissingPlan>,
    empty: Vec<EmptyFolder>,
    automatic: bool,
    everything: bool,
    progress: &mut dyn FnMut(super::CleanupProgress),
    cancel: &AtomicBool,
) -> Result<FolderCleanup> {
    let wants_records = !combine.is_empty() || retire_plan.is_some();
    let retiring = retire_plan
        .as_ref()
        .map_or(0, |plan| plan.removable().count());
    // A full backup only when the person cleans up records: EmuWiz's own
    // combining after a scan is undone from its receipt alone, so it never
    // makes one (and nothing at all is written when nothing is to be done).
    let backup = if wants_records && !automatic {
        progress(super::CleanupProgress {
            done: 0,
            total: combine.len() + retiring + empty.len(),
            step: "Making a safe copy of your library database",
        });
        Some(
            crate::database::create_verified_library_backup(db.path(), "folder-clean-up")?
                .backup_path,
        )
    } else {
        None
    };
    let shown = combine.len();
    // The safe copy of a large library takes a while: an old file that came
    // back meanwhile, or whose drive went, is no move any more.
    let mut came_back = 0;
    if backup.is_some() && !combine.is_empty() {
        combine = super::still_gone(db, gate, combine)?;
        came_back = shown - combine.len();
    }
    let id = empty_folders::new_removal_id();
    let name = db
        .path()
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let unix = crate::database::now_utc_string().replace([':', '-'], "");
    let receipt_path = db
        .path()
        .with_file_name(format!("{name}{RECEIPT_MARK}{unix}-{id}.json"));
    let mut receipt = Receipt {
        version: 1,
        id: id.clone(),
        created_at: crate::database::now_utc_string(),
        database_path: db.path().to_path_buf(),
        backup: backup.clone(),
        folders,
        automatic,
        everything,
        scummvm_parts: false,
        combine: (!combine.is_empty()).then_some((PartState::Planned, None, 0)),
        retire: retire_plan
            .as_ref()
            .map(|plan| (PartState::Planned, None, plan.token()[..12].to_string(), 0)),
        empty: (!empty.is_empty()).then(|| (PartState::Planned, id.clone(), 0)),
        stopped: None,
        undone: false,
    };
    write_receipt(&receipt_path, &receipt)?;
    let mut done = FolderCleanup {
        receipt: receipt_path.clone(),
        combined: 0,
        retired: 0,
        not_checked: 0,
        changed: came_back,
        folders_removed: 0,
        folders_left: Vec::new(),
        stopped: None,
    };
    let stop = |receipt: &mut Receipt, done: &mut FolderCleanup, why: String| -> Result<()> {
        receipt.stopped = Some(why.clone());
        done.stopped = Some(why);
        write_receipt(&receipt_path, receipt)
    };

    if !combine.is_empty() {
        let total = combine.len();
        let mut step = |n: usize, _: usize| {
            progress(super::CleanupProgress {
                done: n,
                total,
                step: "Combining moved games with their new place",
            })
        };
        let result = match &backup {
            Some(backup) => db.combine_records(&combine, backup, &mut step, cancel)?,
            None => db.combine_records_part_of(&combine, &id, &mut step, cancel)?,
        };
        done.combined = result.combined;
        done.changed += result.changed;
        if done.combined == 0 && result.failed.is_none() && !result.cancelled {
            // Every one of them changed meanwhile: there is nothing to undo.
            receipt.combine = None;
            if retire_plan.is_none() && empty.is_empty() {
                let _ = fs::remove_file(&receipt_path);
                return Err(ArchiveFsError::Config(
                    "The library changed since you looked. Nothing was changed; look again.".into(),
                ));
            }
        }
        let state = if result.combined == total {
            PartState::Done
        } else {
            PartState::Partly
        };
        if receipt.combine.is_some() {
            receipt.combine = Some((state, Some(result.receipt_path.clone()), result.combined));
        }
        write_receipt(&receipt_path, &receipt)?;
        if let Some(why) = result.failed {
            stop(&mut receipt, &mut done, why)?;
            return Ok(done);
        }
        if result.cancelled {
            stop(
                &mut receipt,
                &mut done,
                "Stopped while combining moved games.".into(),
            )?;
            return Ok(done);
        }
    }
    if cancel.load(Ordering::Relaxed) {
        stop(
            &mut receipt,
            &mut done,
            "Stopped before removing old records.".into(),
        )?;
        return Ok(done);
    }
    if let Some(mut plan) = retire_plan {
        progress(super::CleanupProgress {
            done: 0,
            total: retiring,
            step: "Removing old records (kept in the receipt for Undo)",
        });
        // The plan was made before the safe copy, and combining changed the
        // library: the very same records are planned again.
        if everything || done.combined > 0 {
            let removes = |plan: &crate::catalogue_health::ForgetMissingPlan| -> Vec<_> {
                let rows = plan.removable();
                rows.map(|e| (e.archive_id, e.removes.clone())).collect()
            };
            let before = removes(&plan);
            let chosen: Vec<i64> = before.iter().map(|(id, _)| *id).collect();
            let again = db
                .preview_retire_chosen_records(&places.library_roots, &chosen)
                .map_err(|e| e.to_string())
                .and_then(|again| {
                    // Of old records with nothing on them, those that changed
                    // are left out one by one; anything else only as shown.
                    (everything || removes(&again) == before)
                        .then_some(again)
                        .ok_or_else(|| {
                            "the library changed while combining; look again".to_string()
                        })
                });
            match again {
                Ok(again) => {
                    done.changed += before.len() - again.removable().count();
                    plan = again;
                }
                Err(why) => {
                    stop(
                        &mut receipt,
                        &mut done,
                        format!("Old records were not removed: {why}. Nothing else was changed."),
                    )?;
                    return Ok(done);
                }
            }
        }
        let retired = if everything {
            db.retire_still_empty(&plan)
        } else {
            db.apply_forget_confirmed_missing(&plan)
                .map(|result| (result, 0))
        };
        let retired = retired.map(|(result, changed)| {
            done.changed += changed;
            result
        });
        match retired {
            Ok(result) if result.receipt_path.is_none() && !result.not_checked.is_empty() => {
                done.not_checked = result.not_checked.len();
                stop(
                    &mut receipt,
                    &mut done,
                    "Old records were not removed: their drive gave no clear answer. Look again \
                     when it responds."
                        .into(),
                )?;
                return Ok(done);
            }
            Ok(result) if result.receipt_path.is_none() => {
                // All of them changed: they stay, and there is nothing to undo.
                receipt.retire = None;
                write_receipt(&receipt_path, &receipt)?;
            }
            Ok(result) => {
                done.retired = result.forgotten;
                done.not_checked = result.not_checked.len();
                if let Some(part) = receipt.retire.as_mut() {
                    part.0 = PartState::Done;
                    part.1 = result.receipt_path;
                    part.3 = result.forgotten;
                }
                write_receipt(&receipt_path, &receipt)?;
            }
            Err(error) => {
                stop(
                    &mut receipt,
                    &mut done,
                    format!("Old records were not removed: {error}"),
                )?;
                return Ok(done);
            }
        }
    }
    if cancel.load(Ordering::Relaxed) && !empty.is_empty() {
        stop(
            &mut receipt,
            &mut done,
            "Stopped before removing empty folders.".into(),
        )?;
        return Ok(done);
    }
    if !empty.is_empty() {
        progress(super::CleanupProgress {
            done: 0,
            total: empty.len(),
            step: "Removing empty folders",
        });
        match empty_folders::remove(&places.journal_dir, &id, &empty, cancel) {
            Ok(outcome) => {
                done.folders_removed = outcome.done.len();
                done.folders_left = outcome.left;
                receipt.empty = Some((PartState::Done, id.clone(), outcome.done.len()));
                write_receipt(&receipt_path, &receipt)?;
            }
            Err(why) => {
                stop(
                    &mut receipt,
                    &mut done,
                    format!("Empty folders were not removed: {why}"),
                )?;
                return Ok(done);
            }
        }
    }
    Ok(done)
}

/// After a scan: combines the proven moves among the records that scan
/// changed, by itself. Proven only (EmuWiz's rename history or the same
/// stored checksum, exactly one current record, and never a separate copy:
/// both seen present in one scan, or the copy first seen before the old one
/// was last seen). Only the scan run `scan_run_id`'s added records, the
/// records sharing a file name with them, and the old places EmuWiz's rename
/// history names for them are read: never the whole library, never a game
/// file. Nothing uncertain is touched: those stay in the folder clean-up
/// for the person. One History entry with one Undo; `None` when there was
/// nothing to do.
pub fn reconcile_proven_moves_after_scan(
    db: &mut Database,
    gate: &PathGate,
    places: &Places,
    scan_run_id: i64,
    cancel: &AtomicBool,
) -> Result<Option<FolderCleanup>> {
    let renames = crate::catalogue_supersession::rename_history(db.path());
    let near = {
        let first = db.records_near_scan(scan_run_id, &[])?;
        let added: HashSet<PathBuf> = db
            .records_by_id_without_reports(&first)?
            .into_iter()
            .map(|archive| archive.absolute_path)
            .collect();
        // Old places EmuWiz renamed into a record of this scan, through any
        // number of renames.
        let mut reach: HashSet<PathBuf> = added;
        loop {
            let before = reach.len();
            for (from, to) in &renames {
                if reach.contains(to) {
                    reach.insert(from.clone());
                }
            }
            if reach.len() == before {
                break;
            }
        }
        let from: Vec<PathBuf> = reach.into_iter().collect();
        db.records_near_scan(scan_run_id, &from)?
    };
    if near.is_empty() {
        return Ok(None);
    }
    let (pairs, _) =
        super::pairs_among(db, gate, super::CleanupGroup::RelocatedClear, Some(&near))?;
    let added: HashSet<i64> = db.records_added_by_scan(scan_run_id)?.into_iter().collect();
    let mut kept = Vec::new();
    for pair in pairs {
        // The current record must be one this scan added.
        if !added.contains(&pair.twin) {
            continue;
        }
        if separate_copy(db, pair.old, pair.twin)? {
            continue;
        }
        kept.push(pair);
    }
    if kept.is_empty() {
        return Ok(None);
    }
    let mut folders = BTreeSet::new();
    for pair in &kept {
        if let Some((path, _, _)) = db.record_place_and_seen(pair.old)? {
            folders.insert(path.parent().map(Path::to_path_buf).unwrap_or(path));
        }
    }
    run_parts(
        db,
        gate,
        places,
        folders.into_iter().collect(),
        kept,
        None,
        Vec::new(),
        true,
        false,
        &mut |_| {},
        cancel,
    )
    .map(Some)
}

/// One folder clean-up, for History.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderCleanupRun {
    pub receipt: PathBuf,
    pub created_at: String,
    pub folders: usize,
    pub combined: usize,
    pub retired: usize,
    pub empty_folders: usize,
    pub stopped: Option<String>,
    /// Run by EmuWiz after a scan (proven moves only).
    pub automatic: bool,
    /// Clean Up Everything, not folders the person ticked.
    pub everything: bool,
    /// Files of ScummVM games joined with their game, not moved games.
    pub scummvm_parts: bool,
    pub undone: bool,
}

/// Joins files listed on their own with the ScummVM game they belong to
/// ([`super::scummvm_parts`]): one clean-up with one Undo.
pub(super) fn join_parts(
    db: &mut Database,
    gate: &PathGate,
    places: &Places,
    folders: Vec<PathBuf>,
    parts: Vec<Pair>,
    cancel: &AtomicBool,
) -> Result<FolderCleanup> {
    let nothing = &mut |_: super::CleanupProgress| {};
    let done = run_parts(
        db,
        gate,
        places,
        folders,
        parts,
        None,
        Vec::new(),
        true,
        false,
        nothing,
        cancel,
    )?;
    let mut receipt = read_receipt(&done.receipt)?;
    receipt.scummvm_parts = true;
    write_receipt(&done.receipt, &receipt)?;
    Ok(done)
}

/// Every folder clean-up of the library at `database`, newest first.
pub fn folder_cleanups(database: &Path) -> Vec<FolderCleanupRun> {
    let (Some(dir), Some(name)) = (database.parent(), database.file_name()) else {
        return Vec::new();
    };
    let prefix = format!("{}{RECEIPT_MARK}", name.to_string_lossy());
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut runs: Vec<FolderCleanupRun> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "json")
                && path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(&prefix))
        })
        .filter_map(|path| {
            let receipt = read_receipt(&path).ok()?;
            // A part still only planned, with no reason to stop recorded: the
            // clean-up never reached its end (EmuWiz was closed or stopped
            // while it ran). What the combine part really did is in its own
            // receipt, so History says that, not the planned zero.
            let unfinished = receipt.stopped.is_none()
                && !receipt.undone
                && (matches!(receipt.combine, Some((PartState::Planned, ..)))
                    || matches!(receipt.retire, Some((PartState::Planned, ..)))
                    || matches!(receipt.empty, Some((PartState::Planned, ..))));
            let combined = match &receipt.combine {
                Some((PartState::Planned, ..)) if unfinished => {
                    crate::library_cleanup::combine_runs(database)
                        .iter()
                        .filter(|run| run.part_of.as_deref() == Some(receipt.id.as_str()))
                        .map(|run| run.records)
                        .sum()
                }
                part => part.as_ref().map_or(0, |part| part.2),
            };
            let stopped = receipt.stopped.clone().or_else(|| {
                unfinished.then(|| {
                    "It did not finish: EmuWiz was closed or stopped while it ran. What it did \
                     is shown here, and Undo puts it back."
                        .to_string()
                })
            });
            (receipt.database_path == database).then(|| FolderCleanupRun {
                created_at: receipt.created_at.clone(),
                folders: receipt.folders.len(),
                combined,
                retired: receipt.retire.as_ref().map_or(0, |part| part.3),
                empty_folders: receipt.empty.as_ref().map_or(0, |part| part.2),
                stopped,
                automatic: receipt.automatic,
                everything: receipt.everything,
                scummvm_parts: receipt.scummvm_parts,
                undone: receipt.undone,
                receipt: path,
            })
        })
        .collect();
    runs.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    runs
}

/// What an Undo put back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderUndo {
    pub folders_made: usize,
    pub records_restored: usize,
    pub records_separated: usize,
}

/// Undoes a folder clean-up: exactly the parts it completed, in reverse
/// order. Each part is marked as it is undone, so an Undo that stops (an
/// empty folder's drive is away, say) can be repeated later.
pub fn undo_folder_cleanup(
    db: &mut Database,
    places: &Places,
    receipt_path: &Path,
    cancel: &AtomicBool,
) -> Result<FolderUndo> {
    let mut receipt = read_receipt(receipt_path)?;
    if receipt.database_path != db.path() {
        return Err(ArchiveFsError::Database(
            "this clean-up belongs to another library".into(),
        ));
    }
    if receipt.undone {
        return Err(ArchiveFsError::Database(
            "this clean-up was already undone".into(),
        ));
    }
    let mut undone = FolderUndo::default();
    // A part that was only planned did nothing unless its own record says
    // otherwise. A part that ran must be put back from its own record; when
    // that record is gone or unreadable, or something could not be put
    // back, Undo stops with an error and the part stays open, so History
    // still offers it.
    let not_found = |what: &str| {
        ArchiveFsError::Config(format!(
            "The record of the {what} of this clean-up cannot be found or read, so it cannot be \
             undone. Nothing more was put back; History keeps this clean-up."
        ))
    };

    // Folders that could not be made again do not hold the records back:
    // the records are put back, the folder part stays open, and Undo says
    // which folders, so History offers it again.
    let mut folders_left: Option<String> = None;
    // Empty folders: the engine writes its record, named by the clean-up,
    // before it removes the first folder.
    if let Some(part) = receipt.empty.clone()
        && part.0 != PartState::Undone
    {
        let recorded = empty_folders::removals(&places.journal_dir)
            .into_iter()
            .find(|removal| removal.id == part.1);
        match recorded {
            None if part.0 == PartState::Planned => {}
            None => return Err(not_found("removed empty folders")),
            Some(removal) => {
                let mut why_not = None;
                if !removal.undone {
                    match empty_folders::undo(&places.journal_dir, &part.1) {
                        Ok(outcome) => undone.folders_made = outcome.done.len(),
                        Err(why) => why_not = Some(why.to_string()),
                    }
                }
                // Every folder of the removal must be a folder again.
                let missing: Vec<String> = removal
                    .folders
                    .iter()
                    .filter(|folder| {
                        !fs::symlink_metadata(&folder.path).is_ok_and(|meta| meta.is_dir())
                    })
                    .map(|folder| folder.path.display().to_string())
                    .collect();
                if !missing.is_empty() {
                    folders_left = Some(format!(
                        "These empty folders could not be made again: {}{}.",
                        missing.join(", "),
                        why_not.map(|why| format!(" ({why})")).unwrap_or_default()
                    ));
                }
            }
        }
        if folders_left.is_none() {
            receipt.empty = Some((PartState::Undone, part.1, part.2));
            write_receipt(receipt_path, &receipt)?;
        }
    }
    // Retired records: Forget's receipt, by its path or by its name.
    if let Some(part) = receipt.retire.clone()
        && part.0 != PartState::Undone
    {
        let undoable = crate::catalogue_health::list_undoable_forget_missing_receipts(db.path());
        let found = undoable.into_iter().find(|summary| match &part.1 {
            Some(path) => &summary.receipt_path == path,
            None => summary
                .receipt_path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(&format!("-{}.json", part.2))),
        });
        match (found, &part.1) {
            (Some(summary), _) => {
                undone.records_restored = db.undo_forget_missing(&summary.receipt_path)?;
            }
            // Already undone on its own (from Missing games): nothing to do.
            (None, Some(path))
                if crate::database::forget_missing::forget_receipt_undone(path)
                    .unwrap_or(false) => {}
            (None, None) if part.0 == PartState::Planned => {}
            (None, _) => return Err(not_found("removed records")),
        }
        receipt.retire = Some((PartState::Undone, part.1, part.2, part.3));
        write_receipt(receipt_path, &receipt)?;
    }
    // Combined records: Combine's receipt, by its path or by the backup.
    if let Some(part) = receipt.combine.clone()
        && part.0 != PartState::Undone
    {
        let runs = super::combine_runs(db.path());
        let found = runs.into_iter().find(|run| match &part.1 {
            Some(path) => &run.receipt == path,
            None => {
                run.part_of.as_deref() == Some(receipt.id.as_str())
                    || (receipt.backup.is_some() && receipt.backup == run.backup)
            }
        });
        match found {
            Some(run) if !run.undone => {
                undone.records_separated = db.undo_combine_records(&run.receipt, cancel)?;
            }
            Some(_) => {}
            None if part.0 == PartState::Planned => {}
            None => return Err(not_found("combined records")),
        }
        receipt.combine = Some((PartState::Undone, part.1, part.2));
        write_receipt(receipt_path, &receipt)?;
    }
    if let Some(folders) = folders_left {
        return Err(ArchiveFsError::Config(format!(
            "{folders} Your records were put back; History keeps this clean-up so you can try \
             the folders again."
        )));
    }
    receipt.undone = true;
    write_receipt(receipt_path, &receipt)?;
    Ok(undone)
}

/// The backups of folder clean-ups, so Library cleanup's own list of
/// combine runs can leave out the ones that are part of a folder clean-up.
pub fn folder_cleanup_backups(database: &Path) -> HashSet<PathBuf> {
    let (Some(dir), Some(name)) = (database.parent(), database.file_name()) else {
        return HashSet::new();
    };
    let prefix = format!("{}{RECEIPT_MARK}", name.to_string_lossy());
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .filter_map(|entry| read_receipt(&entry.path()).ok()?.backup)
        .collect()
}

#[cfg(test)]
#[path = "folders_tests.rs"]
mod tests;
