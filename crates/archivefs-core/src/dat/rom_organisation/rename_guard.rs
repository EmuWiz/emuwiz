//! Bulk rename guard: a bulk Quick Rename / Organise plan refuses every file
//! the one-game Rename (Blue Game Details) refuses.
//!
//! The organiser plan only knows names, folders and collisions. Renaming or
//! moving the real file can still break a game in ways the plan cannot see:
//!
//! - an arcade romset is found by its set name (MAME, FBNeo);
//! - a `.cue`/`.m3u`/`.m3u8`/`.gdi` names the file, so renaming it alone
//!   stops the disc (or the whole multi-disc set) launching. In Move mode a
//!   file of a complete disc set moves with its sheets, names unchanged
//!   ([`super::disc_sets`]), so only a sheet outside its set refuses it;
//! - RetroArch finds saves and save states by the game's file name. A bulk
//!   rename in place carries each game's saves with it in the same journal
//!   ([`bulk_save_entries`]), exactly as the one-game Rename does, and
//!   refuses only the games whose saves the one-game Rename also refuses
//!   (RetroArch open, a save another game could own, a taken save name).
//!   Move mode keeps the file name, so it still leaves a game with saves
//!   for the one-game Rename.
//!
//! The guard never changes a file. It turns affected `Suggested` entries into
//! `Blocked` entries with a plain reason, using the one-game Rename's own
//! checks ([`super::game_rename`]). It runs on the preview and again just
//! before Apply ([`refuse_if_newly_blocked`]), so a sidecar or save that
//! appeared after the preview refuses the Apply with nothing changed.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use super::game_rename::{
    RetroArchSaveLocations, SaveSearchIndex, SaveSearchStats, find_retroarch_saves_with,
    folder_sidecars, owning_source_root_in, plan_save_renames, refuse_arcade_set_in, save_entry,
};
use super::model::{OrganisationMode, OrganisationPlan, OrganisationStatus};
use super::split_disc_lock::{SplitSetLock, split_set_locks};
use super::transaction::live_resolution_for;
use crate::platform::identity::{PlatformIdentityResolution, resolve_platform_identity};

/// Every library path's archive id, read in one pass per guard run. Without
/// it each game's platform lookup scans the whole archive table (the path
/// column has no index), which made a 4000-game preview quadratic.
pub(crate) struct LiveResolutions<'a> {
    database: &'a crate::Database,
    ids: Option<crate::database::ArchivePathLookup>,
}

impl<'a> LiveResolutions<'a> {
    pub(crate) fn read(database: &'a crate::Database) -> Self {
        Self {
            database,
            ids: database.archive_path_lookup().ok(),
        }
    }

    /// [`Self::read`] for a run over `games` games: for a few, each path is
    /// asked for by itself (it has an index) instead of reading them all.
    pub(crate) fn read_for(database: &'a crate::Database, games: usize) -> Self {
        if games > super::run_cache::ASK_EACH_PATH {
            return Self::read(database);
        }
        Self {
            database,
            ids: None,
        }
    }

    /// Exactly [`live_resolution_for`]'s answer: a path that is not in the
    /// library, or that two rows share, is `Unknown`. If the one-pass read
    /// failed, falls back to `live_resolution_for` itself.
    pub(crate) fn for_path(&self, source: &Path, generation: u64) -> PlatformIdentityResolution {
        let Some(ids) = &self.ids else {
            return live_resolution_for(self.database, source, generation);
        };
        match ids.find(source).ok().flatten() {
            Some(archive_id) => {
                let evidence = self
                    .database
                    .current_platform_identity_evidence(archive_id, generation)
                    .ok()
                    .unwrap_or_default();
                resolve_platform_identity(generation, evidence)
            }
            None => super::transaction::playlist_disc_resolution(self.database, source, generation),
        }
    }
}

/// Whether `mode` changes the real file's path (and so can break a game).
/// Symlink-only and linked-library modes never touch the real file.
pub fn mode_changes_real_files(mode: OrganisationMode) -> bool {
    matches!(
        mode,
        OrganisationMode::RenameInPlace | OrganisationMode::MoveRealFile
    )
}

