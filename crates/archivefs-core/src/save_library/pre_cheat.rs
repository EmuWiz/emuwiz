//! Pre-cheat protection: before a game is played with cheats on, its live
//! saves are kept as ordinary save snapshots, so the Saves page lists them and
//! restores them with its reviewed guard, receipt and Undo.
//!
//! Nothing here writes a live save except [`restore`] and [`undo`], which are
//! the reviewed single-file guard unchanged. Nothing is ever restored
//! automatically: progress made while playing, with or without cheats, stays
//! saved until the person chooses to go back.
//!
//! A pre-cheat snapshot is marked by its snapshot id (`pre-cheat-<unix>-<n>`),
//! which is also its folder name, so no record format changes and older
//! EmuWiz versions still list it as a snapshot.

use crate::persistent_state_inventory::{
    PersistentStateInventory, PersistentStateRecord, PersistentStateRoot, StateEmulator,
    StateInstallation, StatePathOrigin,
};
use crate::save_library::storage::{Guard, Storage};
use crate::save_snapshots::history::{
    SnapshotFreshness, SnapshotHistoryEntry, create_snapshot_observed, history_for_location,
    list_snapshots, nearest_existing_directory, restore_quiescence,
};
use crate::save_snapshots::single_file_guard::{
    GuardedRestore, GuardedUndo, restore_single_file_guarded, restore_state_guarded,
    undo_single_file_guarded,
};
use crate::save_snapshots::tree_restore::safety::{
    FilesystemSpace, QuiescenceProvider, RestoreSpaceProvider,
};
use crate::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveRestoreApplyOptions,
    SaveRestoreError, SaveRestorePreflight, SaveRestoreReceipt, SaveSnapshot, SaveSnapshotError,
    SaveSnapshotRequest, SaveTargetBinding, StateRestoreGate, build_single_file_restore_preflight,
    build_state_restore_preflight, default_single_file_restore_roots,
};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const PREFIX: &str = "pre-cheat-";

/// What [`protect`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Protection {
    /// There is no save at this place yet, so there is nothing to lose.
    NothingToProtect,
    /// The newest pre-cheat snapshot already holds exactly this save.
    Reused(SaveSnapshot),
    /// A new snapshot was made and verified.
    Made(SaveSnapshot),
}

impl Protection {
    pub fn snapshot(&self) -> Option<&SaveSnapshot> {
        match self {
            Self::NothingToProtect => None,
            Self::Reused(snapshot) | Self::Made(snapshot) => Some(snapshot),
        }
    }
}

/// Where a live save is, as the Saves page names it: the emulator, and the
/// profile it belongs to (the selected installation, else the slot's
/// profile). A snapshot made with another name for the same file is shown as
/// "different emulator setup" and is not restored, so callers use this.
pub fn location_for(
    record: &PersistentStateRecord,
    artifact_type: SaveArtifactType,
) -> SaveLocation {
    SaveLocation {
        path: record.path.clone(),
        emulator: Some(record.emulator.as_str().to_string()),
        profile: record
            .selected_installation
            .as_ref()
            .map(|installation| installation.installation_id.clone())
            .or_else(|| record.slot_profile_account.clone()),
        artifact_type,
        provenance: match record.source_path_origin {
            StatePathOrigin::Configured | StatePathOrigin::ExplicitCustom => {
                SaveProvenance::ConfiguredPath
            }
            StatePathOrigin::Native | StatePathOrigin::Flatpak | StatePathOrigin::Portable => {
                SaveProvenance::EmulatorProfile
            }
        },
    }
}

/// The emulator save folders EmuWiz remembers, as the Saves page lists them:
/// one root per remembered emulator profile, keyed by that profile's id.
pub fn remembered_state_roots() -> Vec<PersistentStateRoot> {
    crate::patch_manager::load_remembered_emulator_profiles_default()
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|profile| {
            let emulator = match profile.adapter.as_str() {
                "retroarch" => StateEmulator::RetroArch,
                "duckstation" => StateEmulator::DuckStation,
                "pcsx2" => StateEmulator::Pcsx2,
                "rpcs3" => StateEmulator::Rpcs3,
                "ppsspp" => StateEmulator::Ppsspp,
                "dolphin" => StateEmulator::Dolphin,
                "flycast" => StateEmulator::Flycast,
                "mame" => StateEmulator::Mame,
                "hatari" => StateEmulator::Hatari,
                "fs-uae" | "fsuae" => StateEmulator::FsUae,
                "xemu" => StateEmulator::Xemu,
                "xenia" => StateEmulator::Xenia,
                "cemu" => StateEmulator::Cemu,
                "vita3k" => StateEmulator::Vita3k,
                "snes9x" => StateEmulator::Snes9x,
                _ => StateEmulator::Unknown,
            };
            (emulator != StateEmulator::Unknown).then(|| {
                let mut root = PersistentStateRoot::configured(emulator, profile.root, None);
                root.installation = Some(StateInstallation {
                    installation_id: profile.profile_id,
                    executable: None,
                    version: None,
                    profile: None,
                    firmware_context: None,
                    selected: true,
                });
                root
            })
        })
        .collect()
}

