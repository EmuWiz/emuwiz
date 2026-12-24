//! Planning and preview of one game's relocation. Read-only: planning
//! hashes only the files being moved (no library rehash), reads the
//! catalogue, and builds the immutable plan whose digest the user approves.
//!
//! A game is whole: picking a CUE, GDI or M3U brings everything it names,
//! and progress RetroArch keeps beside the game file goes with it. Nothing
//! else is inferred from a file name: discs that only look like the same
//! game's other discs are reported, and the person includes them.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::engine;
use super::graph::{self, Verdict};
use super::journal;
use super::model::*;
use super::shape::{self, Moving};
use crate::Database;
use crate::dat::rename_apply::identity::capture_identity;
use crate::dat::rename_apply::model::RenameTransaction;
use crate::dat::rom_organisation::game_rename::{
    RetroArchSaveLocations, claimed_by_another_game, find_retroarch_saves_for_move,
    other_library_stems,
};
use crate::database::organisation_paths;
use crate::retroarch_playlist_relink::RetroArchHas;

pub(crate) fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// What the user is shown before approving.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preview {
    pub source: PathBuf,
    pub destination: PathBuf,
    /// Present only when there are no blockers.
    pub plan: Option<Plan>,
    /// SHA-256 of the canonical plan bytes; apply requires exactly this.
    pub digest: Option<String>,
    pub blockers: Vec<String>,
    pub effects: Vec<String>,
    pub dependencies: Option<Verdict>,
    pub strategy: Option<Strategy>,
    /// Every file that moves, the lead first.
    #[serde(default)]
    pub files: Vec<PathBuf>,
    /// Files in the same folder whose names say they are the same game's
    /// other discs. They block the move until they are included.
    #[serde(default)]
    pub other_discs: Vec<PathBuf>,
}

use super::shape::plain_absolute;

/// Plans moving the game `source` (a loose file, or the CUE/GDI/M3U of a
/// set, which moves whole) into the folder `destination_dir`, keeping its
/// names. Both must lie in enabled, registered `games` library roots in `db`.
pub fn plan_relocation(db: &Database, source: &Path, destination_dir: &Path) -> Preview {
    plan_relocation_of(db, &[source.to_path_buf()], destination_dir)
}

/// As [`plan_relocation`], for a game of several files picked together (its
/// discs): all of them move in one transaction, or none does.
pub fn plan_relocation_of(db: &Database, sources: &[PathBuf], destination_dir: &Path) -> Preview {
    plan_with(
        db,
        sources,
        destination_dir,
        None,
        &RetroArchSaveLocations::discover(),
    )
}

/// This crate's unit tests only: plans for scratch roots `authority`
/// created, under its test filesystem policy.
#[cfg(test)]
pub(crate) fn plan_relocation_scratch(
    db: &Database,
    source: &Path,
    destination_dir: &Path,
    authority: &super::authority::ScratchAuthority,
) -> Preview {
    plan_relocation_scratch_of(
        db,
        &[source.to_path_buf()],
        destination_dir,
        Some(authority),
        &RetroArchSaveLocations::default(),
    )
}

/// This crate's unit tests only. No authority means a Production plan.
#[cfg(test)]
pub(crate) fn plan_relocation_scratch_of(
    db: &Database,
    sources: &[PathBuf],
    destination_dir: &Path,
    authority: Option<&super::authority::ScratchAuthority>,
    saves: &RetroArchSaveLocations,
) -> Preview {
    plan_with(db, sources, destination_dir, authority, saves)
}

fn plan_with(
    db: &Database,
    sources: &[PathBuf],
    destination_dir: &Path,
    authority: Option<&super::authority::ScratchAuthority>,
    saves: &RetroArchSaveLocations,
) -> Preview {
    let mut preview = Preview {
        source: sources.first().cloned().unwrap_or_default(),
        destination: PathBuf::new(),
        plan: None,
        digest: None,
        blockers: Vec::new(),
        effects: Vec::new(),
        dependencies: None,
        strategy: None,
        files: Vec::new(),
        other_discs: Vec::new(),
    };
    let built = build(db, sources, destination_dir, authority, saves, &mut preview);
    // The preview says it too: a game on a name an unfinished Undo needs.
    if let Ok(plan) = &built {
        let moves: Vec<(PathBuf, PathBuf)> = plan
            .members()
            .map(|m| {
                (
                    m.source_path.to_path_buf(),
                    m.destination_path.to_path_buf(),
                )
            })
            .collect();
        match refuse_reserved_names(&plan.catalogue, &moves) {
            Ok(notice) => preview.effects.extend(notice),
            Err(why) => preview.blockers.push(why),
        }
    }
    match built {
        Ok(plan) if preview.blockers.is_empty() => {
            preview.digest = Some(engine::plan_digest(&plan));
            preview.plan = Some(plan);
        }
        Ok(_) => {}
        Err(blocker) => preview.blockers.push(blocker),
    }
    preview
}

