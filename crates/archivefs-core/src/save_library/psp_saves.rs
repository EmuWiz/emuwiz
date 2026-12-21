//! Where PSP saves are, and which game each belongs to.
//!
//! A PSP save is a folder, `PSP/SAVEDATA/<disc id><name>/`, whose own
//! `PARAM.SFO` records the folder name it was made under. That name starts
//! with the game's disc id, so a save names its game itself: neither the
//! folder's current name nor a title is used as evidence.
//!
//! Everything here only reads.

use crate::emulator_install_choice::Choice;
use crate::game_identity::{
    IdentityConfidence, IdentityEvidence, IdentityKind, IdentityProvenance, IdentityStatus,
};
use crate::patch_manager::ppsspp_local::{
    PpssppInstallationType, PpssppProfile, PpssppProfileDiscoveryRoots, discover_ppsspp_profiles,
};
use crate::persistent_state_inventory::{
    PersistentStateRoot, PersistentStateType, StateEmulator, StateInstallation, StatePathOrigin,
};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_SFO_BYTES: u64 = 256 * 1024;

/// The disc id a save folder name starts with (`UCUS98737` in
/// `UCUS98737DATA00`): four capitals and five digits.
pub fn product_code(directory: &str) -> Option<&str> {
    let head = directory.get(..9)?;
    let (letters, digits) = head.split_at(4);
    (letters.bytes().all(|b| b.is_ascii_uppercase()) && digits.bytes().all(|b| b.is_ascii_digit()))
        .then_some(head)
}