/// The Saves page's location for the save file at `path`, found through the
/// same roots (remembered profiles plus RetroArch's discovered save folder)
/// and SRAM-origin inventory the page uses. Refused when
/// no record or more than one is that file, or the record has warnings.
///
/// Storage is decided from the mount table first: the save must be on local
/// storage, and only the remembered roots of `emulator` that contain it are
/// read, each only when it is local with nothing else mounted inside. Other
/// roots (remote, unavailable or simply unrelated) are never read, so Play
/// with cheats cannot traverse or download remote saves or wait on a mount
/// that is not there.
///
/// Save states are not listed by the Saves page (every state carries the
/// inventory's version warning, and numbered `.stateN` files are not
/// inventoried), so a state is named by the remembered root that contains it.
pub fn location_for_path(
    emulator: StateEmulator,
    path: &Path,
    artifact_type: SaveArtifactType,
    guard: &Guard,
) -> Result<SaveLocation, String> {
    location_for_path_among(
        &crate::sram_provenance::with_native_save_root(
            &remembered_state_roots(),
            crate::sram_provenance::discovered_native_save_root(),
        ),
        emulator,
        path,
        artifact_type,
        guard,
        &crate::sram_provenance::inventory_with_sram_origins,
    )
}

/// [`location_for_path`] with the remembered roots and the inventory given.
pub(crate) fn location_for_path_among(
    roots: &[PersistentStateRoot],
    emulator: StateEmulator,
    path: &Path,
    artifact_type: SaveArtifactType,
    guard: &Guard,
    inventory: &dyn Fn(&[PersistentStateRoot]) -> PersistentStateInventory,
) -> Result<SaveLocation, String> {
    guard.require_local(path)?;
    let roots: Vec<PersistentStateRoot> = roots
        .iter()
        .filter(|root| root.emulator == emulator && path.starts_with(&root.path))
        .cloned()
        .collect();
    for root in &roots {
        guard.require_whole(&root.path)?;
    }
    if artifact_type == SaveArtifactType::SaveState {
        return Ok(state_location(&roots, emulator, path));
    }
    if roots.is_empty() {
        return Err(format!("{}{NOT_LISTED}", path.display()));
    }
    location_among(&inventory(&roots), emulator, path, artifact_type)
}

/// The end of the refusal for a file that no save folder EmuWiz knows lists.
pub const NOT_LISTED: &str = " is not in a save folder EmuWiz knows, so it cannot be kept first";

fn location_among(
    inventory: &PersistentStateInventory,
    emulator: StateEmulator,
    path: &Path,
    artifact_type: SaveArtifactType,
) -> Result<SaveLocation, String> {
    let same: Vec<_> = inventory
        .records
        .iter()
        .filter(|record| record.emulator == emulator && record.path == path)
        .collect();
    match same.as_slice() {
        [] => Err(format!("{}{NOT_LISTED}", path.display())),
        [record] if !record.warnings.is_empty() => Err(format!(
            "{} cannot be kept first: {}",
            path.display(),
            record.warnings.join("; ")
        )),
        [record] => Ok(location_for(record, artifact_type)),
        _ => Err(format!(
            "{} is listed under more than one emulator profile, so EmuWiz cannot tell which it belongs to",
            path.display()
        )),
    }
}