/// One file the move includes, before its identity is captured.
struct Picked {
    path: PathBuf,
    role: CompanionRole,
    /// The sheet (or picked file) this file moves with, for the catalogue
    /// binding; its own path for the sheet itself.
    lead: PathBuf,
    /// Part of a set of several files.
    set: bool,
}

/// The whole game the picked files are: each one's package, every file once.
fn whole_game(sources: &[PathBuf]) -> Result<Vec<Picked>, String> {
    use crate::game_package::{self, PackageResolver, PackageShape};
    let mut resolver = PackageResolver::new();
    let mut out: Vec<Picked> = Vec::new();
    for source in sources {
        let package = resolver.package_of(source)?;
        let set = match &package.shape {
            PackageShape::GameFolder => {
                return Err("a game that is a whole folder is not moved by this tool".into());
            }
            PackageShape::SingleFile => false,
            PackageShape::FileSet { .. } => true,
        };
        for path in package.paths() {
            if out.iter().any(|p| p.path == path) {
                continue;
            }
            // A track belongs to the sheet that names it, a sheet to itself.
            let mut lead = package.lead.clone();
            if set && game_package::is_descriptor(&path) {
                lead.clone_from(&path);
            } else if let Some(sheet) = package.paths().into_iter().find(|s| {
                game_package::is_descriptor(s)
                    && *s != package.lead
                    && game_package::descriptor_references(s).is_ok_and(|t| t.contains(&path))
            }) {
                lead = sheet;
            }
            out.push(Picked {
                path,
                role: CompanionRole::Media,
                lead,
                set,
            });
        }
    }
    Ok(out)
}