/// Evidence of the game a PSP save folder belongs to, or `None` when `folder`
/// is not one: it must sit directly in `PSP/SAVEDATA` and hold a readable
/// `PARAM.SFO` that records a product code. A candidate, never verified: the
/// console's save signature is not checked.
pub fn save_folder_identity(folder: &Path) -> Option<IdentityEvidence> {
    let named = |path: &Path, name: &str| {
        path.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
    };
    let savedata = folder.parent()?;
    if !named(savedata, "SAVEDATA") || !named(savedata.parent()?, "PSP") {
        return None;
    }
    let sfo_path = folder.join("PARAM.SFO");
    let meta = fs::symlink_metadata(&sfo_path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SFO_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(&sfo_path)
        .ok()?
        .take(MAX_SFO_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let sfo = crate::param_sfo::parse_param_sfo(&bytes)?;
    let code = product_code(sfo.get_text("SAVEDATA_DIRECTORY")?)?.to_string();
    Some(IdentityEvidence {
        kind: IdentityKind::PspDiscId,
        status: IdentityStatus::Candidate,
        value: Some(code),
        confidence: IdentityConfidence::StructuredMetadata,
        provenance: IdentityProvenance {
            archive_path: sfo_path,
            member_path: None,
            member_index: None,
            method: "PARAM.SFO SAVEDATA_DIRECTORY".into(),
        },
        diagnostic: "disc id at the start of the save folder name recorded inside PARAM.SFO".into(),
    })
}

/// The bytes of the plain files directly inside a save folder.
pub fn save_folder_bytes(folder: &Path) -> u64 {
    fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| fs::symlink_metadata(entry.path()).ok())
        .filter(fs::Metadata::is_file)
        .map(|meta| meta.len())
        .sum()
}

/// The PSP save folders of every PPSSPP installation found (standalone and
/// Flatpak) and of RetroArch's PPSSPP core (inside RetroArch's own save
/// folder, as its settings say). Only folders that exist are returned.
pub fn savedata_roots() -> Vec<PersistentStateRoot> {
    let mut roots = Vec::new();
    if let Ok(environment) = PpssppProfileDiscoveryRoots::from_environment() {
        roots.extend(ppsspp_roots(
            &discover_ppsspp_profiles(&environment).profiles,
            crate::emulator_install_choice::get("PPSSPP").as_ref(),
        ));
    }
    roots.extend(retroarch_roots(&retroarch_save_folders()));
    roots
}

/// PPSSPP's save-state folders (`PSP/PPSSPP_STATE`) of every installation
/// found. Each `.ppst` is listed as a save state with the version warning
/// every state carries; screenshots beside them are not states.
pub fn state_roots() -> Vec<PersistentStateRoot> {
    let Ok(environment) = PpssppProfileDiscoveryRoots::from_environment() else {
        return Vec::new();
    };
    discover_ppsspp_profiles(&environment)
        .profiles
        .iter()
        .filter(|profile| real_folder(&profile.state_path))
        .map(|profile| {
            let mut root = PersistentStateRoot::configured(
                StateEmulator::Ppsspp,
                profile.state_path.clone(),
                None,
            );
            root.path_origin = if profile.installation_type == PpssppInstallationType::FlatpakUser {
                StatePathOrigin::Flatpak
            } else {
                StatePathOrigin::Native
            };
            root
        })
        .collect()
}

/// The disc ID a PPSSPP state's FILE NAME starts with
/// (`ULUS10336_1.00_0.ppst`). A name only: a labelled "matched by file
/// name" suggestion, never identity.
pub fn state_name_disc_id(file_name: &str) -> Option<&str> {
    let lower = file_name.to_ascii_lowercase();
    if !lower.ends_with(".ppst") {
        return None;
    }
    let code = product_code(file_name)?;
    (file_name.as_bytes().get(9) == Some(&b'_')).then_some(code)
}

fn ppsspp_roots(profiles: &[PpssppProfile], chosen: Option<&Choice>) -> Vec<PersistentStateRoot> {
    profiles
        .iter()
        .filter(|profile| real_folder(&profile.savedata_path))
        .map(|profile| {
            let flatpak = profile.installation_type == PpssppInstallationType::FlatpakUser;
            let mut root = savedata_root(StateEmulator::Ppsspp, profile.savedata_path.clone());
            root.path_origin = if flatpak {
                StatePathOrigin::Flatpak
            } else {
                StatePathOrigin::Native
            };
            root.installation = Some(StateInstallation {
                installation_id: profile.profile_id.clone(),
                executable: None,
                version: None,
                profile: None,
                firmware_context: None,
                selected: match chosen {
                    Some(Choice::Flatpak { .. }) => flatpak,
                    Some(Choice::Path { .. }) => !flatpak,
                    None => false,
                },
            });
            root
        })
        .collect()
}

fn retroarch_save_folders() -> Vec<PathBuf> {
    use crate::emulator_environment::HostReadOnlyFilesystem;
    use crate::emulator_environment::retroarch::{
        DiscoveryEnvironment, PathPurpose, discover_retroarch_environment,
    };
    discover_retroarch_environment(
        &HostReadOnlyFilesystem,
        &DiscoveryEnvironment::from_process_environment(),
    )
    .map(|report| {
        report
            .profiles
            .iter()
            .flat_map(|profile| profile.paths.iter())
            .filter(|path| path.purpose == PathPurpose::Saves)
            .filter_map(|path| path.resolved_path.as_ref())
            .filter(|path| !path.lossy)
            .map(|path| PathBuf::from(&path.display))
            .collect()
    })
    .unwrap_or_default()
}

fn retroarch_roots(save_folders: &[PathBuf]) -> Vec<PersistentStateRoot> {
    save_folders
        .iter()
        .map(|folder| folder.join("PSP/SAVEDATA"))
        .filter(|folder| real_folder(folder))
        .map(|folder| savedata_root(StateEmulator::RetroArch, folder))
        .collect()
}

fn savedata_root(emulator: StateEmulator, folder: PathBuf) -> PersistentStateRoot {
    PersistentStateRoot::configured(emulator, folder, Some(PersistentStateType::NativeSave))
}

fn real_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// A PSP game file's own disc id, read from its header (small, bounded reads;
/// the file name is never consulted).
pub fn game_disc_id(game: &Path) -> Option<String> {
    crate::game_identity::inspect_game_identity(game, Some("psp"))
        .verified_psp_disc_id()
        .map(str::to_string)
}

// ---------------------------------------------------------------------------
// Backup and restore of one PSP save folder
// ---------------------------------------------------------------------------
//
// A backup is an ordinary save snapshot of the whole folder (the reviewed
// copy, made only while the emulator is proved closed). A restore is the
// reviewed whole-folder restore (`tree_restore::safety`): staged and verified
// outside the live folder, published with the old folder kept for Undo, one
// journal, rollback on any failure, and an interrupted restore reported as
// unfinished until it is settled. Before anything is replaced the current
// folder is backed up as a snapshot of its own.

use crate::memory_card_inventory::restore_guard::{CardLeaseAttempt, CardWriteLease};
use crate::save_snapshots::SaveArtifactType;
use crate::save_snapshots::SaveSnapshot;
use crate::save_snapshots::history::closure_binding;
use crate::save_snapshots::tree_restore::safety::{
    DirectoryRestorePreview, DirectorySaveBinding, EmulatorQuiescence, FilesystemSpace,
    QuiescenceProvider, ResolvedSaveGame, apply_directory_restore, preview_directory_restore,
    recover_directory_restore, undo_directory_restore,
};
use crate::save_snapshots::tree_restore::{
    TreeRestoreError, TreeRestoreJournal, TreeRestoreOptions, TreeRestoreRefusal,
    TreeRestoreStatus, load_tree_restore_journal,
};

/// The game key a PSP save folder's snapshots are kept under: the disc id
/// its own PARAM.SFO records. Never a folder name or title.
pub fn snapshot_identity(disc_id: &str) -> String {
    format!(
        "PspDiscId:{}",
        disc_id.replace('-', "").to_ascii_uppercase()
    )
}

/// Where the journals of PSP save folder restores are kept (EmuWiz's data
/// folder, apart from the snapshots so a journal never shows as a backup).
pub fn restore_journal_root() -> crate::Result<PathBuf> {
    Ok(crate::app_dirs::data_dir()?.join("save-folder-restores"))
}

/// The disc id recorded in a PARAM.SFO file (bounded read; `None` when it
/// is missing, unreadable or names none).
fn sfo_disc_id(sfo_path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(sfo_path).ok()?;
    if !meta.is_file() || meta.len() > MAX_SFO_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(sfo_path)
        .ok()?
        .take(MAX_SFO_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let sfo = crate::param_sfo::parse_param_sfo(&bytes)?;
    product_code(sfo.get_text("SAVEDATA_DIRECTORY")?).map(str::to_string)
}

/// The emulator that keeps a PSP save folder, from what its snapshot
/// recorded. Only PPSSPP and RetroArch (its PPSSPP core) are known.
fn keeper(snapshot: &SaveSnapshot) -> Option<StateEmulator> {
    match snapshot.manifest.emulator.as_deref()? {
        name if name == StateEmulator::Ppsspp.as_str() => Some(StateEmulator::Ppsspp),
        name if name == StateEmulator::RetroArch.as_str() => Some(StateEmulator::RetroArch),
        _ => None,
    }
}

/// The binding a PSP folder snapshot goes back under: exactly what the
/// snapshot recorded, so a backup only ever returns to the folder, emulator
/// and profile it was taken from.
pub fn folder_binding(snapshot: &SaveSnapshot) -> Option<DirectorySaveBinding> {
    let m = &snapshot.manifest;
    if m.artifact_type != SaveArtifactType::PspSavedata {
        return None;
    }
    Some(DirectorySaveBinding {
        game: ResolvedSaveGame::Unique(m.game_identity.clone()?),
        emulator: m.emulator.clone()?,
        profile: m.emulator_profile.clone()?,
        artifact_type: SaveArtifactType::PspSavedata,
    })
}

/// Whether the emulator that keeps this folder is closed, observed by the
/// reviewed process scan for that emulator (PPSSPP, or RetroArch for its
/// core). Anything else is `Unknown`, which every write refuses.
pub struct FolderUse<'a> {
    pub observer: &'a dyn QuiescenceProvider,
    pub emulator: StateEmulator,
    pub folder: PathBuf,
}

/// Most files of a PSP save folder this many at most; more is not a PSP
/// save and is not leased.
const MAX_LEASED_FILES: usize = 256;

impl FolderUse<'_> {
    fn known_emulator(&self) -> bool {
        matches!(
            self.emulator,
            StateEmulator::Ppsspp | StateEmulator::RetroArch
        )
    }

    /// Takes a kernel read lease on every file in `paths` and scans for the
    /// emulator under the first. A lease is granted only while no process at
    /// all has the file open and breaks on any open for writing, so the
    /// open-file question for processes this account cannot inspect (root's,
    /// other users', containers': most of them on a server) is answered by
    /// the kernel, and only emulator identity is left to the scan. Without
    /// leases the strict scan decides, and any uninspectable process makes
    /// it `Unknown`.
    fn observe_leased(&self, paths: &[PathBuf]) -> EmulatorQuiescence {
        let mut leases = Vec::new();
        for path in paths {
            match CardWriteLease::acquire(path, None) {
                CardLeaseAttempt::Held(lease) => leases.push(lease),
                CardLeaseAttempt::Writers => return EmulatorQuiescence::CardInUse,
                CardLeaseAttempt::Changed | CardLeaseAttempt::Unavailable => {
                    return self
                        .observer
                        .observe(&closure_binding(self.emulator, &self.folder));
                }
            }
        }
        let (Some(path), Some(lease)) = (paths.first(), leases.first()) else {
            return EmulatorQuiescence::Unknown;
        };
        let state = self
            .observer
            .observe_under_card_lease(&closure_binding(self.emulator, path), lease);
        if state != EmulatorQuiescence::Closed {
            return state;
        }
        if leases.iter().all(CardWriteLease::intact) {
            EmulatorQuiescence::Closed
        } else {
            EmulatorQuiescence::CardInUse
        }
    }
}