/// Link modes: the original stays put, but a linked library holds only the
/// files it links. Build linked library links a complete disc set together
/// (names unchanged, see `disc_sets`); a disc-set file outside a complete
/// set, or any disc-set file when reorganising existing links, is refused
/// with the reason (owner 2026-11-23: never silently create incomplete sets).
pub fn mode_links_files(mode: OrganisationMode) -> bool {
    matches!(
        mode,
        OrganisationMode::BuildLinkedLibrary | OrganisationMode::OrganiseSymlinkOnly
    )
}

/// Whether the bulk guard runs for this mode (preview and again at Apply).
pub fn mode_is_guarded(mode: OrganisationMode) -> bool {
    mode_changes_real_files(mode) || mode_links_files(mode)
}

const LINKED_DISC_SET: &str = "Linking it on its own would give an incomplete game, so nothing will be linked for this file. A complete disc set (its .cue, .m3u or .gdi and every file it names, in one folder) is linked together with its names unchanged.";

/// What one guard run did: how many rows it blocked and how much it read.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GuardStats {
    pub checked: usize,
    pub blocked: usize,
    /// Folders read for cue sheets and playlists (each once per run).
    pub sidecar_folder_reads: u64,
    pub saves: SaveSearchStats,
}

/// Marks every `Suggested` entry that the one-game Rename would refuse as
/// `Blocked`, with the reason. Returns how many entries were blocked. Plans in
/// modes that leave the real file alone are returned unchanged.
pub fn guard_bulk_rename_plan(
    database: &crate::Database,
    plan: &mut OrganisationPlan,
    save_locations: &RetroArchSaveLocations,
) -> usize {
    guard_bulk_rename_plan_with_stats(database, plan, save_locations).blocked
}

/// [`guard_bulk_rename_plan`], also reporting what it read. Every folder
/// (game folders, their sub-folders, RetroArch save folders, folders that may
/// hold cue sheets) is read at most once per run; nothing is kept afterwards.
pub fn guard_bulk_rename_plan_with_stats(
    database: &crate::Database,
    plan: &mut OrganisationPlan,
    save_locations: &RetroArchSaveLocations,
) -> GuardStats {
    guard_with_index(database, plan, save_locations, SaveSearchIndex::default())
}

/// The guard run with a given (fresh) save index; tests pass one that knows
/// their pretend mount points.
pub(crate) fn guard_with_index(
    database: &crate::Database,
    plan: &mut OrganisationPlan,
    save_locations: &RetroArchSaveLocations,
    mut saves: SaveSearchIndex,
) -> GuardStats {
    let mut stats = GuardStats::default();
    if !mode_is_guarded(plan.mode) {
        return stats;
    }
    let mut sidecars = SidecarCache::default();
    let resolutions = LiveResolutions::read(database);
    // Read once per run (each preview and each Apply check reads it afresh).
    let folders = match database.list_source_folders() {
        Ok(folders) => Ok(folders),
        Err(error) => Err(format!("could not read the library folders: {error}")),
    };
    // Move mode: a disc-set file moves with its own set's sheets (names
    // unchanged), so those sheets naming it is expected; any other sheet
    // naming it still refuses it.
    let mut own_sheets: HashMap<PathBuf, BTreeSet<PathBuf>> = HashMap::new();
    if matches!(
        plan.mode,
        OrganisationMode::MoveRealFile | OrganisationMode::BuildLinkedLibrary
    ) {
        for entry in &plan.entries {
            if let Some(sheet) = &entry.disc_set
                && super::disc_sets::sheet_kind(&entry.source_path).is_some()
            {
                own_sheets
                    .entry(sheet.clone())
                    .or_default()
                    .insert(entry.source_path.clone());
            }
        }
    }
    // A place a missing library entry holds stops only the game going there.
    let missing_places = if mode_links_files(plan.mode) {
        HashMap::new()
    } else {
        crate::database::organisation_paths::leftover::missing_places(database)
    };
    let mut blocked = 0;
    for entry in &mut plan.entries {
        if entry.status != OrganisationStatus::Suggested
            || entry.destination_path == entry.source_path
        {
            continue;
        }
        stats.checked += 1;
        let refusal = match &folders {
            Err(reason) => Some(reason.clone()),
            Ok(folders) => refusal_for(
                folders,
                &resolutions,
                &entry.source_path,
                &entry.destination_path,
                &plan.master_root,
                plan.generation,
                plan.mode,
                entry
                    .disc_set
                    .as_ref()
                    .and_then(|sheet| own_sheets.get(sheet)),
                save_locations,
                &mut sidecars,
                &mut saves,
            ),
        };
        let refusal = refusal.or_else(|| missing_places.get(&entry.destination_path).cloned());
        if let Some(reason) = refusal {
            entry.status = OrganisationStatus::Blocked;
            entry.reason = Some(reason);
            blocked += 1;
        }
    }
    // Every file of a disc set moves or none does.
    blocked += super::disc_sets::hold_disc_sets_together(&mut plan.entries);
    stats.blocked = blocked;
    stats.sidecar_folder_reads = sidecars.folders.len() as u64;
    stats.saves = saves.stats;
    stats
}