/// A save state's location: the innermost remembered root of this emulator
/// that contains it gives the profile.
fn state_location(
    roots: &[PersistentStateRoot],
    emulator: StateEmulator,
    path: &Path,
) -> SaveLocation {
    let root = roots
        .iter()
        .filter(|root| root.emulator == emulator && path.starts_with(&root.path))
        .max_by_key(|root| root.path.components().count());
    SaveLocation {
        path: path.to_path_buf(),
        emulator: Some(emulator.as_str().to_string()),
        profile: root
            .and_then(|root| root.installation.as_ref())
            .map(|installation| installation.installation_id.clone()),
        artifact_type: SaveArtifactType::SaveState,
        provenance: if root.is_some() {
            SaveProvenance::ConfiguredPath
        } else {
            SaveProvenance::EmulatorProfile
        },
    }
}

/// A snapshot made by [`protect`].
pub fn is_pre_cheat(snapshot: &SaveSnapshot) -> bool {
    snapshot.manifest.snapshot_id.starts_with(PREFIX)
}

/// The RetroArch save backups taken before cheats for the game with this
/// verified loose-ROM key, newest first, each verified against its own
/// manifest. They are found by the game recorded when each was taken (while
/// the save was this game's), never by the save file as it is now, so they
/// stay listed after the cheat run changed it, and a save kept beside the
/// game is listed too.
/// The key a pre-cheat backup is kept under: the SHA-256 of the exact plain
/// file Play with cheats launches (verified cartridge, disc launch file or
/// owner-approved unverified game alike). Read at launch only; the Saves page
/// never calls this (see [`backups_for_catalogued_game`]).
pub fn game_key_of_content(content: &Path) -> Result<String, String> {
    Ok(crate::cheat_finder::cheat_store::GameKey::of_file(content)?
        .sha_hex()
        .to_ascii_lowercase())
}

/// How a backup taken before cheats was found for a catalogued game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupMatch {
    /// The game's recorded, verified cartridge SHA-256 is the key the backup
    /// was kept under.
    Verified,
    /// Only the names agree: the save is named after this game's file (as
    /// RetroArch names saves) for the same platform. Not proved to be this
    /// game's; shown as unverified, never hidden.
    ByFileName,
}

/// What the catalogue already records about a game: enough to find its
/// backups taken before cheats without reading the game file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CataloguedGame {
    /// The file Play with cheats launches (only its name is used).
    pub content: PathBuf,
    pub platform: Option<String>,
    /// The identity report's verified loose-ROM SHA-256, when there is one.
    pub verified_sha256: Option<String>,
}

/// The backups taken before cheats that belong, or may belong, to `game`,
/// newest first. Decided from recorded identity and each backup's own
/// manifest only: the game file is never opened, so opening the Saves page
/// reads no game content, local or remote.
pub fn backups_for_catalogued_game(
    root: &Path,
    game: &CataloguedGame,
) -> Vec<(SaveSnapshot, BackupMatch)> {
    let stem = game.content.file_stem();
    let verified = |snapshot: &SaveSnapshot| {
        let key = snapshot
            .manifest
            .game_identity
            .as_deref()
            .and_then(|g| g.strip_prefix("LooseRomSha256:"));
        key.is_some_and(|key| {
            game.verified_sha256
                .as_deref()
                .is_some_and(|sha| sha.eq_ignore_ascii_case(key))
        })
    };
    // Snes9x saves and clocks EmuWiz kept before a save choice replaced (or
    // took out) them: only ever offered for the verified cartridge.
    let kept_by_choice = snes9x_save_choice_sram(root)
        .into_iter()
        .filter(verified)
        .map(|snapshot| (snapshot, BackupMatch::Verified));
    let mut found: Vec<(SaveSnapshot, BackupMatch)> = retroarch_pre_cheat_sram(root)
        .into_iter()
        .filter_map(|snapshot| {
            let manifest = &snapshot.manifest;
            let key = manifest
                .game_identity
                .as_deref()
                .and_then(|g| g.strip_prefix("LooseRomSha256:"));
            if key.is_some_and(|key| {
                game.verified_sha256
                    .as_deref()
                    .is_some_and(|sha| sha.eq_ignore_ascii_case(key))
            }) {
                return Some((snapshot, BackupMatch::Verified));
            }
            // A verified cartridge whose key differs is proved to be another
            // game: never offered by name.
            if game.verified_sha256.is_some() {
                return None;
            }
            let same_platform = match (&manifest.platform, &game.platform) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            };
            (same_platform && stem.is_some() && manifest.original_save_path.file_stem() == stem)
                .then_some((snapshot, BackupMatch::ByFileName))
        })
        .chain(kept_by_choice)
        .chain(
            // Ordinary snapshots of a RetroArch battery save, found by the
            // game recorded when each was taken. A save rewritten since by
            // something EmuWiz did not observe is no longer listed as this
            // game's, and its history must not vanish with it. Verified
            // key only: never by file name.
            retroarch_ordinary_sram(root)
                .into_iter()
                .filter(verified)
                .map(|snapshot| (snapshot, BackupMatch::Verified)),
        )
        .collect();
    found.sort_by(|a, b| {
        b.0.manifest
            .snapshot_unix_seconds
            .cmp(&a.0.manifest.snapshot_unix_seconds)
    });
    found
}