impl QuiescenceProvider for FolderUse<'_> {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        if !self.known_emulator() {
            return EmulatorQuiescence::Unknown;
        }
        // Only plain files, directly in the folder: anything else (a
        // subfolder, a link) is not a PSP save as EmuWiz knows it.
        let Ok(entries) = fs::read_dir(&self.folder) else {
            return EmulatorQuiescence::Unknown;
        };
        let mut paths = Vec::new();
        for entry in entries {
            let Ok(entry) = entry else {
                return EmulatorQuiescence::Unknown;
            };
            match entry.file_type() {
                Ok(kind) if kind.is_file() => paths.push(entry.path()),
                _ => return EmulatorQuiescence::Unknown,
            }
            if paths.len() > MAX_LEASED_FILES {
                return EmulatorQuiescence::Unknown;
            }
        }
        if paths.is_empty() {
            return self.observe_missing_target(&closure_binding(self.emulator, &self.folder));
        }
        paths.sort();
        self.observe_leased(&paths)
    }
    fn observe_missing_target(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        if !self.known_emulator() {
            return EmulatorQuiescence::Unknown;
        }
        // No file to lease: lease a fresh empty file of our own beside it
        // (removed when this returns), so the scan can still run under a
        // kernel lease; the emulator's identity is what it looks for.
        let Some(parent) = self.folder.parent().filter(|p| p.is_dir()) else {
            return EmulatorQuiescence::Unknown;
        };
        let Ok(file) = tempfile::Builder::new()
            .prefix(".emuwiz-in-use-")
            .tempfile_in(parent)
        else {
            return EmulatorQuiescence::Unknown;
        };
        let file = file.into_temp_path();
        let mut leases = Vec::new();
        match CardWriteLease::acquire(&file, None) {
            CardLeaseAttempt::Held(lease) => leases.push(lease),
            _ => {
                return self
                    .observer
                    .observe_missing_target(&closure_binding(self.emulator, &self.folder));
            }
        }
        let state = self
            .observer
            .observe_under_card_lease(&closure_binding(self.emulator, &file), &leases[0]);
        drop(leases);
        state
    }
}