/// Apply-time check: runs the guard again on a copy of the reviewed plan and
/// refuses when any approved entry would now be blocked. Nothing is changed
/// on disk either way.
pub fn refuse_if_newly_blocked(
    database: &crate::Database,
    plan: &OrganisationPlan,
    approved: &BTreeSet<String>,
    save_locations: &RetroArchSaveLocations,
) -> Result<(), String> {
    if !mode_is_guarded(plan.mode) {
        return Ok(());
    }
    let mut fresh = plan.clone();
    guard_bulk_rename_plan(database, &mut fresh, save_locations);
    for (reviewed, now) in plan.entries.iter().zip(&fresh.entries) {
        let source = reviewed.source_path.to_string_lossy();
        if reviewed.status == OrganisationStatus::Suggested
            && now.status == OrganisationStatus::Blocked
            && approved.contains(source.as_ref())
        {
            return Err(format!(
                "{} changed since the preview: {} Nothing was changed. Preview again.",
                reviewed.source_path.display(),
                now.reason
                    .as_deref()
                    .unwrap_or("it can no longer be renamed safely.")
            ));
        }
    }
    Ok(())
}

/// Why this file must not be renamed or moved in bulk, or `None`.
#[allow(clippy::too_many_arguments)]
fn refusal_for(
    folders: &[crate::SourceFolderRecord],
    resolutions: &LiveResolutions<'_>,
    source: &Path,
    destination: &Path,
    plan_root: &Path,
    generation: u64,
    mode: OrganisationMode,
    own_sheets: Option<&BTreeSet<PathBuf>>,
    save_locations: &RetroArchSaveLocations,
    sidecars: &mut SidecarCache,
    saves: &mut SaveSearchIndex,
) -> Option<String> {
    // The library folder that holds the file bounds the sidecar search, as
    // in the one-game Rename. A file outside every library folder (a Quick
    // Rename root that is not a library folder) uses the plan's root, or
    // only its own folder when it is outside that too.
    let source_root = owning_source_root_in(folders, source)
        .ok()
        .or_else(|| {
            source
                .starts_with(plan_root)
                .then(|| plan_root.to_path_buf())
        })
        .or_else(|| source.parent().map(Path::to_path_buf))?;
    if mode_links_files(mode) {
        // A file of a complete disc set is linked with its own sheets
        // (`own_sheets`); a sheet outside the set, or a set that could not
        // be grouped, refuses only that file and its set.
        if super::disc_sets::sheet_kind(source).is_some() && own_sheets.is_none() {
            return Some(format!(
                "This is a disc list that is not part of a complete disc set here. {LINKED_DISC_SET}"
            ));
        }
        return match sidecars.referencing(source, &source_root, own_sheets) {
            Err(reason) => Some(reason),
            Ok(Some(referrer)) => Some(format!(
                "{} names this file and is not linked with it. {LINKED_DISC_SET}",
                referrer.display()
            )),
            Ok(None) => None,
        };
    }
    let resolution = resolutions.for_path(source, generation);
    if let Err(reason) = refuse_arcade_set_in(folders, &resolution, &source_root) {
        return Some(reason);
    }
    match sidecars.referencing(source, &source_root, own_sheets) {
        Err(reason) => return Some(reason),
        Ok(Some(referrer)) if mode == OrganisationMode::MoveRealFile => {
            return Some(format!(
                "{} names this file and does not move with it, so moving this file would stop the game launching. Nothing will change for this file.",
                referrer.display()
            ));
        }
        Ok(Some(referrer)) => {
            return Some(format!(
                "{} names this file, so renaming it would stop the game launching. Disc-set files are not renamed in bulk; use Move to move the whole set together (names unchanged), or rename it on its own. Nothing will change for this file.",
                referrer.display()
            ));
        }
        Ok(None) => {}
    }
    if !save_locations.unavailable.is_empty() && mode != OrganisationMode::RenameInPlace {
        return Some(super::game_rename::save_drive_away_refusal(
            &save_locations.unavailable,
            super::game_rename::AwayFor::Move,
        ));
    }
    match find_retroarch_saves_with(source, save_locations, saves) {
        Err(reason) => Some(reason),
        // O8: no save yet; only the game RetroArch has loaded is held back
        // (from the one process scan of this run).
        Ok(found) if found.is_empty() => {
            super::game_rename::first_save_check(source, destination, save_locations).err()
        }
        // Rename in place: the saves go with the game, as in the one-game
        // Rename. Only what that rename refuses is refused here.
        Ok(found) if mode == OrganisationMode::RenameInPlace => {
            let new_name = destination
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            plan_save_renames(
                resolutions.database,
                source,
                &new_name,
                &found,
                save_locations.retroarch_running,
            )
            .err()
            .map(|reason| {
                format!(
                    "{reason} Rename this game on its own from Game Details to see its saves and decide."
                )
            })
        }
        Ok(saves) => Some(format!(
            "This game has {} RetroArch save{} or save state{} named after it. Moving does not rename saves: rename it on its own from Game Details, which moves its saves with it. Nothing will change for this file.",
            saves.len(),
            if saves.len() == 1 { "" } else { "s" },
            if saves.len() == 1 { "" } else { "s" },
        )),
    }
}