/// Files beside `picked` that name themselves another disc, disk or tape of
/// the same title. A name is only a reason to ask, never to move a file.
fn other_discs(folder: &Path, picked: &[Picked]) -> Result<Vec<PathBuf>, String> {
    use crate::media_set::{family_for_format, filename_evidence};
    let claim = |path: &Path| {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        let evidence =
            filename_evidence(path.file_stem()?.to_str()?, family_for_format(&extension));
        let ordinal = evidence.ordinal?;
        Some((extension, evidence.title, evidence.variant, ordinal))
    };
    let ours: Vec<_> = picked.iter().filter_map(|p| claim(&p.path)).collect();
    if ours.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(folder).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if picked.iter().any(|p| p.path == path)
            || !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file())
        {
            continue;
        }
        if let Some(theirs) = claim(&path)
            && ours
                .iter()
                .any(|o| (&o.0, &o.1, &o.2) == (&theirs.0, &theirs.1, &theirs.2) && o.3 != theirs.3)
        {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// Progress RetroArch keeps for the picked files. What lies beside the game
/// moves with it; what RetroArch finds by the game's file name in its own
/// folders keeps working; anything else blocks.
fn saved_progress(
    db: &Database,
    folder: &Path,
    destination_dir: &Path,
    picked: &[Picked],
    locations: &RetroArchSaveLocations,
    preview: &mut Preview,
) -> Vec<PathBuf> {
    if let Err(why) =
        crate::dat::rom_organisation::game_rename::refuse_move_while_save_drive_away(locations)
    {
        preview.blockers.push(why);
        return Vec::new();
    }
    let mut beside: Vec<PathBuf> = Vec::new();
    let mut elsewhere: Vec<PathBuf> = Vec::new();
    for p in picked {
        let found = match find_retroarch_saves_for_move(&p.path, locations) {
            Ok(found) => found,
            Err(why) => {
                preview.blockers.push(why);
                continue;
            }
        };
        for save in found {
            if picked.iter().any(|q| q.path == save)
                || beside.contains(&save)
                || elsewhere.contains(&save)
            {
                continue;
            }
            if save.parent() == Some(folder) {
                // Another game here could own the save.
                let moving: Vec<&Path> = picked.iter().map(|q| q.path.as_path()).collect();
                let owner = other_owner(db, &p.path, folder, &moving, std::slice::from_ref(&save));
                match owner {
                    Ok(None) => {}
                    Ok(Some((other, _))) => preview.blockers.push(format!(
                        "{} is saved progress that another game in this folder may own ({})",
                        save.display(),
                        other.display()
                    )),
                    Err(why) => preview.blockers.push(why),
                }
                beside.push(save);
                continue;
            }
            if save.starts_with(folder) {
                preview.blockers.push(format!(
                    "{} is saved progress in a folder inside the game's folder; it would be left behind",
                    save.display()
                ));
                continue;
            }
            if kept_by_folder_name(&save, folder, destination_dir) {
                preview.blockers.push(format!(
                    "RetroArch keeps progress by this name in a folder named after a game's folder ({}); choose a \
                     destination folder with the same name as now ({}) so this game keeps its own",
                    save.display(),
                    folder
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ));
            }
            elsewhere.push(save);
        }
    }
    if !beside.is_empty() && locations.retroarch_running {
        preview.blockers.push(
            "RetroArch is running and may be writing this game's progress; close it first".into(),
        );
    }
    // No save yet (O8): a first save RetroArch writes on exit would land in
    // the old folder. Only the game RetroArch has loaded is refused.
    if beside.is_empty() && locations.retroarch_running {
        let games: Vec<&Path> = picked.iter().map(|p| p.path.as_path()).collect();
        match first_save_risk(&games, locations) {
            RetroArchHas::Loaded => preview.blockers.push(FIRST_SAVE_LOADED.into()),
            RetroArchHas::CannotTell => preview.effects.push(FIRST_SAVE_MAYBE.into()),
            RetroArchHas::NotRunning => {}
        }
    }
    if !elsewhere.is_empty() {
        preview.effects.push(format!(
            "{} RetroArch save file(s) stay where they are: RetroArch finds them by the game's file name, which does not change",
            elsewhere.len()
        ));
    }
    beside.sort();
    beside
}

/// Why moving files named like `path` into `destination_dir` would mix up
/// saved progress: RetroArch finds it by the game's file name, so a save
/// already there would become this game's, and a game there whose save names
/// include one this game brings would share it.
fn save_conflicts(
    db: &Database,
    path: &Path,
    destination_dir: &Path,
    moving: &[&Path],
    brings: &[PathBuf],
) -> Result<Vec<String>, String> {
    let name = path.file_name().ok_or("the source has no file name")?;
    let here = destination_dir.join(name);
    let mut why: Vec<String> =
        find_retroarch_saves_for_move(&here, &RetroArchSaveLocations::default())?
            .into_iter()
            .filter(|save| !moving.contains(&save.as_path()))
            .map(|save| {
                format!(
                    "{} is saved progress already at the destination that this game would use",
                    save.display()
                )
            })
            .collect();
    if let Some((other, save)) = other_owner(db, path, destination_dir, moving, brings)? {
        why.push(format!(
            "{} at the destination would share this game's saved progress ({})",
            other.display(),
            save.display()
        ));
    }
    Ok(why)
}

/// A game of the library in `folder`, other than those moving, that RetroArch
/// could also load one of `saves` for: the same name, or a longer one
/// (`Gradius Vol.2` beside `Gradius Vol`).
pub(crate) fn other_owner(
    db: &Database,
    path: &Path,
    folder: &Path,
    moving: &[&Path],
    saves: &[PathBuf],
) -> Result<Option<(PathBuf, PathBuf)>, String> {
    if saves.is_empty() {
        return Ok(None);
    }
    let stem = path.file_stem().ok_or("the source has no file name")?;
    // The same name: any library entry whose file is here, whether or not a
    // scan has seen it since it came back.
    for entry in std::fs::read_dir(folder).map_err(|e| e.to_string())? {
        let other = entry.map_err(|e| e.to_string())?.path();
        if other.file_stem() == Some(stem)
            && !moving.contains(&other.as_path())
            && db
                .find_archive_id_by_absolute_path(&other)
                .map_err(|e| e.to_string())?
                .is_some()
        {
            return Ok(Some((other, saves[0].clone())));
        }
    }
    let stem = stem.to_string_lossy().into_owned();
    let others: Vec<_> = other_library_stems(db, path, &stem)?
        .into_iter()
        .filter(|(other, _)| other.parent() == Some(folder) && !moving.contains(&other.as_path()))
        .collect();
    Ok(saves.iter().find_map(|save| {
        let name = save.file_name()?.to_string_lossy();
        claimed_by_another_game(&others, &stem, &name)
            .map(|other| (other.to_path_buf(), save.clone()))
    }))
}

/// Whether RetroArch keeps `save` in a folder named after the game's folder,
/// before or after the move, when that name changes.
pub(crate) fn kept_by_folder_name(save: &Path, folder: &Path, destination_dir: &Path) -> bool {
    let (old, new) = (folder.file_name(), destination_dir.file_name());
    old != new
        && save
            .ancestors()
            .skip(1)
            .take(2)
            .any(|a| a.file_name() == old || a.file_name() == new)
}

/// Refusal: RetroArch has this game loaded and it has no save yet.
pub(crate) const FIRST_SAVE_LOADED: &str = "RetroArch has this game open and it has no save yet: a first save it writes when you quit would stay in the old folder. Quit the game in RetroArch first";

/// Notice: RetroArch is open, and EmuWiz cannot tell which game it has.
pub(crate) const FIRST_SAVE_MAYBE: &str = "RetroArch was open. If you were playing this game, quit it in RetroArch, then check that its save is beside the game in the new folder";

/// Whether a first save of `games` could land beside them in the old folder
/// while RetroArch has them: only where a RetroArch profile keeps a first
/// save beside the game (decided per profile from its `savefile_directory`).
pub(crate) fn first_save_risk(games: &[&Path], locations: &RetroArchSaveLocations) -> RetroArchHas {
    if !locations.first_save_beside {
        return RetroArchHas::NotRunning;
    }
    locations.retroarch_has(games)
}

/// Undo notice (O8): RetroArch is open, and EmuWiz cannot tell which game.
pub(crate) const FIRST_SAVE_MAYBE_UNDO: &str = "RetroArch was open. If you were playing this game, quit it in RetroArch, then check that its save is beside the game in its old folder";

/// Owner rule (2026-12-22) for a move's Undo: saved progress made beside the
/// game at its new place since the move goes back with it, every part or
/// none, when RetroArch is closed and the save is certainly this game's (no
/// other library game in either folder could own it, nothing at its old
/// place). The saves become members of the Undo plan, so the same journal,
/// checks and Recover cover the game and its saves together. `Err` (the
/// game stays where it is, both files kept, the move stays in History) when
/// that cannot be done safely, with the reason.
pub(crate) fn newer_saves_to_carry(plan: &Plan) -> Result<Vec<Companion>, String> {
    let locations = save_locations();
    crate::dat::rom_organisation::game_rename::refuse_undo_while_save_drive_away(
        &locations, false,
    )?;
    let known: Vec<&Path> = plan
        .members()
        .flat_map(|m| [m.source_path.as_path(), m.destination_path.as_path()])
        .collect();
    let mut carry = Vec::new();
    let mut since_names = Vec::new();
    let moving: Vec<&Path> = plan
        .members()
        .map(|m| m.destination_path.as_path())
        .collect();
    for m in plan.members() {
        let (Some(new_folder), Some(old_folder)) =
            (m.destination_path.parent(), m.source_path.parent())
        else {
            return Err("a file of the move has no folder".into());
        };
        let since: Vec<PathBuf> = find_retroarch_saves_for_move(m.destination_path, &locations)?
            .into_iter()
            .filter(|save| !known.contains(&save.as_path()))
            .filter(|save| {
                save.starts_with(new_folder) || kept_by_folder_name(save, new_folder, old_folder)
            })
            .collect();
        if since.is_empty() {
            continue;
        }
        since_names.extend(since.iter().map(|save| save.display().to_string()));
        let kept = |why: String| {
            format!(
                "{why} Saved progress made since the move ({}) is kept where it is, nothing is overwritten, and the move stays in History so you can Undo it later.",
                since_names.join(", ")
            )
        };
        if locations.retroarch_running {
            return Err(kept(
                "RetroArch is running and may be writing this game's progress; close it first."
                    .into(),
            ));
        }
        if plan.strategy != Strategy::AtomicRename {
            return Err(kept(
                "This game was moved to another drive, and Undo cannot yet take saves made since back across drives. Move the game back instead (the move brings its save along).".into(),
            ));
        }
        let database = Database::open_read_only(&plan.catalogue)
            .map_err(|e| kept(format!("The library cannot be read ({e}).")))?;
        for (game, folder) in [
            (m.destination_path, new_folder),
            (m.source_path, old_folder),
        ] {
            if let Some((other, save)) =
                other_owner(&database, game, folder, &moving, &since).map_err(&kept)?
            {
                return Err(kept(format!(
                    "{} could also own {}, so it is not certainly this game's.",
                    other.display(),
                    save.display()
                )));
            }
        }
        for save in since {
            if save.parent() != Some(new_folder) {
                return Err(kept(format!(
                    "{} is kept in a folder named after the game's folder, which Undo cannot rename.",
                    save.display()
                )));
            }
            let name = save.file_name().ok_or("a save has no file name")?;
            let back = old_folder.join(name);
            if std::fs::symlink_metadata(&back).is_ok() {
                return Err(kept(format!(
                    "{} already exists, and an existing save is never overwritten.",
                    back.display()
                )));
            }
            if !std::fs::symlink_metadata(&save).is_ok_and(|meta| meta.is_file()) {
                return Err(kept(format!("{} is not a plain file.", save.display())));
            }
            let identity = capture_identity(&save)
                .map_err(|e| kept(format!("{} cannot be read ({e}).", save.display())))?;
            carry.push(Companion {
                source_path: back,
                destination_path: save,
                source_identity: identity.clone(),
                role: CompanionRole::Save,
                catalogue_binding: None,
                retired_path: None,
                published_identity: Some(identity),
            });
        }
    }
    Ok(carry)
}

/// Undo (O8), checked on the Undo plan itself (which already carries the
/// newer saves it takes back): never while RetroArch may write a save the
/// Undo takes, never while RetroArch has the game loaded, and never with a
/// save made since that the plan does not take (it would be left behind).
/// `Ok(Some(notice))` when RetroArch is open and cannot be read.
pub(crate) fn no_progress_made_since_move(plan: &Plan) -> Result<Option<&'static str>, String> {
    let locations = save_locations();
    crate::dat::rom_organisation::game_rename::refuse_undo_while_save_drive_away(
        &locations, false,
    )?;
    let known: Vec<&Path> = plan
        .members()
        .flat_map(|m| [m.source_path.as_path(), m.destination_path.as_path()])
        .collect();
    let mut notice = None;
    if locations.retroarch_running {
        // Undo takes back the saves the move brought: as the move, never
        // while RetroArch may be writing them.
        let mut brings_saves = false;
        for m in plan.members() {
            brings_saves |= find_retroarch_saves_for_move(m.destination_path, &locations)?
                .iter()
                .any(|save| known.contains(&save.as_path()));
        }
        if brings_saves {
            return Err(
                "RetroArch is running and may be writing this game's progress; close it first"
                    .into(),
            );
        }
        let games: Vec<&Path> = plan
            .members()
            .map(|m| m.destination_path.as_path())
            .collect();
        match first_save_risk(&games, &locations) {
            RetroArchHas::Loaded => {
                return Err(
                    "RetroArch has this game open: a save it writes when you quit would stay in the new folder after Undo. Quit the game in RetroArch first".into(),
                );
            }
            RetroArchHas::CannotTell => notice = Some(FIRST_SAVE_MAYBE_UNDO),
            RetroArchHas::NotRunning => {}
        }
    }
    for m in plan.members() {
        let (Some(new_folder), Some(old_folder)) =
            (m.destination_path.parent(), m.source_path.parent())
        else {
            return Err("a file of the move has no folder".into());
        };
        if let Some(save) = find_retroarch_saves_for_move(m.destination_path, &locations)?
            .into_iter()
            .filter(|save| !known.contains(&save.as_path()))
            .find(|save| {
                save.starts_with(new_folder) || kept_by_folder_name(save, new_folder, old_folder)
            })
        {
            return Err(format!(
                "{} is saved progress made since Undo was prepared. Nothing was changed: press Undo again so it takes this save back too",
                save.display()
            ));
        }
    }
    Ok(notice)
}