/// Why a PSP folder backup may not go back, beyond the reviewed restore's
/// own refusals: the backup must be a PSP save whose own PARAM.SFO still
/// names the game it was kept for, and the folder there now, if any, must
/// name the same game.
fn psp_refusal(snapshot: &SaveSnapshot) -> Option<TreeRestoreRefusal> {
    let wanted = snapshot.manifest.game_identity.as_deref()?;
    let kept = sfo_disc_id(&snapshot.storage_path.join("files").join("PARAM.SFO"))?;
    if snapshot_identity(&kept) != wanted {
        return Some(TreeRestoreRefusal::WrongGameIdentity);
    }
    let live = &snapshot.manifest.original_save_path;
    match fs::symlink_metadata(live) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(TreeRestoreRefusal::DestinationUnsafe(
            "the save folder could not be read".into(),
        )),
        Ok(_) => match sfo_disc_id(&live.join("PARAM.SFO")) {
            Some(now) if snapshot_identity(&now) == wanted => None,
            // A folder there now that belongs to another game, or whose
            // PARAM.SFO cannot be read, is never replaced from here.
            _ => Some(TreeRestoreRefusal::WrongGameIdentity),
        },
    }
}

/// What restoring this PSP save folder backup would do. Nothing is changed.
pub fn preview_folder_restore(
    snapshot: &SaveSnapshot,
    observer: &dyn QuiescenceProvider,
) -> Result<DirectoryRestorePreview, TreeRestoreError> {
    let refused = |reason| TreeRestoreError::Refused(vec![reason]);
    let binding =
        folder_binding(snapshot).ok_or_else(|| refused(TreeRestoreRefusal::MissingBinding))?;
    let emulator = keeper(snapshot).ok_or_else(|| refused(TreeRestoreRefusal::WrongEmulator))?;
    if snapshot.manifest.game_identity.is_none() {
        return Err(refused(TreeRestoreRefusal::MissingBinding));
    }
    if let Some(reason) = psp_refusal(snapshot) {
        return Err(refused(reason));
    }
    let folder = snapshot.manifest.original_save_path.clone();
    let provider = FolderUse {
        observer,
        emulator,
        folder: folder.clone(),
    };
    preview_directory_restore(
        snapshot,
        Some(&binding),
        &folder,
        &provider,
        &FilesystemSpace,
    )
}

/// Restores exactly what was previewed. The folder there now is first kept
/// as a backup of its own (`back_up_first`, a reviewed snapshot that is
/// verified before anything changes); the reviewed restore then keeps it
/// once more for Undo, and settles or rolls back as one transaction.
pub fn restore_folder(
    snapshot: &SaveSnapshot,
    preview: &DirectoryRestorePreview,
    observer: &dyn QuiescenceProvider,
    journal_root: &Path,
    back_up_first: &dyn Fn() -> Result<(), String>,
    now_unix_seconds: u64,
) -> Result<TreeRestoreJournal, String> {
    let emulator = keeper(snapshot).ok_or("this backup does not say which emulator keeps it")?;
    if let Some(reason) = psp_refusal(snapshot) {
        return Err(plain_refusal(&TreeRestoreError::Refused(vec![reason])));
    }
    let folder = snapshot.manifest.original_save_path.clone();
    if fs::symlink_metadata(&folder).is_ok() {
        back_up_first().map_err(|why| {
            format!(
                "the save there now could not be backed up first, so nothing was changed: {why}"
            )
        })?;
    }
    fs::create_dir_all(journal_root).map_err(|e| e.to_string())?;
    let provider = FolderUse {
        observer,
        emulator,
        folder,
    };
    apply_directory_restore(
        snapshot,
        preview,
        &provider,
        &FilesystemSpace,
        &TreeRestoreOptions {
            journal_root: journal_root.to_path_buf(),
            now_unix_seconds,
        },
    )
    .map_err(|e| plain_refusal(&e))
}