/// The journal entries that carry the saves of every approved game of a
/// rename-in-place plan, to add to the same transaction as the games. The
/// saves are read afresh (so is every refusal), identities are captured now
/// and re-checked by the executor, and Undo puts each save back with its
/// game. `Err` refuses the whole Apply with nothing changed.
pub struct BulkSaveEntries {
    pub entries: Vec<crate::dat::rename_apply::model::TransactionEntry>,
    /// Sources of the save entries, to add to the approved set.
    pub approved: Vec<String>,
    /// Save folders outside `plan.master_root`, to trust for the renames.
    pub roots: Vec<PathBuf>,
}

pub fn bulk_save_entries(
    database: &crate::Database,
    plan: &OrganisationPlan,
    approved: &BTreeSet<String>,
    save_locations: &RetroArchSaveLocations,
) -> Result<BulkSaveEntries, String> {
    let mut out = BulkSaveEntries {
        entries: Vec::new(),
        approved: Vec::new(),
        roots: Vec::new(),
    };
    if plan.mode != OrganisationMode::RenameInPlace {
        return Ok(out);
    }
    let mut index = SaveSearchIndex::default();
    let mut taken: BTreeSet<PathBuf> = BTreeSet::new();
    for entry in plan.suggested() {
        if entry.destination_path == entry.source_path
            || !approved.contains(entry.source_path.to_string_lossy().as_ref())
        {
            continue;
        }
        // Saves follow every game that is really renamed, and no other: a
        // 7z or RAR that Apply did not confirm keeps its name.
        if super::transaction::entry_keeps_its_name(entry, true) {
            continue;
        }
        let found = find_retroarch_saves_with(&entry.source_path, save_locations, &mut index)?;
        if found.is_empty() {
            continue;
        }
        let new_name = entry
            .destination_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let renames = plan_save_renames(
            database,
            &entry.source_path,
            &new_name,
            &found,
            save_locations.retroarch_running,
        )?;
        for save in &renames {
            if !taken.insert(save.destination.clone()) {
                return Err(format!(
                    "Two games would give their saves the same name ({}). Nothing was changed.",
                    save.destination.display()
                ));
            }
            out.entries.push(save_entry(&entry.source_path, save));
            out.approved
                .push(save.source.to_string_lossy().into_owned());
            if let Some(folder) = save.source.parent()
                && !folder.starts_with(&plan.master_root)
                && !out.roots.iter().any(|root| folder.starts_with(root))
            {
                out.roots.push(folder.to_path_buf());
            }
        }
    }
    Ok(out)
}