/// Every verified Snes9x battery save or clock kept by a save choice.
fn snes9x_save_choice_sram(root: &Path) -> Vec<SaveSnapshot> {
    list_snapshots(root)
        .snapshots
        .into_iter()
        .filter(|snapshot| {
            snapshot
                .manifest
                .snapshot_id
                .starts_with(crate::launch::snes9x_saves::SAVE_CHOICE_SNAPSHOT_PREFIX)
                && snapshot.manifest.artifact_type == SaveArtifactType::Sram
                && snapshot
                    .manifest
                    .emulator
                    .as_deref()
                    .is_some_and(|e| e.eq_ignore_ascii_case(StateEmulator::Snes9x.as_str()))
                && crate::save_snapshots::verify_snapshot(snapshot).is_ok()
        })
        .collect()
}

/// Every verified ordinary (not pre-cheat) snapshot of one RetroArch battery
/// save file.
fn retroarch_ordinary_sram(root: &Path) -> Vec<SaveSnapshot> {
    list_snapshots(root)
        .snapshots
        .into_iter()
        .filter(|snapshot| {
            !is_pre_cheat(snapshot)
                && snapshot.manifest.artifact_type == SaveArtifactType::Sram
                && snapshot.manifest.emulator.as_deref() == Some(StateEmulator::RetroArch.as_str())
                && snapshot.manifest.artifacts.len() == 1
                && crate::save_snapshots::verify_snapshot(snapshot).is_ok()
        })
        .collect()
}

/// Every verified RetroArch battery-save backup taken before cheats.
fn retroarch_pre_cheat_sram(root: &Path) -> Vec<SaveSnapshot> {
    list_snapshots(root)
        .snapshots
        .into_iter()
        .filter(|snapshot| {
            is_pre_cheat(snapshot)
                && snapshot.manifest.artifact_type == SaveArtifactType::Sram
                && snapshot.manifest.emulator.as_deref() == Some(StateEmulator::RetroArch.as_str())
                && crate::save_snapshots::verify_snapshot(snapshot).is_ok()
        })
        .collect()
}

pub fn backups_for_game(root: &Path, game_key: &str) -> Vec<SaveSnapshot> {
    let identity = format!("LooseRomSha256:{}", game_key.to_ascii_lowercase());
    let mut found: Vec<SaveSnapshot> = retroarch_pre_cheat_sram(root)
        .into_iter()
        .filter(|snapshot| {
            snapshot
                .manifest
                .game_identity
                .as_deref()
                .is_some_and(|g| g.eq_ignore_ascii_case(&identity))
        })
        .collect();
    found.sort_by(|a, b| {
        b.manifest
            .snapshot_unix_seconds
            .cmp(&a.manifest.snapshot_unix_seconds)
    });
    found
}

/// Where a backup goes back to: exactly the place it was kept from.
pub fn backup_location(snapshot: &SaveSnapshot) -> SaveLocation {
    let manifest = &snapshot.manifest;
    SaveLocation {
        path: manifest.original_save_path.clone(),
        emulator: manifest.emulator.clone(),
        profile: manifest.emulator_profile.clone(),
        artifact_type: manifest.artifact_type,
        provenance: manifest.provenance,
    }
}

/// Keeps the save at `location` before cheats are switched on. Storage that is
/// remote or not whole is refused before anything is read. An unchanged save
/// is not copied again. The emulator must be proved closed, as for every
/// snapshot; if it cannot be, nothing is made and the reason is returned.
pub fn protect(
    emulator: StateEmulator,
    location: &SaveLocation,
    game_identity: &str,
    platform: Option<String>,
    root: &Path,
    guard: &Guard,
    observer: &dyn QuiescenceProvider,
) -> Result<Protection, String> {
    protect_as(
        PREFIX,
        emulator,
        location,
        game_identity,
        platform,
        root,
        guard,
        observer,
    )
}