pub(crate) fn save_locations() -> RetroArchSaveLocations {
    // Unit tests never read this machine's RetroArch.
    #[cfg(test)]
    return TEST_SAVE_LOCATIONS.with(|l| l.borrow().clone());
    #[cfg(not(test))]
    RetroArchSaveLocations::discover()
}

#[cfg(test)]
thread_local!(pub(crate) static TEST_SAVE_LOCATIONS: std::cell::RefCell<RetroArchSaveLocations> =
    std::cell::RefCell::new(RetroArchSaveLocations::default()));

/// Whether every save of the game that the move must bring is one the plan
/// moves: the game may have been played since the preview, or between an
/// interruption and Recover.
pub(crate) fn no_new_saved_progress(plan: &Plan) -> Result<(), String> {
    new_saved_progress(plan, &save_locations()).map(|_| ())
}

/// As [`no_new_saved_progress`]; each member's saves that move.
fn new_saved_progress(
    plan: &Plan,
    locations: &RetroArchSaveLocations,
) -> Result<Vec<Vec<PathBuf>>, String> {
    crate::dat::rom_organisation::game_rename::refuse_move_while_save_drive_away(locations)?;
    let known: Vec<&Path> = plan
        .members()
        .flat_map(|m| [m.source_path.as_path(), m.destination_path.as_path()])
        .collect();
    let mut brought = Vec::new();
    for m in plan.members() {
        let (Some(folder), Some(destination)) =
            (m.source_path.parent(), m.destination_path.parent())
        else {
            return Err("a file of the plan has no folder".into());
        };
        let (moves, rest): (Vec<_>, Vec<_>) =
            find_retroarch_saves_for_move(m.source_path, locations)?
                .into_iter()
                .partition(|save| known.contains(&save.as_path()));
        if let Some(save) = rest
            .iter()
            .find(|save| save.starts_with(folder) || kept_by_folder_name(save, folder, destination))
        {
            return Err(format!(
                "{} is saved progress made since planning; regenerate the plan",
                save.display()
            ));
        }
        brought.push(moves);
    }
    Ok(brought)
}