/// Reorders `entries` (Organise, Bulk Rename) so each save entry (SAVE_KEY, naming its game) comes
/// right after its game's last entry (the game, or the last file of its
/// set); everything else keeps its order. A Stop then finishes at most one
/// game's saves, and a crash leaves the shortest gap.
pub fn saves_after_their_games(
    entries: &mut Vec<crate::dat::rename_apply::model::TransactionEntry>,
) {
    let game_of = |entry: &crate::dat::rename_apply::model::TransactionEntry| {
        entry
            .unknown
            .get(crate::database::organisation_paths::SAVE_KEY)
            .and_then(|v| v.get("game"))
            .and_then(|v| v.as_str())
            .map(std::path::PathBuf::from)
    };
    let lead_of = |entry: &crate::dat::rename_apply::model::TransactionEntry| {
        entry
            .unknown
            .get(crate::database::organisation_paths::COMPANION_KEY)
            .and_then(|v| v.get("lead"))
            .and_then(|v| v.as_str())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| entry.source_path.clone())
    };
    let (saves, rest): (Vec<_>, Vec<_>) = std::mem::take(entries)
        .into_iter()
        .partition(|entry| game_of(entry).is_some());
    // The last entry of each game (its lead, or its set's last member).
    let mut last: std::collections::BTreeMap<std::path::PathBuf, usize> =
        std::collections::BTreeMap::new();
    for (index, entry) in rest.iter().enumerate() {
        last.insert(lead_of(entry), index);
    }
    let mut after: std::collections::BTreeMap<usize, Vec<_>> = std::collections::BTreeMap::new();
    let mut unplaced = Vec::new();
    for save in saves {
        match game_of(&save).and_then(|game| last.get(&game).copied()) {
            Some(index) => after.entry(index).or_default().push(save),
            None => unplaced.push(save),
        }
    }
    for (index, entry) in rest.into_iter().enumerate() {
        entries.push(entry);
        entries.extend(after.remove(&index).unwrap_or_default());
    }
    entries.extend(unplaced);
}

/// Each folder's sidecars, read once per guard run.
#[derive(Default)]
struct SidecarCache {
    folders: HashMap<PathBuf, Result<Vec<(PathBuf, String)>, String>>,
}

impl SidecarCache {
    /// The first sidecar in the file's folder, or a folder above it up to and
    /// including `source_root`, whose text names the file (same walk as the
    /// one-game Rename). Sheets in `exclude` (the file's own disc set, which
    /// moves with it) are skipped.
    fn referencing(
        &mut self,
        source: &Path,
        source_root: &Path,
        exclude: Option<&BTreeSet<PathBuf>>,
    ) -> Result<Option<PathBuf>, String> {
        let Some(name) = source.file_name() else {
            return Ok(None);
        };
        let name = name.to_string_lossy().to_lowercase();
        let mut folder = source.parent();
        while let Some(dir) = folder {
            let listed = self
                .folders
                .entry(dir.to_path_buf())
                .or_insert_with(|| folder_sidecars(dir));
            match listed {
                Err(reason) => return Err(reason.clone()),
                Ok(found) => {
                    if let Some((path, _)) = found.iter().find(|(path, text)| {
                        path != source
                            && !exclude.is_some_and(|own| own.contains(path))
                            && text.contains(&name)
                    }) {
                        return Ok(Some(path.clone()));
                    }
                }
            }
            if dir == source_root || !dir.starts_with(source_root) {
                break;
            }
            folder = dir.parent();
        }
        Ok(None)
    }
}