/// How the id of a backup taken before a save is confirmed as a game's
/// begins (`sram_provenance::adopt`). It is not a before-cheats backup and
/// is never listed or reused as one.
pub const BEFORE_TRACKING_PREFIX: &str = "before-tracking-";

/// [`protect`], for the backup taken before a save is confirmed as a game's:
/// the same checks and the same verified copy, under its own kind of id.
pub fn protect_before_tracking(
    emulator: StateEmulator,
    location: &SaveLocation,
    game_identity: &str,
    root: &Path,
    guard: &Guard,
    observer: &dyn QuiescenceProvider,
) -> Result<Protection, String> {
    protect_as(
        BEFORE_TRACKING_PREFIX,
        emulator,
        location,
        game_identity,
        None,
        root,
        guard,
        observer,
    )
}

#[allow(clippy::too_many_arguments)]
fn protect_as(
    prefix: &str,
    emulator: StateEmulator,
    location: &SaveLocation,
    game_identity: &str,
    platform: Option<String>,
    root: &Path,
    guard: &Guard,
    observer: &dyn QuiescenceProvider,
) -> Result<Protection, String> {
    // One fresh look with a time limit at the save's drive and at the drive
    // the backup goes to: one that does not answer is refused at once.
    crate::bounded_paths::refuse_unless_answering(&location.path)?;
    crate::bounded_paths::refuse_unless_answering(root)?;
    // Decided from the mount table before the save itself is touched.
    let place = guard.place(&location.path);
    if place.absent && !place.through_link && place.storage != Storage::Remote {
        return Ok(Protection::NothingToProtect);
    }
    guard.require_whole(&location.path)?;
    guard.require_local_destination(root)?;
    if let Some(newest) = newest_entry_of(prefix, root, location, game_identity)
        && newest.freshness == SnapshotFreshness::MatchesCurrentSave
    {
        // Only the copy is skipped: the emulator must be proved closed now,
        // exactly as for a new copy, or Play with cheats could start while
        // another RetroArch can still write this save.
        match crate::save_snapshots::history::snapshot_emulator_use(
            emulator,
            &location.path,
            observer,
        ) {
            EmulatorUseStatus::NotDetected => {}
            EmulatorUseStatus::Running => return Err(explain(&SaveSnapshotError::EmulatorRunning)),
            EmulatorUseStatus::CardInUse => return Err(explain(&SaveSnapshotError::CardInUse)),
            EmulatorUseStatus::Unknown => {
                return Err(explain_at(
                    &SaveSnapshotError::EmulatorUseUnknown,
                    &location.path,
                ));
            }
        }
        return Ok(Protection::Reused(newest.snapshot));
    }
    let available_space_bytes =
        nearest_existing_directory(root).and_then(|dir| FilesystemSpace.available_bytes(&dir).ok());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    // A second protection in the same second gets the next number.
    for n in 0..100u32 {
        let request = SaveSnapshotRequest {
            location: location.clone(),
            game_identity: Some(game_identity.to_string()),
            platform: platform.clone(),
            storage_root: root.to_path_buf(),
            available_space_bytes,
            snapshot_id: Some(format!("{prefix}{now}-{n}")),
            now_unix_seconds: Some(now),
            // Decided by the observer, under a kernel lease where possible.
            emulator_use: EmulatorUseStatus::Unknown,
        };
        match create_snapshot_observed(emulator, request, observer) {
            Ok(snapshot) => {
                crate::save_snapshots::verify_snapshot(&snapshot)
                    .map_err(|error| format!("the new snapshot did not verify: {error}"))?;
                return Ok(Protection::Made(snapshot));
            }
            Err(SaveSnapshotError::InvalidPath { detail, .. })
                if detail == "snapshot id already exists" => {}
            Err(error) => return Err(explain_at(&error, &location.path)),
        }
    }
    Err("too many snapshots were made for this save in one second".into())
}

/// The newest pre-cheat snapshot of exactly this save that still verifies and
/// was made for the same emulator and profile.
pub fn newest(
    root: &Path,
    location: &SaveLocation,
    game_identity: &str,
) -> Option<SnapshotHistoryEntry> {
    newest_entry(root, location, game_identity)
}

fn newest_entry(
    root: &Path,
    location: &SaveLocation,
    game_identity: &str,
) -> Option<SnapshotHistoryEntry> {
    newest_entry_of(PREFIX, root, location, game_identity)
}