/// Whether the saved progress a plan moves is still all of it, and still only
/// this game's.
pub(crate) fn saved_progress_is_current(db: &Database, plan: &Plan) -> Result<(), String> {
    let locations = save_locations();
    let moving: Vec<&Path> = plan.members().map(|m| m.source_path.as_path()).collect();
    let brought = new_saved_progress(plan, &locations)?;
    // Directly before the first write: no file of this game, nor a save it
    // brings, takes a name an Undo that did not finish still needs.
    let mut moves: Vec<(PathBuf, PathBuf)> = Vec::new();
    for (m, brings) in plan.members().zip(&brought) {
        moves.push((
            m.source_path.to_path_buf(),
            m.destination_path.to_path_buf(),
        ));
        if let Some(destination) = m.destination_path.parent() {
            for save in brings {
                if let Some(name) = save.file_name() {
                    moves.push((save.clone(), destination.join(name)));
                }
            }
        }
    }
    refuse_reserved_names(&plan.catalogue, &moves)?;
    if locations.retroarch_running && brought.iter().all(Vec::is_empty) {
        let games: Vec<&Path> = plan.members().map(|m| m.source_path.as_path()).collect();
        if first_save_risk(&games, &locations) == RetroArchHas::Loaded {
            return Err(FIRST_SAVE_LOADED.into());
        }
    }
    for (m, brings) in plan.members().zip(&brought) {
        if !brings.is_empty() && locations.retroarch_running {
            return Err(
                "RetroArch is running and may be writing this game's progress; close it first"
                    .into(),
            );
        }
        let (Some(folder), Some(destination)) =
            (m.source_path.parent(), m.destination_path.parent())
        else {
            return Err("a file of the plan has no folder".into());
        };
        if let Some((other, save)) = other_owner(db, m.source_path, folder, &moving, brings)? {
            return Err(format!(
                "{} may be saved progress of {}; regenerate the plan",
                save.display(),
                other.display()
            ));
        }
        if let Some(why) = save_conflicts(db, m.source_path, destination, &moving, brings)?.pop() {
            return Err(format!("{why}; regenerate the plan"));
        }
    }
    Ok(())
}