/// Files of disc sets an earlier operation left not whole (read from the
/// journals in `journal_dir`, located on disk), with the set they belong to.
/// An unreadable journal folder yields nothing here; Apply cannot run
/// without that folder anyway.
fn split_disc_set_files(journal_dir: &Path) -> std::collections::BTreeMap<PathBuf, SplitSetLock> {
    if journal_dir.as_os_str().is_empty() {
        return std::collections::BTreeMap::new();
    }
    let (journals, _unreadable) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    split_set_locks(&journals)
}

/// As [`split_disc_set_files`], but fails closed: History that cannot be
/// read completely refuses, because a split set in it cannot be ruled out.
fn split_disc_set_files_or_refuse(
    journal_dir: &Path,
) -> Result<std::collections::BTreeMap<PathBuf, SplitSetLock>, String> {
    let (journals, problems) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    if let Some(problem) = problems.first() {
        let more = match problems.len() {
            1 => String::new(),
            n => format!(" (and {} more)", n - 1),
        };
        return Err(format!(
            "A History record could not be read: {problem}{more}. It may record a disc set an earlier operation left in two places, so nothing is moved until every History record can be read. Open History to see which record is affected; the records are files in {}. Nothing was changed.",
            journal_dir.display()
        ));
    }
    Ok(split_set_locks(&journals))
}

/// For moves outside Bulk Rename (Folder platform check): refuses if any of
/// `paths` (files to move, and where they would go) belongs to a disc set an
/// earlier operation left not whole, or if History cannot be read.
pub fn refuse_split_disc_set_paths<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
    journal_dir: &Path,
) -> Result<(), String> {
    let files = split_disc_set_files_or_refuse(journal_dir)?;
    for path in paths {
        if let Some(lock) = files.get(path) {
            return Err(format!(
                "{}: {} Nothing was changed.",
                path.display(),
                lock.reason()
            ));
        }
    }
    Ok(())
}

/// For whole-folder moves: refuses if a file of a disc set an earlier
/// operation left not whole is inside `source` or `destination`, or if
/// History cannot be read.
pub fn refuse_split_disc_sets_in_folders(
    source: &Path,
    destination: &Path,
    journal_dir: &Path,
) -> Result<(), String> {
    let files = split_disc_set_files_or_refuse(journal_dir)?;
    if let Some((path, lock)) = files
        .iter()
        .find(|(path, _)| path.starts_with(source) || path.starts_with(destination))
    {
        return Err(format!(
            "{} was not moved: {}: {} Nothing was changed.",
            source.display(),
            path.display(),
            lock.reason()
        ));
    }
    Ok(())
}

/// Blocks, in any mode, every file of a disc set an earlier operation left
/// not whole. Returns how many rows were blocked.
pub fn block_split_disc_sets(plan: &mut OrganisationPlan, journal_dir: &Path) -> usize {
    let files = split_disc_set_files(journal_dir);
    if files.is_empty() {
        return 0;
    }
    let mut blocked = 0;
    for entry in &mut plan.entries {
        if let Some(lock) = files.get(&entry.source_path)
            && entry.status != OrganisationStatus::Blocked
        {
            entry.status = OrganisationStatus::Blocked;
            entry.reason = Some(lock.reason());
            blocked += 1;
        }
    }
    blocked
}

/// At Apply, read fresh: refuses the whole Apply if an approved file belongs
/// to a disc set an earlier operation left not whole.
pub fn refuse_split_disc_sets(
    plan: &OrganisationPlan,
    approved: &BTreeSet<String>,
    journal_dir: &Path,
) -> Result<(), String> {
    let files = split_disc_set_files(journal_dir);
    for entry in &plan.entries {
        if approved.contains(entry.source_path.to_string_lossy().as_ref())
            && let Some(lock) = files.get(&entry.source_path)
        {
            return Err(format!(
                "{}: {} Nothing was changed.",
                entry.source_path.display(),
                lock.reason()
            ));
        }
    }
    Ok(())
}

/// How long one read of what RetroArch has open serves a Bulk Rename run.
pub const RETROARCH_RECHECK: std::time::Duration = std::time::Duration::from_secs(10);