fn newest_entry_of(
    prefix: &str,
    root: &Path,
    location: &SaveLocation,
    game_identity: &str,
) -> Option<SnapshotHistoryEntry> {
    let listing = list_snapshots(root);
    history_for_location(&listing, location, game_identity)
        .into_iter()
        // Verified, and made for this same emulator and profile: one the Saves
        // page would offer to restore. An older profile's snapshot of the
        // same file is never reused or offered.
        .find(|entry| entry.snapshot.manifest.snapshot_id.starts_with(prefix) && entry.compatible())
}

/// The preview a restore of `entry` needs, observed now. A save state needs
/// `state`, its gate decided now (`state_origin::gate_now`); without one, or
/// when the gate does not allow it, the preview refuses and says why.
pub fn preview(
    entry: &SnapshotHistoryEntry,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
    state: Option<&StateRestoreGate>,
) -> SaveRestorePreflight {
    let binding = SaveTargetBinding::from_snapshot(&entry.snapshot);
    let quiescence = restore_quiescence(emulator, &binding.target_path, observer);
    match state {
        Some(gate) if entry.snapshot.manifest.artifact_type == SaveArtifactType::SaveState => {
            build_state_restore_preflight(&entry.snapshot, &binding, quiescence, gate)
        }
        _ => build_single_file_restore_preflight(&entry.snapshot, &binding, quiescence),
    }
}

/// Why a restore of `entry` would be refused now, in words; `None` when it
/// may be offered. The same checks run again when it is done.
pub fn restore_refusal(
    entry: &SnapshotHistoryEntry,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
    state: Option<&StateRestoreGate>,
) -> Option<String> {
    preview(entry, emulator, observer, state)
        .refusals
        .first()
        .map(ToString::to_string)
}

/// Puts the save back as it was in `entry`, after the person confirmed
/// `confirmed`: the current save is snapshotted and verified first, the write
/// is atomic and read back, and a receipt makes it undoable.
pub fn restore(
    entry: &SnapshotHistoryEntry,
    confirmed: &SaveRestorePreflight,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
    state: Option<&StateRestoreGate>,
    options: &SaveRestoreApplyOptions,
) -> Result<GuardedRestore, SaveRestoreError> {
    match state {
        // Decided again by the caller now: a build changed since the preview
        // refuses.
        Some(gate) if entry.snapshot.manifest.artifact_type == SaveArtifactType::SaveState => {
            restore_state_guarded(
                &entry.snapshot,
                confirmed,
                gate,
                emulator,
                observer,
                options,
            )
        }
        _ => restore_single_file_guarded(&entry.snapshot, confirmed, emulator, observer, options),
    }
}

/// Where the Saves page keeps restore backups and receipts, so a pre-cheat
/// restore is listed and undone there like any other.
pub fn restore_options() -> Result<SaveRestoreApplyOptions, String> {
    let (backup_root, receipt_root) =
        default_single_file_restore_roots().map_err(|error| error.to_string())?;
    Ok(SaveRestoreApplyOptions {
        backup_root,
        receipt_root,
        now_unix_seconds: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs()),
    })
}

/// Takes back a [`restore`] while the save has not changed since.
pub fn undo(
    receipt: &SaveRestoreReceipt,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
) -> Result<GuardedUndo, SaveRestoreError> {
    undo_single_file_guarded(receipt, emulator, observer)
}

/// A snapshot refusal in words (also used by Snes9x's save choice).
pub(crate) fn explain(error: &SaveSnapshotError) -> String {
    match error {
        SaveSnapshotError::EmulatorRunning => {
            "the emulator is running; close it so the save can be kept first".into()
        }
        SaveSnapshotError::CardInUse => {
            "another program has the save open; close it so the save can be kept first".into()
        }
        SaveSnapshotError::EmulatorUseUnknown => {
            "EmuWiz cannot prove the emulator is closed, so the save cannot be kept first".into()
        }
        other => other.to_string(),
    }
}

/// [`explain`], except that "cannot prove the emulator is closed" on a
/// network or special drive says why, and names the copy to this computer.
/// The refusal itself is unchanged.
fn explain_at(error: &SaveSnapshotError, save: &Path) -> String {
    match error {
        SaveSnapshotError::EmulatorUseUnknown => {
            crate::save_storage_guard::closure_unknown_words(save, explain(error))
        }
        other => explain(other),
    }
}

#[cfg(test)]
mod tests;