/// Refuses when one of `moves` would take a name an Undo that did not
/// finish still needs (History beside `catalogue`). A damaged History
/// record does not stop a move (its notice is returned, for the preview);
/// History that cannot be reached does.
pub(crate) fn refuse_reserved_names(
    catalogue: &Path,
    moves: &[(PathBuf, PathBuf)],
) -> Result<Option<String>, String> {
    let Some(profile) = catalogue.parent() else {
        return Err("the catalogue has no folder".into());
    };
    let dir = profile.join(crate::dat::rename_apply::journal::RENAME_TRANSACTIONS_DIRECTORY);
    let reserved = crate::dat::rom_organisation::game_rename::ReservedNames::read(&dir)?;
    for (from, to) in moves {
        if let Some(why) = reserved.conflict(from, to) {
            return Err(format!("{why} Nothing was moved."));
        }
    }
    Ok(reserved.damaged_notice())
}

fn build(
    db: &Database,
    sources: &[PathBuf],
    destination_dir: &Path,
    authority: Option<&super::authority::ScratchAuthority>,
    saves: &RetroArchSaveLocations,
    preview: &mut Preview,
) -> Result<Plan, String> {
    let first = sources.first().ok_or("no game was picked")?;
    if !sources.iter().all(|s| plain_absolute(s)) || !plain_absolute(destination_dir) {
        return Err("source and destination must be absolute, normalised paths".into());
    }
    let source_parent = first.parent().ok_or("the source has no folder")?;
    if sources.iter().any(|s| s.parent() != Some(source_parent)) {
        return Err("every file of a game must be in the same folder".into());
    }
    let real_parent =
        std::fs::canonicalize(source_parent).map_err(|e| format!("source folder: {e}"))?;
    if real_parent != source_parent {
        return Err("the source path passes through a symbolic link; give its real path".into());
    }
    let real_dest =
        std::fs::canonicalize(destination_dir).map_err(|e| format!("destination folder: {e}"))?;
    if real_dest != destination_dir {
        return Err(
            "the destination path passes through a symbolic link; give its real path".into(),
        );
    }
    for source in sources {
        let meta = std::fs::symlink_metadata(source).map_err(|e| format!("source: {e}"))?;
        if !meta.file_type().is_file() {
            return Err(
                "only a loose regular file can be relocated (not a link, folder or device)".into(),
            );
        }
    }
    if !std::fs::metadata(destination_dir)
        .map_err(|e| e.to_string())?
        .is_dir()
    {
        return Err("the destination is not a folder".into());
    }
    let into = |path: &Path| -> Result<PathBuf, String> {
        Ok(destination_dir.join(path.file_name().ok_or("the source has no file name")?))
    };
    preview.destination = into(first)?;
    if preview.destination == *first {
        return Err("the file is already in that folder".into());
    }
    let mut picked = whole_game(sources)?;
    preview.other_discs = other_discs(source_parent, &picked)?;
    for other in &preview.other_discs {
        preview.blockers.push(format!(
            "{} looks like another disc of this game; include it so the game stays whole",
            other.display()
        ));
    }
    let beside = saved_progress(db, source_parent, destination_dir, &picked, saves, preview);
    {
        let moving: Vec<&Path> = picked
            .iter()
            .map(|p| p.path.as_path())
            .chain(beside.iter().map(PathBuf::as_path))
            .collect();
        for p in &picked {
            let mut brings =
                find_retroarch_saves_for_move(&p.path, &RetroArchSaveLocations::default())?;
            brings.retain(|save| beside.contains(save));
            for why in save_conflicts(db, &p.path, destination_dir, &moving, &brings)? {
                if !preview.blockers.contains(&why) {
                    preview.blockers.push(why);
                }
            }
        }
    }
    for save in beside {
        if !std::fs::symlink_metadata(&save).is_ok_and(|m| m.is_file()) {
            preview
                .blockers
                .push(format!("{} is not a plain file", save.display()));
            continue;
        }
        picked.push(Picked {
            path: save,
            role: CompanionRole::Save,
            lead: first.clone(),
            set: true,
        });
    }
    // The plan's lead is the first file the library has a row for.
    let bound = |p: &Picked| {
        db.find_archive_id_by_absolute_path(&p.path)
            .is_ok_and(|id| id.is_some())
    };
    let lead = picked
        .iter()
        .position(|p| p.role == CompanionRole::Media && bound(p))
        .ok_or("the catalogue has no row for this game; scan it first")?;
    picked.swap(0, lead);
    let source = picked[0].path.clone();
    let destination = into(&source)?;
    preview.source.clone_from(&source);
    preview.destination.clone_from(&destination);
    preview.files = picked.iter().map(|p| p.path.clone()).collect();
    for p in &picked {
        if std::fs::symlink_metadata(into(&p.path)?).is_ok() {
            return Err(format!(
                "a file named {} already exists at the destination; nothing will be overwritten",
                p.path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ));
        }
    }
    let (sid, sroot, sbind, srole) = organisation_paths::catalogue_root(db, &source)?;
    let (did, droot, dbind, drole) = organisation_paths::catalogue_root(db, &destination)?;
    for (root, role) in [(&sroot, &srole), (&droot, &drole)] {
        if role != "games" {
            return Err(format!(
                "{} is a '{role}' library root; relocation is limited to game library roots",
                root.display()
            ));
        }
    }
    // Fail closed on any filesystem whose crash guarantees are not
    // established, and on paths that sit on a mount nested in their root.
    let mut filesystems = Vec::new();
    let mut fs_notes = Vec::new();
    let filesystem_policy = match authority {
        None => super::fscompat::FsPolicy::Production,
        Some(a) => {
            for root in [&sroot, &droot] {
                if let Err(e) = a.admits(root) {
                    preview.blockers.push(e);
                }
            }
            a.policy()
        }
    };
    let source_paths: Vec<&Path> = std::iter::once(source_parent)
        .chain(picked.iter().map(|p| p.path.as_path()))
        .collect();
    for (root, paths) in [(&sroot, source_paths), (&droot, vec![destination_dir])] {
        match super::fscompat::check_root(root, &paths, filesystem_policy) {
            Ok((facts, notes)) => {
                fs_notes.push(format!("filesystem: {}", facts.summary()));
                fs_notes.extend(notes);
                filesystems.push(facts);
            }
            Err(e) => preview.blockers.push(e),
        }
    }
    // The catalogue and its rollback journal live in the catalogue's
    // folder; retirement depends on that commit being durable, so its drive
    // meets the same policy (and is bound like the roots').
    match std::fs::canonicalize(db.path())
        .map_err(|e| e.to_string())
        .and_then(|c| {
            let dir = c
                .parent()
                .map(Path::to_path_buf)
                .ok_or("the catalogue has no folder")?;
            super::fscompat::check_path(&dir, filesystem_policy)
        }) {
        Ok((facts, notes)) => {
            fs_notes.push(format!("catalogue filesystem: {}", facts.summary()));
            fs_notes.extend(notes);
            filesystems.push(facts);
        }
        Err(e) => preview.blockers.push(format!("the catalogue's drive: {e}")),
    }
    let moving: Vec<&Path> = picked.iter().map(|p| p.path.as_path()).collect();
    let verdict = graph::relocation_verdict(&moving);
    preview.blockers.extend(verdict.blockers.iter().cloned());
    preview.dependencies = Some(verdict.clone());
    let mut declared = 0;
    for p in &picked {
        declared += organisation_paths::audited_set_dependencies(db, &p.path)?.len();
    }
    if declared != 0 {
        preview.blockers.push(format!(
            "the DAT audit records {declared} set dependenc{} (parent, BIOS, device or merged files) for this file; \
             arcade-style sets are not relocated",
            if declared == 1 { "y" } else { "ies" }
        ));
    }
    let txn_id = journal::new_txn_id().map_err(|e| e.to_string())?;

    // The shared catalogue move binding: validated now (row identity,
    // size/time, collisions, projections) and carried verbatim to apply.
    let mut entries = Vec::new();
    for p in &picked {
        let identity =
            capture_identity(&p.path).map_err(|e| format!("the source cannot be read: {e}"))?;
        let name = p.path.file_name().map(|n| n.to_string_lossy().into_owned());
        let mut entry = serde_json::json!({
            "source_path": p.path,
            "destination_path": into(&p.path)?,
            "original_basename": name,
            "proposed_basename": name,
            "identity": identity,
            "operation": { "kind": "rename_move" },
        });
        if p.set {
            entry[organisation_paths::COMPANION_KEY] =
                serde_json::json!({ "lead": p.lead.to_string_lossy() });
        }
        entries.push(entry);
    }
    let mut transaction: RenameTransaction = serde_json::from_value(serde_json::json!({
        "transaction_id": txn_id,
        "plan_generation": 0,
        "created_at_unix": now_unix(),
        "source_scan_root": sroot,
        "entries": entries,
    }))
    .map_err(|e| e.to_string())?;
    organisation_paths::bind(&mut transaction, db)?;
    let binding_of = |i: usize| {
        transaction.entries[i]
            .unknown
            .get(organisation_paths::CATALOGUE_BINDING_KEY)
            .cloned()
    };
    let identity = transaction.entries[0].identity.clone();
    let binding = binding_of(0).ok_or("the catalogue has no row for this file; scan it first")?;
    let catalogue = std::fs::canonicalize(db.path()).map_err(|e| e.to_string())?;

    let same_fs = std::fs::metadata(source_parent)
        .map_err(|e| e.to_string())?
        .dev()
        == std::fs::metadata(destination_dir)
            .map_err(|e| e.to_string())?
            .dev();
    let strategy = if same_fs {
        Strategy::AtomicRename
    } else {
        Strategy::CopyVerifyRetire
    };
    preview.strategy = Some(strategy);
    let members: Vec<Moving> = transaction
        .entries
        .iter()
        .enumerate()
        .map(|(i, e)| Moving {
            source: e.source_path.clone(),
            destination: e.destination_path.clone(),
            bound: binding_of(i).is_some(),
            released: false,
        })
        .collect();
    let (steps, pnr, retired) = shape::forward(strategy, &members, &sroot, &droot, &txn_id)?;
    let retired_path = retired[0].clone();
    let total: u64 = transaction
        .entries
        .iter()
        .map(|e| e.identity.size_bytes)
        .sum();
    if strategy == Strategy::CopyVerifyRetire {
        // The copy, and a margin for the folders and journal it needs.
        let needed = total.saturating_add(16 << 20);
        match crate::archive_workflow::available_bytes(destination_dir) {
            Ok(free) if free >= needed => {}
            Ok(free) => preview.blockers.push(format!(
                "the destination has {free} bytes free and this game needs {needed}"
            )),
            Err(e) => preview
                .blockers
                .push(format!("the destination's free space is unknown ({e})")),
        }
    }
    let companions: Vec<Companion> = transaction
        .entries
        .iter()
        .enumerate()
        .skip(1)
        .map(|(i, e)| Companion {
            source_path: e.source_path.clone(),
            destination_path: e.destination_path.clone(),
            source_identity: e.identity.clone(),
            role: picked[i].role,
            catalogue_binding: binding_of(i),
            retired_path: retired[i].clone(),
            published_identity: None,
        })
        .collect();
    let mut effects = vec![
        format!("the catalogue row for this game will name {}", destination.display()),
        "the game stays the same library entry (verified identity, system, editions, collections). A saved check that \
         is current goes with it once the moved file is proved byte-identical; any other saved check must be re-checked"
            .into(),
        "launcher playlists and databases outside EmuWiz (RetroArch, ES-DE, RomM) still name the old place, and \
         per-game emulator settings that name the file by path are not changed"
            .into(),
        "scan-run discovery records and MAME member evidence keep the path they observed, by design".into(),
    ];
    for c in &companions {
        effects.push(format!(
            "{} moves with it{}",
            c.source_path.display(),
            match c.role {
                CompanionRole::Media => "",
                CompanionRole::Save => " (saved progress)",
            }
        ));
    }
    match strategy {
        Strategy::AtomicRename => effects
            .push("same filesystem: an atomic no-overwrite rename of each file; no copy".into()),
        Strategy::CopyVerifyRetire => {
            effects.push(format!(
                "different filesystems ({} -> {}): copy to private staging, verify by full re-read, publish without overwrite",
                sbind.filesystem_name(),
                dbind.filesystem_name()
            ));
            effects.push(format!(
                "the original is never deleted: it is retained byte-for-byte in {}, where it still takes up its space",
                retired_path
                    .as_deref()
                    .and_then(Path::parent)
                    .unwrap_or(source_parent)
                    .display()
            ));
            effects.push(format!("needs {total} bytes free on the destination"));
        }
    }
    effects.extend(verdict.notes.iter().cloned());
    effects.extend(fs_notes);
    effects.append(&mut preview.effects);
    preview.effects.clone_from(&effects);
    Ok(Plan {
        format: PLAN_FORMAT.into(),
        version: PLAN_VERSION,
        engine: ENGINE.into(),
        txn_id,
        kind: PlanKind::Relocate,
        created_at_unix: now_unix(),
        catalogue,
        catalogue_binding: binding,
        source_root: RootBinding {
            path: sroot,
            binding: sbind,
            source_folder_id: sid,
        },
        destination_root: RootBinding {
            path: droot,
            binding: dbind,
            source_folder_id: did,
        },
        source_path: source,
        destination_path: destination,
        source_identity: identity,
        strategy,
        steps,
        point_of_no_return: pnr,
        retention: RetentionPolicy::RetainUntilReleased,
        dependency_digest: verdict.digest,
        effects,
        filesystems,
        filesystem_policy,
        published_identity: None,
        retired_path,
        companions,
    })
}