/// O8 during a long Bulk Rename: the gate for
/// [`HoldBack`](crate::dat::rename_apply::executor::HoldBack). A game file
/// that RetroArch has loaded and that has no RetroArch save is held back with
/// the reason; the rest carry on. What RetroArch has open is read again at
/// most every [`RETROARCH_RECHECK`] (one process scan, never one per game).
/// Saves renamed in the same run (`save_sources`) and games with saves are
/// never held back alone: a game and its saves move together.
pub fn first_save_gate(
    locations: RetroArchSaveLocations,
    save_sources: BTreeSet<String>,
) -> crate::dat::rename_apply::executor::HoldBackGate {
    first_save_gate_with(
        locations,
        save_sources,
        RETROARCH_RECHECK,
        Box::new(|| {
            let running = crate::retroarch_playlist_relink::retroarch_is_running();
            let open = if running {
                crate::retroarch_playlist_relink::retroarch_open_paths().1
            } else {
                Vec::new()
            };
            (running, open)
        }),
    )
}

/// One look at RetroArch: whether it runs, and the files it has open.
pub type RetroArchScan = Box<dyn FnMut() -> (bool, Vec<PathBuf>)>;

/// [`first_save_gate`] with its scan and interval given (tests).
pub fn first_save_gate_with(
    mut locations: RetroArchSaveLocations,
    save_sources: BTreeSet<String>,
    interval: std::time::Duration,
    mut scan: RetroArchScan,
) -> crate::dat::rename_apply::executor::HoldBackGate {
    let mut read_at = std::time::Instant::now();
    Box::new(move |entry| {
        // A disc set is never held back for this.
        if crate::database::organisation_paths::disc_set_of(entry).is_some() {
            return None;
        }
        if read_at.elapsed() >= interval {
            (locations.retroarch_running, locations.retroarch_open) = scan();
            read_at = std::time::Instant::now();
        }
        if save_sources.contains(entry.source_path.to_string_lossy().as_ref()) {
            return None;
        }
        let source = entry.source_path.as_path();
        if locations.retroarch_has(&[source])
            != crate::retroarch_playlist_relink::RetroArchHas::Loaded
        {
            return None;
        }
        // Loaded: only a game with no save yet is held back (its saves, if
        // any, are in this run and move with it).
        match super::game_rename::find_retroarch_saves(source, &locations) {
            Ok(saves) if saves.is_empty() => {
                super::game_rename::first_save_check(source, &entry.destination_path, &locations)
                    .err()
            }
            Ok(_) => None,
            Err(reason) => Some(reason),
        }
    })
}

/// In the preview: every row whose new name is one an unfinished Undo still
/// needs is Blocked with the reason (the rest go on). Returns the run's one
/// notice about damaged History records, if any. History that cannot be
/// reached refuses.
pub fn block_reserved_names(
    plan: &mut OrganisationPlan,
    journal_dir: &Path,
) -> Result<Option<String>, String> {
    let reserved = super::game_rename::ReservedNames::read(journal_dir)?;
    for entry in &mut plan.entries {
        if entry.status == OrganisationStatus::Blocked {
            continue;
        }
        if let Some(why) = reserved.conflict(&entry.source_path, &entry.destination_path) {
            entry.status = OrganisationStatus::Blocked;
            entry.reason = Some(why);
        }
    }
    // A disc set stays whole: its other files wait with it.
    super::disc_sets::hold_disc_sets_together(&mut plan.entries);
    Ok(reserved.damaged_notice())
}

/// As [`block_reserved_names`], for a plan of the older DAT rename page.
/// History that cannot be reached blocks every row with that reason. Returns
/// the one notice about damaged History records, if any.
pub fn block_reserved_proposals(
    plan: &mut crate::dat::rename_plan::RenamePlan,
    journal_dir: &Path,
) -> Option<String> {
    use crate::dat::rename_plan::{ProposalState, RenamePlanCounts};
    let reserved = super::game_rename::ReservedNames::read(journal_dir);
    for proposal in &mut plan.proposals {
        let Some(name) = proposal.proposed_basename.as_deref() else {
            continue;
        };
        if !proposal.actionable {
            continue;
        }
        let why = match &reserved {
            Ok(names) => names.conflict(
                &proposal.source_path,
                &proposal.source_path.with_file_name(name),
            ),
            Err(why) => Some(why.clone()),
        };
        if let Some(why) = why {
            proposal.state = ProposalState::Blocked;
            proposal.actionable = false;
            proposal.blockers.push(why);
        }
    }
    plan.counts = RenamePlanCounts::from_proposals(&plan.proposals);
    reserved.ok()?.damaged_notice()
}