/// A restore refusal or failure in plain words, for the person.
pub fn plain_refusal(error: &TreeRestoreError) -> String {
    use TreeRestoreRefusal as R;
    let reasons = match error {
        TreeRestoreError::Refused(reasons) => reasons,
        TreeRestoreError::RolledBack { .. } => {
            return "The restore could not finish, so your save was put back exactly as it was."
                .into();
        }
        TreeRestoreError::RecoveryRequired { .. } => {
            return "The restore was interrupted. Your previous save is kept; use \"Put back the previous save\" to finish.".into();
        }
        TreeRestoreError::UndoConflict { .. } => {
            return "The save has changed since the restore, so Undo would lose that progress. Nothing was changed.".into();
        }
        other => return format!("The restore did not happen: {other}. Nothing was changed."),
    };
    match reasons.first() {
        Some(R::EmulatorRunning) => {
            "The emulator is running. Close it, then try again. Nothing was changed.".into()
        }
        Some(R::SaveInUse) => {
            "Another program has this save open. Close it, then try again. Nothing was changed."
                .into()
        }
        Some(R::EmulatorStateUnknown) => {
            "EmuWiz could not confirm the emulator is closed, so nothing was changed.".into()
        }
        Some(R::WrongGameIdentity) => "This backup, or the save there now, belongs to a different game (their own PARAM.SFO disc IDs differ), so nothing was changed.".into(),
        Some(R::DestinationChanged) => {
            "The save changed after the preview. Preview the restore again. Nothing was changed."
                .into()
        }
        Some(R::TransactionInProgress) => {
            "Another restore of this save has not finished. Settle it first. Nothing was changed."
                .into()
        }
        Some(R::InsufficientSpace { .. } | R::SpaceUnknown) => "There is not enough free space to keep your current save while restoring, so nothing was changed.".into(),
        Some(
            R::SnapshotIncomplete | R::SnapshotUnreadable | R::ManifestChanged | R::EmptySnapshot,
        ) => "This backup is incomplete or damaged, so it was not restored. Nothing was changed."
            .into(),
        _ => format!("The restore was refused ({reasons:?}). Nothing was changed."),
    }
}

/// Puts back the folder as it was before `journal`'s restore, if it has not
/// changed since; refuses and changes nothing otherwise.
pub fn undo_folder_restore(
    journal: &TreeRestoreJournal,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
    now_unix_seconds: u64,
) -> Result<TreeRestoreJournal, TreeRestoreError> {
    let provider = FolderUse {
        observer,
        emulator,
        folder: journal.destination_root.clone(),
    };
    undo_directory_restore(&journal.journal_path, &provider, now_unix_seconds)
}

/// Settles a restore that never finished: the reviewed recovery puts the
/// folder back as it was before (or completes an Undo that had begun).
pub fn recover_folder_restore(
    journal: &TreeRestoreJournal,
    emulator: StateEmulator,
    observer: &dyn QuiescenceProvider,
    now_unix_seconds: u64,
) -> Result<TreeRestoreJournal, TreeRestoreError> {
    let provider = FolderUse {
        observer,
        emulator,
        folder: journal.destination_root.clone(),
    };
    recover_directory_restore(&journal.journal_path, &provider, now_unix_seconds)
}

/// The newest restore journal of each PSP save folder under `journal_root`,
/// keyed by the folder. One that is not `Published`, `RolledBack` or `Undone`
/// never finished: the folder must be shown as unfinished, with the way back.
pub fn folder_restore_journals(
    journal_root: &Path,
) -> std::collections::BTreeMap<PathBuf, TreeRestoreJournal> {
    let mut newest: std::collections::BTreeMap<PathBuf, TreeRestoreJournal> = Default::default();
    for entry in fs::read_dir(journal_root).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Ok(journal) = load_tree_restore_journal(&path) else {
            continue;
        };
        let keep = newest
            .get(&journal.destination_root)
            .is_none_or(|known| known.started_unix_seconds <= journal.started_unix_seconds);
        if keep {
            newest.insert(journal.destination_root.clone(), journal);
        }
    }
    newest
}

/// Whether a restore journal is one that never finished.
pub fn unfinished(journal: &TreeRestoreJournal) -> bool {
    !matches!(
        journal.status,
        TreeRestoreStatus::Published | TreeRestoreStatus::RolledBack | TreeRestoreStatus::Undone
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::persistent_state_inventory::inventory_persistent_state;
    use tempfile::tempdir;

    /// A minimal PARAM.SFO with one text entry.
    pub(crate) fn sfo(key: &str, value: &str) -> Vec<u8> {
        let (key, value) = (format!("{key}\0"), format!("{value}\0"));
        let mut out = vec![0, b'P', b'S', b'F'];
        for word in [0x0101, 36, 36 + key.len() as u32, 1] {
            out.extend_from_slice(&u32::to_le_bytes(word));
        }
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x0204u16.to_le_bytes());
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(key.as_bytes());
        out.extend_from_slice(value.as_bytes());
        out
    }

    fn save(savedata: &Path, folder: &str, declared: &str) -> PathBuf {
        let path = savedata.join(folder);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("PARAM.SFO"), sfo("SAVEDATA_DIRECTORY", declared)).unwrap();
        fs::write(path.join("DATA.BIN"), [7u8; 100]).unwrap();
        fs::write(path.join("ICON0.PNG"), [1u8; 10]).unwrap();
        path
    }

    #[test]
    fn a_psp_save_folder_is_one_save_named_by_its_own_param_sfo() {
        let temp = tempdir().unwrap();
        let savedata = temp.path().join("PSP/SAVEDATA");
        // Renamed by hand: the SFO still says whose it is.
        let path = save(&savedata, "my old save", "UCUS98737DATA00");
        fs::create_dir_all(savedata.join("not a save")).unwrap();
        let retroarch = retroarch_roots(&[temp.path().to_path_buf()]);
        assert_eq!(retroarch.len(), 1);
        // The same folder reached from a broader root is listed once.
        let broad = PersistentStateRoot::configured(StateEmulator::RetroArch, temp.path(), None);
        let inventory = inventory_persistent_state(&[broad, retroarch[0].clone()]);
        assert_eq!(inventory.records.len(), 1, "{:?}", inventory.records);
        let record = &inventory.records[0];
        assert_eq!(record.path, path);
        assert_eq!(record.state_type, PersistentStateType::NativeSave);
        assert_eq!(record.game_identity[0].value.as_deref(), Some("UCUS98737"));
        assert_eq!(record.game_identity[0].status, IdentityStatus::Candidate);
        assert!(record.size_bytes > 110);
    }

    #[test]
    fn a_ppsspp_state_name_only_suggests_its_disc_id() {
        assert_eq!(
            state_name_disc_id("ULUS10336_1.00_0.ppst"),
            Some("ULUS10336")
        );
        assert_eq!(state_name_disc_id("ULUS10336_1.00_0.jpg"), None);
        assert_eq!(state_name_disc_id("ULUS10336.ppst"), None);
        assert_eq!(state_name_disc_id("god of war.ppst"), None);
        let temp = tempdir().unwrap();
        let folder = temp.path().join("PSP/PPSSPP_STATE");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("ULUS10336_1.00_0.ppst"), b"state").unwrap();
        fs::write(folder.join("ULUS10336_1.00_0.jpg"), b"picture").unwrap();
        let root = PersistentStateRoot::configured(StateEmulator::Ppsspp, &folder, None);
        let inventory = inventory_persistent_state(&[root]);
        let states: Vec<_> = inventory
            .records
            .iter()
            .filter(|r| r.state_type == PersistentStateType::SaveState)
            .collect();
        assert_eq!(states.len(), 1, "{:?}", inventory.records);
        assert!(
            states[0].game_identity.is_empty(),
            "a name is never identity"
        );
    }

    #[test]
    fn a_folder_without_its_own_proof_names_no_game() {
        let temp = tempdir().unwrap();
        let savedata = temp.path().join("PSP/SAVEDATA");
        let nameless = save(&savedata, "UCUS98737DATA00", "whatever");
        assert_eq!(save_folder_identity(&nameless), None);
        let elsewhere = save(&temp.path().join("other"), "UCUS98737", "UCUS98737");
        assert_eq!(save_folder_identity(&elsewhere), None);
    }

    #[test]
    fn standalone_and_flatpak_ppsspp_are_both_found_and_the_chosen_one_is_marked() {
        let home = tempdir().unwrap();
        for base in [".config/ppsspp", ".var/app/org.ppsspp.PPSSPP/config/ppsspp"] {
            fs::create_dir_all(home.path().join(base).join("PSP/SYSTEM")).unwrap();
            save(
                &home.path().join(base).join("PSP/SAVEDATA"),
                "UCUS98737A",
                "UCUS98737A",
            );
        }
        let environment = PpssppProfileDiscoveryRoots {
            home: home.path().to_path_buf(),
            xdg_config_home: home.path().join(".config"),
            xdg_data_home: home.path().join(".local/share"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: Default::default(),
            appimage_directory: None,
            path_override: Some(Vec::new()),
        };
        let chosen = Choice::Flatpak {
            app_id: "org.ppsspp.PPSSPP".into(),
        };
        let roots = ppsspp_roots(
            &discover_ppsspp_profiles(&environment).profiles,
            Some(&chosen),
        );
        assert_eq!(roots.len(), 2);
        for root in &roots {
            assert_eq!(
                root.installation.as_ref().unwrap().selected,
                root.path_origin == StatePathOrigin::Flatpak
            );
        }
        assert_eq!(inventory_persistent_state(&roots).records.len(), 2);
    }

    // --- Backup and restore of one save folder ---------------------------

    use crate::save_snapshots::{
        EmulatorUseStatus, SaveLocation, SaveProvenance, SaveSnapshotRequest, create_snapshot,
    };
    use std::cell::Cell;

    struct Seen(Cell<EmulatorQuiescence>);
    impl QuiescenceProvider for Seen {
        fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
            // The scan is asked about PPSSPP and the folder itself.
            assert_eq!(binding.emulator, "ppsspp");
            self.0.get()
        }
        fn observe_missing_target(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
            self.observe(binding)
        }
    }

    /// Like this server: the strict scan cannot tell (other users' processes
    /// cannot be inspected), but under a kernel lease it can.
    struct OnlyUnderLease;
    impl QuiescenceProvider for OnlyUnderLease {
        fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
            EmulatorQuiescence::Unknown
        }
        fn observe_under_card_lease(
            &self,
            binding: &DirectorySaveBinding,
            _: &CardWriteLease,
        ) -> EmulatorQuiescence {
            assert_eq!(binding.emulator, "ppsspp");
            EmulatorQuiescence::Closed
        }
    }

    /// On a machine where most processes cannot be inspected, a closed
    /// PPSSPP is still proved closed by leasing every file of the folder;
    /// a file held open by any program says it is in use.
    #[test]
    fn a_psp_folder_is_proved_closed_under_kernel_leases() {
        let temp = tempdir().unwrap();
        let folder = save(temp.path(), "ULUS10041DATA00", "ULUS10041");
        let probe = temp.path().join("probe");
        fs::write(&probe, b"x").unwrap();
        let leases_work = matches!(
            CardWriteLease::acquire(&probe, None),
            CardLeaseAttempt::Held(_)
        );
        let check = FolderUse {
            observer: &OnlyUnderLease,
            emulator: StateEmulator::Ppsspp,
            folder: folder.clone(),
        };
        let binding = closure_binding(StateEmulator::Ppsspp, &folder);
        if !leases_work {
            // No kernel evidence here: the strict scan decides.
            assert_eq!(check.observe(&binding), EmulatorQuiescence::Unknown);
            return;
        }
        assert_eq!(check.observe(&binding), EmulatorQuiescence::Closed);
        let held = fs::File::open(folder.join("PARAM.SFO")).unwrap();
        assert_eq!(check.observe(&binding), EmulatorQuiescence::CardInUse);
        drop(held);
        // A deleted save folder: the lease is taken on a file of EmuWiz's own.
        let gone = FolderUse {
            folder: temp.path().join("ULUS10041DATA01"),
            ..check
        };
        assert_eq!(
            gone.observe_missing_target(&binding),
            EmulatorQuiescence::Closed
        );
    }

    fn snapshot_of(folder: &Path, store: &Path, id: &str, disc: &str) -> SaveSnapshot {
        create_snapshot(&SaveSnapshotRequest {
            location: SaveLocation {
                path: folder.to_path_buf(),
                emulator: Some(StateEmulator::Ppsspp.as_str().into()),
                profile: Some(folder.to_string_lossy().into_owned()),
                artifact_type: SaveArtifactType::PspSavedata,
                provenance: SaveProvenance::EmulatorProfile,
            },
            game_identity: Some(snapshot_identity(disc)),
            platform: Some("PSP".into()),
            storage_root: store.to_path_buf(),
            available_space_bytes: None,
            snapshot_id: Some(id.into()),
            now_unix_seconds: Some(100),
            emulator_use: EmulatorUseStatus::NotDetected,
        })
        .unwrap()
    }

    /// Normal workflow first: a backup of a PSP save folder goes back over
    /// later progress, the progress there is backed up first, and Undo puts
    /// that progress back exactly.
    #[test]
    fn a_psp_save_folder_goes_back_and_undo_returns_the_later_progress() {
        let temp = tempdir().unwrap();
        let savedata = temp.path().join("PSP/SAVEDATA");
        let folder = save(&savedata, "UCUS98737DATA00", "UCUS98737DATA00");
        let kept = snapshot_of(
            &folder,
            &temp.path().join("snapshots"),
            "before",
            "UCUS98737",
        );
        // Later progress, and a file the old save did not have.
        fs::write(folder.join("DATA.BIN"), [9u8; 120]).unwrap();
        fs::write(folder.join("EXTRA.BIN"), b"later").unwrap();
        let seen = Seen(Cell::new(EmulatorQuiescence::Closed));
        let preview = preview_folder_restore(&kept, &seen).unwrap();
        assert!(preview.ready(), "{:?}", preview.refusals);
        let backed_up = Cell::new(false);
        let journals = temp.path().join("journals");
        let journal = restore_folder(
            &kept,
            &preview,
            &seen,
            &journals,
            &|| {
                backed_up.set(true);
                Ok(())
            },
            200,
        )
        .unwrap();
        assert!(backed_up.get(), "the progress there was backed up first");
        assert_eq!(fs::read(folder.join("DATA.BIN")).unwrap(), [7u8; 100]);
        assert!(!folder.join("EXTRA.BIN").exists());
        assert!(!unfinished(&journal));
        assert_eq!(
            folder_restore_journals(&journals)
                .get(&folder)
                .map(|j| &j.transaction_id),
            Some(&journal.transaction_id)
        );
        undo_folder_restore(&journal, StateEmulator::Ppsspp, &seen, 300).unwrap();
        assert_eq!(fs::read(folder.join("DATA.BIN")).unwrap(), [9u8; 120]);
        assert_eq!(fs::read(folder.join("EXTRA.BIN")).unwrap(), b"later");
    }

    /// A running PPSSPP, or one EmuWiz cannot rule out, changes nothing.
    #[test]
    fn a_psp_restore_waits_for_ppsspp_to_be_closed() {
        let temp = tempdir().unwrap();
        let folder = save(
            &temp.path().join("PSP/SAVEDATA"),
            "ULES01234X",
            "ULES01234X",
        );
        let kept = snapshot_of(&folder, &temp.path().join("snapshots"), "kept", "ULES01234");
        fs::write(folder.join("DATA.BIN"), b"newer").unwrap();
        for state in [EmulatorQuiescence::Running, EmulatorQuiescence::Unknown] {
            let seen = Seen(Cell::new(state));
            let result = preview_folder_restore(&kept, &seen)
                .map_err(|e| plain_refusal(&e))
                .and_then(|preview| {
                    restore_folder(
                        &kept,
                        &preview,
                        &seen,
                        &temp.path().join("j"),
                        &|| Ok(()),
                        1,
                    )
                });
            assert!(result.is_err(), "{state:?}");
            assert_eq!(fs::read(folder.join("DATA.BIN")).unwrap(), b"newer");
        }
    }

    /// A backup never replaces a folder that now holds another game's save,
    /// whatever the folder is called.
    #[test]
    fn a_psp_backup_never_replaces_another_games_save() {
        let temp = tempdir().unwrap();
        let folder = save(&temp.path().join("PSP/SAVEDATA"), "SLOT", "UCUS98737DATA00");
        let kept = snapshot_of(&folder, &temp.path().join("snapshots"), "kept", "UCUS98737");
        // The folder now holds a different game's save.
        fs::write(
            folder.join("PARAM.SFO"),
            sfo("SAVEDATA_DIRECTORY", "ULUS10336DATA"),
        )
        .unwrap();
        let seen = Seen(Cell::new(EmulatorQuiescence::Closed));
        let error = preview_folder_restore(&kept, &seen).unwrap_err();
        assert!(
            matches!(&error, TreeRestoreError::Refused(r) if r == &[TreeRestoreRefusal::WrongGameIdentity]),
            "{error:?}"
        );
        assert!(plain_refusal(&error).contains("different game"));
        // A backup kept under another game's key is refused the same way.
        let mislabelled = snapshot_of(&folder, &temp.path().join("other"), "x", "UCUS98737");
        assert!(preview_folder_restore(&mislabelled, &seen).is_err());
    }

    /// A deleted save folder comes back from its backup.
    #[test]
    fn a_deleted_psp_save_folder_comes_back() {
        let temp = tempdir().unwrap();
        let folder = save(
            &temp.path().join("PSP/SAVEDATA"),
            "NPUH10001A",
            "NPUH10001A",
        );
        let kept = snapshot_of(&folder, &temp.path().join("snapshots"), "kept", "NPUH10001");
        fs::remove_dir_all(&folder).unwrap();
        let seen = Seen(Cell::new(EmulatorQuiescence::Closed));
        let preview = preview_folder_restore(&kept, &seen).unwrap();
        let backed_up = Cell::new(false);
        restore_folder(
            &kept,
            &preview,
            &seen,
            &temp.path().join("journals"),
            &|| {
                backed_up.set(true);
                Ok(())
            },
            5,
        )
        .unwrap();
        assert!(!backed_up.get(), "nothing was there to back up");
        assert_eq!(
            save_folder_identity(&folder).unwrap().value.as_deref(),
            Some("NPUH10001")
        );
    }
}