/// The game each of `entries` belongs to; a file of a disc set, and a save of
/// one, belongs to the whole set (its lead).
fn game_or_set_of(
    entries: &[crate::dat::rename_apply::model::TransactionEntry],
) -> impl Fn(&crate::dat::rename_apply::model::TransactionEntry) -> PathBuf + use<> {
    use crate::database::organisation_paths::disc_set_of;
    let sets: HashMap<PathBuf, PathBuf> = entries
        .iter()
        .filter_map(|entry| Some((entry.source_path.clone(), disc_set_of(entry)?.into())))
        .collect();
    move |entry| {
        let key = super::game_rename::game_key_of(entry);
        sets.get(&key).cloned().unwrap_or(key)
    }
}

/// For the result: the first game (or disc set) this run held back, with
/// why, and how many more there are.
pub fn held_back_line(transaction: &crate::dat::rename_apply::RenameTransaction) -> Option<String> {
    let key_of = game_or_set_of(&transaction.entries);
    let mut first = None;
    let mut games = BTreeSet::new();
    for entry in &transaction.entries {
        if entry.state == crate::dat::rename_apply::model::EntryState::Skipped
            && let Some(why) = &entry.failure_reason
        {
            let key = key_of(entry);
            first.get_or_insert_with(|| (key.clone(), why));
            games.insert(key);
        }
    }
    let (game, why) = first?;
    let more = match games.len() - 1 {
        0 => String::new(),
        n => format!(" And {n} more."),
    };
    let name = game.file_name().unwrap_or_default().to_string_lossy();
    Some(format!("Left as it was: {name}. {why}{more}"))
}

/// The [`HoldBack`](crate::dat::rename_apply::executor::HoldBack) gate of
/// every rename and move of `entries`: a game (with its saves; a disc set
/// whole) that would take a name an unfinished Undo needs is held back with
/// the reason and the rest go on. History is asked when the game's turn
/// comes, so an Undo that starts during a long run counts; the answer then
/// stays for all of that game's files, so it is never split. `then` is
/// another gate, asked after it.
pub fn reserved_names_gate(
    mut watch: super::game_rename::ReservedWatch,
    entries: &[crate::dat::rename_apply::model::TransactionEntry],
    mut then: Option<crate::dat::rename_apply::executor::HoldBackGate>,
) -> crate::dat::rename_apply::executor::HoldBackGate {
    use crate::database::organisation_paths::disc_set_of;
    let key_of = game_or_set_of(entries);
    let mut moves: HashMap<PathBuf, Vec<(PathBuf, PathBuf)>> = HashMap::new();
    let mut leads = BTreeSet::new();
    for entry in entries {
        let key = key_of(entry);
        if disc_set_of(entry).is_some() {
            leads.insert(key.clone());
        }
        moves
            .entry(key)
            .or_default()
            .push((entry.source_path.clone(), entry.destination_path.clone()));
    }
    let mut decided: HashMap<PathBuf, Option<String>> = HashMap::new();
    Box::new(move |entry| {
        let key = key_of(entry);
        let why = match decided.get(&key) {
            Some(why) => why.clone(),
            None => {
                let why = match watch.current() {
                    Ok(reserved) => moves
                        .get(&key)
                        .and_then(|moves| {
                            moves
                                .iter()
                                .find_map(|(from, to)| reserved.conflict(from, to))
                        })
                        .map(|why| match key.file_name() {
                            Some(lead) if leads.contains(&key) => format!(
                                "{why} It belongs to the disc set {}, which stays together, so none of it was changed.",
                                lead.to_string_lossy()
                            ),
                            _ => why,
                        }),
                    Err(why) => Some(why),
                };
                decided.insert(key, why.clone());
                why
            }
        };
        why.or_else(|| then.as_mut().and_then(|gate| gate(entry)))
    })
}
