//! Local immutable save snapshots and conservative restore previews.
//!
//! Snapshot creation copies and hashes local save data into an EmuWiz data
//! directory. Generic restore apply is intentionally limited to explicitly
//! bound, single-file native saves.

/// Identity-bound directory Replace restore is exposed through
/// [`tree_restore::safety`]. Its built-in quiescence provider fails closed until
/// a trustworthy system-level observer is supplied by the backend.
pub mod tree_restore;

/// Read-only snapshot history and fail-closed emulator process observation
/// used by the Blue Saves page.
pub mod history;
/// Reading a kept file's bytes for viewing, verified.
pub mod read;

/// Backup and restore of the private copies games save into.
pub mod destination;
pub mod kept_copies;

/// Guarded single-file restore and Undo: proves the emulator is closed and
/// keeps the proof across the write.
pub mod single_file_guard;

/// One large file (an emulator's hard-disk image) replaced behind a verified
/// backup, with the same receipt and Undo.
pub mod large_file_swap;
// Shared side-by-side mode (owner 2026-12-25): one emulator's settings and
// saves backed up as one verified whole before a second version runs on them.
pub mod emulator_backup;
pub use emulator_backup::{
    BackedUpPlace, BackupPurpose, BackupSummary, EmulatorBackup, EmulatorBackupError,
    EmulatorBackupRequest, EmulatorPlace, EmulatorPlaces, EmulatorRestore, FolderChoice,
    FolderFacts, KeepFolder, PlaceKind, RecoveryReport, RestoreScope, StuckFolder,
    back_up_emulator_for_shared, backup_summary, default_emulator_backup_root, emulator_places,
    list_emulator_backups, newer_save_files, recover_interrupted_restores, restore_emulator_backup,
    settle_choice,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_SNAPSHOT_FILES: usize = 4_096;
pub const MAX_SNAPSHOT_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_SNAPSHOT_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveArtifactType {
    MemoryCard,
    Sram,
    Eeprom,
    FlashSave,
    SaveDirectory,
    SaveState,
    Nvram,
    Vmu,
    PsMemoryCard,
    PspSavedata,
    DolphinMemoryCard,
    Other,
    Unknown,
}

impl SaveArtifactType {
    pub fn is_save_state(self) -> bool {
        self == Self::SaveState
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveProvenance {
    EmulatorProfile,
    ConfiguredPath,
    UserSpecified,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmulatorUseStatus {
    NotDetected,
    Running,
    /// Another program has the save open; not established to be the emulator.
    CardInUse,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveLocation {
    pub path: PathBuf,
    pub emulator: Option<String>,
    pub profile: Option<String>,
    pub artifact_type: SaveArtifactType,
    pub provenance: SaveProvenance,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveArtifact {
    pub relative_path: PathBuf,
    pub size_bytes: u64,
    pub sha256: String,
    pub modified_unix_seconds: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveSnapshotCompleteness {
    Complete,
    Partial,
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSnapshotManifest {
    pub format_version: u32,
    pub snapshot_id: String,
    pub game_identity: Option<String>,
    pub platform: Option<String>,
    pub emulator: Option<String>,
    pub emulator_profile: Option<String>,
    pub original_save_path: PathBuf,
    pub artifact_type: SaveArtifactType,
    pub provenance: SaveProvenance,
    pub snapshot_unix_seconds: u64,
    pub source_size_bytes: u64,
    pub artifacts: Vec<SaveArtifact>,
    pub completeness: SaveSnapshotCompleteness,
    /// Made on a drive where EmuWiz could not tell whether the game was open
    /// (owner 2026-12-22): the save was read twice and both readings matched,
    /// which cannot prove the game was not partway through saving. Kept for
    /// good and shown wherever the snapshot is. Absent (false) in every other
    /// snapshot, so older EmuWiz versions read these manifests unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub made_while_unsure: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveSnapshot {
    pub manifest: SaveSnapshotManifest,
    pub storage_path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveSnapshotRequest {
    pub location: SaveLocation,
    pub game_identity: Option<String>,
    pub platform: Option<String>,
    pub storage_root: PathBuf,
    pub available_space_bytes: Option<u64>,
    pub snapshot_id: Option<String>,
    pub now_unix_seconds: Option<u64>,
    pub emulator_use: EmulatorUseStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveSnapshotReadiness {
    Ready,
    EmulatorRunning,
    CardInUse,
    EmulatorUseUnknown,
    SourceUnavailable,
    InsufficientSpace { available: u64, required: u64 },
    PathUnsafe(String),
    SourceChanged,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveRestoreConflict {
    CurrentSaveChanged,
    CurrentSaveNewer,
    SourcePathMismatch,
    EmulatorMismatch,
    ProfileMismatch,
    SnapshotIncomplete,
    SnapshotUnreadable,
    EmulatorUseUnknown,
    EmulatorRunning,
    CardInUse,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveRestorePlan {
    pub readiness: SaveSnapshotReadiness,
    pub conflicts: Vec<SaveRestoreConflict>,
    pub files_to_add: Vec<PathBuf>,
    pub files_to_replace: Vec<PathBuf>,
    pub unchanged_files: Vec<PathBuf>,
    pub current_save_newer: bool,
    pub automatic_pre_restore_snapshot_required: bool,
    pub apply_supported: bool,
    pub required_space_bytes: u64,
}

/// The deliberately small set of native save artifacts that the generic
/// executor is allowed to replace.  Memory cards, save states, directories,
/// and opaque containers remain preview-only even when represented by one
/// filesystem path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GenericSingleFileSaveFamily {
    Sram,
    Eeprom,
    FlashSave,
    Nvram,
}

impl GenericSingleFileSaveFamily {
    fn from_artifact_type(value: SaveArtifactType) -> Option<Self> {
        match value {
            SaveArtifactType::Sram => Some(Self::Sram),
            SaveArtifactType::Eeprom => Some(Self::Eeprom),
            SaveArtifactType::FlashSave => Some(Self::FlashSave),
            SaveArtifactType::Nvram => Some(Self::Nvram),
            _ => None,
        }
    }
}

/// Strong target binding captured by the restore preview.  The path and
/// snapshot association are mandatory; emulator/profile and game identity
/// are checked whenever either side supplies them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveTargetBinding {
    pub target_path: PathBuf,
    pub artifact_type: SaveArtifactType,
    pub emulator: Option<String>,
    pub profile: Option<String>,
    pub game_identity: Option<String>,
    pub snapshot_id: String,
}

impl SaveTargetBinding {
    pub fn from_snapshot(snapshot: &SaveSnapshot) -> Self {
        Self {
            target_path: snapshot.manifest.original_save_path.clone(),
            artifact_type: snapshot.manifest.artifact_type,
            emulator: snapshot.manifest.emulator.clone(),
            profile: snapshot.manifest.emulator_profile.clone(),
            game_identity: snapshot.manifest.game_identity.clone(),
            snapshot_id: snapshot.manifest.snapshot_id.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveQuiescenceRequirement {
    ConfirmedClosed,
    Running,
    /// Some program has the save open; which program is not established.
    InUse,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SaveRestoreRefusal {
    SnapshotIncomplete,
    SnapshotUnreadable,
    SnapshotHashChanged,
    SnapshotAssociationMismatch,
    TargetPathUnsafe,
    TargetSymlinkOrSpecial,
    TargetBindingMismatch,
    UnsupportedArtifactType(SaveArtifactType),
    MultiFileRestoreNotSupported,
    SharedContainerRestoreNotSupported,
    SaveStateRestoreNotSupported,
    /// A save state EmuWiz cannot prove compatible either way. It goes back
    /// only when the person explicitly chose Try restore.
    SaveStateCompatibilityUnknown(String),
    /// A save state recorded as made by another emulator build or core. It is
    /// kept; nothing is written over the current state.
    SaveStateIncompatible(String),
    EmulatorRunning,
    SaveInUse,
    EmulatorStateUnknown,
    DestinationChanged,
    BackupFailed,
    /// The version of this emulator installed beside (with its own settings
    /// and saves) is the one Play uses: this would change the ordinary folder.
    SeparateVersionChosen,
    StagingFailed,
    StagedHashMismatch,
    PublicationFailed,
    PostWriteVerificationFailed,
    RollbackFailed,
    ReceiptWriteFailed,
    CrossFilesystemStaging,
    /// Undo of a restore that a later restore of the same save has replaced
    /// and that has not been undone: only the newest restore of a save can
    /// be undone (owner 2026-12-24, stale Undo).
    LaterRestoreStands,
    /// The records of this save's restores could not all be read, so it
    /// cannot be told whether this restore is still the newest one.
    RestoreRecordsUnreadable(PathBuf),
    /// A restore record that is damaged (cut off, not valid JSON) and may
    /// belong to this save: by its file name it is this save's, or nothing
    /// that survives tells whose it is. Owner 2026-12-24: refused only for
    /// the saves it could belong to, named, never removed by EmuWiz; it can
    /// be set aside ([`set_aside_damaged_restore_record`]).
    DamagedRestoreRecord(PathBuf),
    /// A restore of this save was already recorded in this same second: its
    /// record would be replaced and its Undo lost, so this one waits.
    ReceiptNameTaken,
}

impl std::fmt::Display for SaveRestoreRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DamagedRestoreRecord(path) => {
                return write!(
                    f,
                    "the restore record {} is damaged and may belong to this save, so EmuWiz cannot tell whether a later restore of this save stands. EmuWiz never removes or changes it. A game's Saves page offers to set such a record aside; elsewhere, moving it out of that folder lets this Undo be judged without it",
                    path.display()
                );
            }
            Self::RestoreRecordsUnreadable(path) => {
                return write!(
                    f,
                    "EmuWiz could not read {}, so it cannot tell whether this is still the last restore of this save. Try again when it can be read",
                    path.display()
                );
            }
            Self::SaveStateCompatibilityUnknown(reason) => {
                return write!(
                    f,
                    "EmuWiz cannot confirm this save state will load ({reason}); choose Try restore to put it back anyway. Your current state is backed up first, and Undo puts it back"
                );
            }
            Self::SaveStateIncompatible(reason) => {
                return write!(
                    f,
                    "this save state is kept, but it is not put back: {reason}"
                );
            }
            Self::SeparateVersionChosen => {
                return write!(
                    f,
                    "{}",
                    crate::managed_emulator_install::beside::SEPARATE_CHOSEN_SENTENCE
                );
            }
            _ => {}
        }
        let message = match self {
            Self::SnapshotIncomplete => "the snapshot is incomplete",
            Self::SnapshotUnreadable => "the snapshot could not be verified",
            Self::SnapshotHashChanged => "the snapshot changed since preview",
            Self::SnapshotAssociationMismatch => {
                "the snapshot is not associated with the selected target"
            }
            Self::TargetPathUnsafe => "the save target path is unsafe",
            Self::TargetSymlinkOrSpecial => "the save target is a symlink or special file",
            Self::TargetBindingMismatch => "the selected game or emulator binding does not match",
            Self::UnsupportedArtifactType(_) => "this save type is not allowed for generic restore",
            Self::MultiFileRestoreNotSupported => {
                "multi-file restore requires atomic set publication and is not yet supported"
            }
            Self::SharedContainerRestoreNotSupported => {
                "this save uses a shared memory card or container and cannot be restored generically"
            }
            Self::SaveStateRestoreNotSupported => {
                "save states require emulator-specific compatibility checks"
            }
            Self::SaveStateCompatibilityUnknown(_)
            | Self::SaveStateIncompatible(_)
            | Self::DamagedRestoreRecord(_)
            | Self::RestoreRecordsUnreadable(_)
            | Self::SeparateVersionChosen => {
                unreachable!("written above")
            }
            Self::EmulatorRunning => "close the emulator before restoring this save",
            Self::SaveInUse => {
                "the save is in use; another application may have it open. Close applications using this save and try again"
            }
            Self::EmulatorStateUnknown => {
                "EmuWiz cannot prove that the emulator is closed; close it before restoring this save"
            }
            Self::DestinationChanged => {
                "the destination changed since preview; review the restore again"
            }
            Self::LaterRestoreStands => {
                "a later restore of this save is still in place; undo that one first"
            }
            Self::ReceiptNameTaken => {
                "a restore of this save was recorded in this same second; try again in a moment"
            }
            Self::BackupFailed => "a verified backup could not be created",
            Self::StagingFailed => "the restore staging file could not be prepared",
            Self::StagedHashMismatch => "the staged restore bytes did not match the snapshot",
            Self::PublicationFailed => "the restore could not be published atomically",
            Self::PostWriteVerificationFailed => "the restored save failed post-write verification",
            Self::RollbackFailed => "restore failed and rollback could not be completed safely",
            Self::ReceiptWriteFailed => "the restore receipt could not be recorded",
            Self::CrossFilesystemStaging => {
                "safe atomic staging requires the same filesystem as the target"
            }
        };
        f.write_str(message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveRestorePreflight {
    pub snapshot_id: String,
    pub snapshot_sha256: String,
    pub target_binding: SaveTargetBinding,
    pub target_fingerprint: Option<String>,
    pub target_exists: bool,
    pub quiescence: SaveQuiescenceRequirement,
    pub refusals: Vec<SaveRestoreRefusal>,
}

impl SaveRestorePreflight {
    pub fn ready(&self) -> bool {
        self.refusals.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveRestoreReceipt {
    pub transaction_id: String,
    pub snapshot_id: String,
    pub snapshot_sha256: String,
    pub target_binding: SaveTargetBinding,
    pub pre_restore_target_sha256: Option<String>,
    pub backup_snapshot_id: Option<String>,
    pub backup_snapshot_path: Option<PathBuf>,
    pub post_restore_expected_sha256: String,
    pub post_restore_actual_sha256: String,
    pub quiescence: SaveQuiescenceRequirement,
    pub applied_unix_seconds: u64,
    pub target_was_missing: bool,
    pub rollback_eligible: bool,
    pub receipt_path: PathBuf,
    /// For a restore that created the file (`target_was_missing`): the
    /// (device, inode) of the file it published. Undo removes that file only
    /// while both its bytes and this identity are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_restore_identity: Option<(u64, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveRestoreApplyOptions {
    pub backup_root: PathBuf,
    pub receipt_root: PathBuf,
    pub now_unix_seconds: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveRestoreResult {
    pub receipt: SaveRestoreReceipt,
    pub backup_snapshot: Option<SaveSnapshot>,
}

#[derive(Debug)]
pub enum SaveRestoreError {
    Refused(SaveRestoreRefusal),
    Snapshot(SaveSnapshotError),
    Io { path: PathBuf, detail: String },
}

impl std::fmt::Display for SaveRestoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => write!(f, "save restore refused: {reason}"),
            Self::Snapshot(error) => write!(f, "save restore snapshot failed: {error}"),
            Self::Io { path, detail } => {
                write!(f, "save restore I/O at {}: {detail}", path.display())
            }
        }
    }
}
impl std::error::Error for SaveRestoreError {}

impl From<SaveSnapshotError> for SaveRestoreError {
    fn from(value: SaveSnapshotError) -> Self {
        Self::Snapshot(value)
    }
}

#[derive(Debug)]
pub enum SaveSnapshotError {
    Io {
        path: PathBuf,
        detail: String,
    },
    InvalidPath {
        path: PathBuf,
        detail: String,
    },
    SourceChanged(PathBuf),
    InsufficientSpace {
        available: u64,
        required: u64,
    },
    EmulatorRunning,
    /// Another program has the save open (kernel evidence).
    CardInUse,
    EmulatorUseUnknown,
    TooManyFiles,
    TooLarge,
    Serialization(String),
}

impl std::fmt::Display for SaveSnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io { path, detail } => {
                write!(f, "save snapshot I/O at {}: {detail}", path.display())
            }
            Self::InvalidPath { path, detail } => {
                write!(f, "unsafe save path {}: {detail}", path.display())
            }
            Self::SourceChanged(path) => write!(
                f,
                "save changed while being snapshotted: {}",
                path.display()
            ),
            Self::InsufficientSpace {
                available,
                required,
            } => write!(
                f,
                "not enough snapshot space: {available} available, {required} required"
            ),
            Self::EmulatorRunning => write!(
                f,
                "close the emulator before snapshotting or restoring this save"
            ),
            Self::CardInUse => write!(
                f,
                "the memory card is open in another program; close programs using this card and try again"
            ),
            Self::EmulatorUseUnknown => write!(
                f,
                "the emulator may still be using this save; close it before continuing"
            ),
            Self::TooManyFiles => write!(f, "save snapshot contains too many files"),
            Self::TooLarge => write!(f, "save snapshot is larger than the safety limit"),
            Self::Serialization(detail) => write!(f, "save snapshot manifest error: {detail}"),
        }
    }
}
impl std::error::Error for SaveSnapshotError {}

pub fn default_snapshot_root() -> crate::Result<PathBuf> {
    Ok(crate::app_dirs::data_dir()?.join("snapshots"))
}

/// EmuWiz-owned folders for single-file restores: pre-restore backups and the
/// receipts (journals) that Undo reads. Kept apart from `snapshots` so a
/// backup never appears in a game's snapshot history.
pub fn default_single_file_restore_roots() -> crate::Result<(PathBuf, PathBuf)> {
    let data = crate::app_dirs::data_dir()?;
    Ok((data.join("restore-backups"), data.join("restore-receipts")))
}

pub fn assess_snapshot_readiness(
    location: &SaveLocation,
    available_space_bytes: Option<u64>,
    required_space_bytes: u64,
    emulator_use: EmulatorUseStatus,
) -> SaveSnapshotReadiness {
    if !location.path.is_absolute() {
        return SaveSnapshotReadiness::PathUnsafe("path must be absolute".into());
    }
    match emulator_use {
        EmulatorUseStatus::Running => SaveSnapshotReadiness::EmulatorRunning,
        EmulatorUseStatus::CardInUse => SaveSnapshotReadiness::CardInUse,
        EmulatorUseStatus::Unknown => SaveSnapshotReadiness::EmulatorUseUnknown,
        EmulatorUseStatus::NotDetected => {
            available_space_bytes.map_or(SaveSnapshotReadiness::Ready, |available| {
                if available < required_space_bytes {
                    SaveSnapshotReadiness::InsufficientSpace {
                        available,
                        required: required_space_bytes,
                    }
                } else {
                    SaveSnapshotReadiness::Ready
                }
            })
        }
    }
}

pub fn create_snapshot(request: &SaveSnapshotRequest) -> Result<SaveSnapshot, SaveSnapshotError> {
    create_snapshot_checked(request, &|| true)
}

/// As [`create_snapshot`]; `still_consistent` is asked once more after the
/// copy, immediately before the snapshot is published. If it says no, the
/// copy is discarded and `SourceChanged` is returned.
pub fn create_snapshot_checked(
    request: &SaveSnapshotRequest,
    still_consistent: &dyn Fn() -> bool,
) -> Result<SaveSnapshot, SaveSnapshotError> {
    create_snapshot_from(&request.location.path, request, still_consistent, None)
}

/// The words shown with a snapshot made while EmuWiz could not tell whether
/// the game was open, in the list and when it is restored.
pub const MADE_WHILE_UNSURE: &str = "Made while EmuWiz couldn't tell whether the game was open. EmuWiz read the save twice and both readings matched, which shows only that the contents were the same at those two moments. It doesn't prove the save was complete or that the emulator was closed.";

/// Where checked copies are kept: a folder of their own beside the snapshot
/// folder (owner 2026-12-22), so that only the Save pages, which read both,
/// ever list them. Automatic steps and older EmuWiz versions read only the
/// snapshot folder and never mistake one for a backup made while the
/// emulator was closed.
pub fn checked_copy_root_beside(snapshot_root: &Path) -> PathBuf {
    snapshot_root.with_file_name("save-checked-copies")
}

/// The two kinds of snapshot, as a player tells them apart (owner
/// 2026-12-22): a readable, unchanged copy versus a backup proven safe while
/// the emulator was closed. A checked copy never replaces, clears out or
/// outranks a safe backup.
pub const CHECKED_COPY: &str = "Checked copy: the game may have been open";
pub const SAFE_BACKUP: &str = "Backup: the emulator was closed on this computer";
/// Said on the page where checked copies can be made.
pub const CHECKED_COPIES_KEPT: &str = "EmuWiz never removes checked copies by itself. They are kept in a folder of their own, apart from your other backups, and each takes as much space as the save until you remove it from that folder.";
/// Said on the Create snapshot button where only a checked copy can be made.
pub const CHECKED_COPY_HOVER: &str = "EmuWiz can't tell whether the game is open on this drive. It reads the save twice and keeps the snapshot only if both readings match, marked as a checked copy. Your save is only read.";

/// A snapshot of a save on a drive where EmuWiz cannot tell whether the game
/// is open (owner 2026-12-22: "Preserve safe, verified backups wherever
/// possible"). Only the save is read, never changed. It is read in full
/// before the copy and again after it, through the same reading as the
/// working copy ([`crate::save_storage_guard::fingerprint_save`]); the copy
/// must match the first reading and the two readings must be identical (the
/// same files, none added or missing, each the same file with the same size,
/// time and SHA-256). Otherwise nothing is kept and `SourceChanged` says so.
/// The snapshot is marked [`SaveSnapshotManifest::made_while_unsure`].
///
/// Callers come here only when the closure check answered "not known" on such
/// a drive; a running emulator or a save in use is refused as always. This
/// never makes a restore or Undo possible: those still refuse there.
pub(crate) fn create_snapshot_while_unsure(
    request: &SaveSnapshotRequest,
) -> Result<SaveSnapshot, SaveSnapshotError> {
    let path = &request.location.path;
    let before = crate::save_storage_guard::fingerprint_save(path).map_err(|detail| {
        SaveSnapshotError::InvalidPath {
            path: path.clone(),
            detail: format!("the save could not be read: {detail}"),
        }
    })?;
    #[cfg(test)]
    unsure_tests::BETWEEN_READS.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });
    let unchanged = |artifacts: &[SaveArtifact]| {
        #[cfg(test)]
        unsure_tests::AFTER_COPY.with(|hook| {
            if let Some(hook) = hook.borrow_mut().as_mut() {
                hook();
            }
        });
        artifacts.len() == before.0.len()
            && artifacts.iter().all(|artifact| {
                before.sha256_of(&artifact.relative_path) == Some(artifact.sha256.as_str())
            })
            && crate::save_storage_guard::fingerprint_save(path).as_ref() == Ok(&before)
    };
    create_snapshot_from(path, request, &|| true, Some(&unchanged))
}

#[cfg(test)]
pub(crate) mod unsure_tests;

/// A snapshot recorded for `request.location` whose bytes are taken from
/// another file, `source` (only read): the copy a carry-over restores to the
/// location, such as a multi-disc game's save kept under one disc's name
/// going to the game's playlist save name (#774). Every check of
/// [`create_snapshot`] applies.
pub fn create_snapshot_of_file_for(
    source: &Path,
    request: &SaveSnapshotRequest,
) -> Result<SaveSnapshot, SaveSnapshotError> {
    create_snapshot_from(source, request, &|| true, None)
}

/// [`create_snapshot_checked`] of `request.location`, with its files taken from
/// `source`.
/// Decides, from what was copied, whether the save stayed the same throughout.
type StayedTheSame<'a> = dyn Fn(&[SaveArtifact]) -> bool + 'a;

/// `unsure`: only from [`create_snapshot_while_unsure`], which then decides,
/// from what was copied, whether the save stayed the same throughout.
fn create_snapshot_from(
    source: &Path,
    request: &SaveSnapshotRequest,
    still_consistent: &dyn Fn() -> bool,
    unsure: Option<&StayedTheSame<'_>>,
) -> Result<SaveSnapshot, SaveSnapshotError> {
    let source = validate_source(source)?;
    match (request.emulator_use, unsure.is_some()) {
        (EmulatorUseStatus::Running, _) => return Err(SaveSnapshotError::EmulatorRunning),
        (EmulatorUseStatus::CardInUse, _) => return Err(SaveSnapshotError::CardInUse),
        (EmulatorUseStatus::Unknown, false) => return Err(SaveSnapshotError::EmulatorUseUnknown),
        (EmulatorUseStatus::Unknown, true) | (EmulatorUseStatus::NotDetected, _) => {}
    }
    let entries = collect_files(&source)?;
    let source_size = entries
        .iter()
        .map(|(_, metadata)| metadata.len())
        .sum::<u64>();
    if source_size > MAX_SNAPSHOT_BYTES {
        return Err(SaveSnapshotError::TooLarge);
    }
    if let Some(available) = request.available_space_bytes
        && available < source_size
    {
        return Err(SaveSnapshotError::InsufficientSpace {
            available,
            required: source_size,
        });
    }
    let snapshot_id = request.snapshot_id.clone().unwrap_or_else(|| {
        format!(
            "{}-{}",
            request.now_unix_seconds.unwrap_or_else(now_unix_seconds),
            short_path_token(&source)
        )
    });
    let game_dir = request.storage_root.join(
        request
            .game_identity
            .as_deref()
            .map(safe_component)
            .unwrap_or_else(|| "unknown-game".into()),
    );
    let final_path = game_dir.join(&snapshot_id);
    if final_path.exists() {
        return Err(SaveSnapshotError::InvalidPath {
            path: final_path,
            detail: "snapshot id already exists".into(),
        });
    }
    fs::create_dir_all(&game_dir).map_err(|error| io_error(&game_dir, error))?;
    let staging = game_dir.join(format!(".{snapshot_id}.partial-{}", std::process::id()));
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    fs::create_dir_all(staging.join("files")).map_err(|error| io_error(&staging, error))?;
    let result = build_snapshot_files(&source, &staging.join("files"), &entries);
    let result = match result {
        Ok(artifacts) => {
            let manifest = SaveSnapshotManifest {
                format_version: 1,
                snapshot_id: snapshot_id.clone(),
                game_identity: request.game_identity.clone(),
                platform: request.platform.clone(),
                emulator: request.location.emulator.clone(),
                emulator_profile: request.location.profile.clone(),
                original_save_path: request.location.path.clone(),
                artifact_type: request.location.artifact_type,
                provenance: request.location.provenance,
                snapshot_unix_seconds: request.now_unix_seconds.unwrap_or_else(now_unix_seconds),
                source_size_bytes: source_size,
                artifacts,
                completeness: SaveSnapshotCompleteness::Complete,
                made_while_unsure: unsure.is_some(),
            };
            let bytes = serde_json::to_vec_pretty(&manifest)
                .map_err(|error| SaveSnapshotError::Serialization(error.to_string()))?;
            write_file(&staging.join("manifest.json"), &bytes)?;
            if !still_consistent() || unsure.is_some_and(|same| !same(&manifest.artifacts)) {
                return Err(SaveSnapshotError::SourceChanged(
                    request.location.path.clone(),
                ))
                .inspect_err(|_| {
                    let _ = fs::remove_dir_all(&staging);
                });
            }
            fs::rename(&staging, &final_path).map_err(|error| io_error(&staging, error))?;
            // The file data is already durable (write_file). Make the
            // directory entries durable too, innermost first, so a power loss
            // after a restore cannot lose the backup the receipt names.
            for dir in [
                final_path.join("files"),
                final_path.clone(),
                game_dir.clone(),
            ] {
                sync_parent(&dir).map_err(|detail| SaveSnapshotError::InvalidPath {
                    path: dir.clone(),
                    detail: format!("could not make the snapshot folder durable: {detail}"),
                })?;
            }
            Ok(SaveSnapshot {
                manifest,
                storage_path: final_path,
            })
        }
        Err(error) => Err(error),
    };
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

pub fn verify_snapshot(snapshot: &SaveSnapshot) -> Result<(), SaveSnapshotError> {
    if snapshot.manifest.completeness != SaveSnapshotCompleteness::Complete {
        return Err(SaveSnapshotError::InvalidPath {
            path: snapshot.storage_path.clone(),
            detail: "snapshot is not complete".into(),
        });
    }
    for artifact in &snapshot.manifest.artifacts {
        let path = safe_join(
            &snapshot.storage_path.join("files"),
            &artifact.relative_path,
        )?;
        let (size, hash, _) = hash_and_metadata(&path)?;
        if size != artifact.size_bytes || hash != artifact.sha256 {
            return Err(SaveSnapshotError::SourceChanged(path));
        }
    }
    Ok(())
}

pub fn build_restore_plan(
    snapshot: &SaveSnapshot,
    destination: &SaveLocation,
    emulator_use: EmulatorUseStatus,
) -> SaveRestorePlan {
    let mut plan = SaveRestorePlan {
        readiness: SaveSnapshotReadiness::Ready,
        conflicts: Vec::new(),
        files_to_add: Vec::new(),
        files_to_replace: Vec::new(),
        unchanged_files: Vec::new(),
        current_save_newer: false,
        automatic_pre_restore_snapshot_required: true,
        apply_supported: false,
        required_space_bytes: snapshot.manifest.source_size_bytes,
    };
    if snapshot.manifest.completeness != SaveSnapshotCompleteness::Complete {
        plan.conflicts.push(SaveRestoreConflict::SnapshotIncomplete);
    }
    if snapshot.manifest.original_save_path != destination.path {
        plan.conflicts.push(SaveRestoreConflict::SourcePathMismatch);
    }
    if snapshot.manifest.emulator != destination.emulator {
        plan.conflicts.push(SaveRestoreConflict::EmulatorMismatch);
    }
    if snapshot.manifest.emulator_profile != destination.profile {
        plan.conflicts.push(SaveRestoreConflict::ProfileMismatch);
    }
    match emulator_use {
        EmulatorUseStatus::Running => plan.conflicts.push(SaveRestoreConflict::EmulatorRunning),
        EmulatorUseStatus::CardInUse => plan.conflicts.push(SaveRestoreConflict::CardInUse),
        EmulatorUseStatus::Unknown => plan.conflicts.push(SaveRestoreConflict::EmulatorUseUnknown),
        EmulatorUseStatus::NotDetected => {}
    }
    let current = collect_files(&destination.path)
        .unwrap_or_default()
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    for artifact in &snapshot.manifest.artifacts {
        let path = destination_artifact_path(&destination.path, &artifact.relative_path);
        match current.get(&artifact.relative_path) {
            None => plan.files_to_add.push(artifact.relative_path.clone()),
            Some(_) => match hash_and_metadata(&path) {
                Ok((size, hash, _modified))
                    if size == artifact.size_bytes && hash == artifact.sha256 =>
                {
                    plan.unchanged_files.push(artifact.relative_path.clone())
                }
                Ok((_, _, modified)) => {
                    plan.files_to_replace.push(artifact.relative_path.clone());
                    if modified
                        .is_some_and(|value| value > artifact.modified_unix_seconds.unwrap_or(0))
                    {
                        plan.current_save_newer = true;
                        plan.conflicts.push(SaveRestoreConflict::CurrentSaveNewer);
                    } else {
                        plan.conflicts.push(SaveRestoreConflict::CurrentSaveChanged);
                    }
                }
                Err(_) => plan.conflicts.push(SaveRestoreConflict::SnapshotUnreadable),
            },
        }
    }
    if !plan.conflicts.is_empty() {
        plan.readiness = SaveSnapshotReadiness::SourceChanged;
    }
    plan
}

/// Build a strict, single-file restore preflight.  This is intentionally
/// separate from the broad preview planner: callers must opt into the typed
/// target binding and explicit quiescence state before Apply is possible.
pub fn build_single_file_restore_preflight(
    snapshot: &SaveSnapshot,
    binding: &SaveTargetBinding,
    quiescence: SaveQuiescenceRequirement,
) -> SaveRestorePreflight {
    single_file_preflight(snapshot, binding, quiescence, None)
}

/// Whether a save state will load in the emulator that would load it now:
/// decided by the caller from the state's recorded origin (see
/// `save_library::state_origin`). Never guessed as compatible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StateCompatibility {
    /// Recorded game state made by the same emulator, the same exact build,
    /// and for a libretro core the same exact core file.
    Verified,
    /// Not proved either way (no record, or not enough recorded), with the
    /// reason shown to the person.
    Unknown(String),
    /// Recorded as made by another emulator, build or core, with the reason.
    Incompatible(String),
}

/// What a save-state restore may do: its compatibility, decided now, and
/// whether the person explicitly chose Try restore for a state of unknown
/// compatibility. An incompatible state never goes back over the original.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateRestoreGate {
    pub compatibility: StateCompatibility,
    pub try_unknown: bool,
}

impl StateRestoreGate {
    fn refusal(&self) -> Option<SaveRestoreRefusal> {
        match &self.compatibility {
            StateCompatibility::Verified => None,
            StateCompatibility::Unknown(_) if self.try_unknown => None,
            StateCompatibility::Unknown(reason) => Some(
                SaveRestoreRefusal::SaveStateCompatibilityUnknown(reason.clone()),
            ),
            StateCompatibility::Incompatible(reason) => {
                Some(SaveRestoreRefusal::SaveStateIncompatible(reason.clone()))
            }
        }
    }
}

/// The single-file preflight for a save state. Every check of
/// [`build_single_file_restore_preflight`] applies unchanged; the save-state
/// refusal alone is lifted, only as `gate` allows. Anything that is not a
/// save state is decided exactly as by the generic preflight.
pub fn build_state_restore_preflight(
    snapshot: &SaveSnapshot,
    binding: &SaveTargetBinding,
    quiescence: SaveQuiescenceRequirement,
    gate: &StateRestoreGate,
) -> SaveRestorePreflight {
    single_file_preflight(snapshot, binding, quiescence, Some(gate))
}

fn single_file_preflight(
    snapshot: &SaveSnapshot,
    binding: &SaveTargetBinding,
    quiescence: SaveQuiescenceRequirement,
    state: Option<&StateRestoreGate>,
) -> SaveRestorePreflight {
    let mut refusals = Vec::new();
    let snapshot_sha256 = snapshot
        .manifest
        .artifacts
        .first()
        .map(|artifact| artifact.sha256.clone())
        .unwrap_or_default();

    if snapshot.manifest.completeness != SaveSnapshotCompleteness::Complete {
        refusals.push(SaveRestoreRefusal::SnapshotIncomplete);
    }
    if snapshot.manifest.artifacts.len() != 1 {
        refusals.push(SaveRestoreRefusal::MultiFileRestoreNotSupported);
    }
    // One save-state family is restorable: a Snes9x state slot (owner
    // 2026-12-03, #367). Its snapshot must be Snes9x's, go back to the same
    // slot (the binding below pins the exact path) and carry the Snes9x
    // state header; it stays compatibility Unknown.
    let snes9x_state = snapshot.manifest.artifact_type == SaveArtifactType::SaveState
        && snapshot
            .manifest
            .emulator
            .as_deref()
            .is_some_and(|emulator| emulator.eq_ignore_ascii_case("snes9x"));
    if snes9x_state
        && !(crate::launch::snes9x_saves::is_state_slot(&snapshot.manifest.original_save_path)
            && snapshot_file_path(snapshot)
                .is_ok_and(|payload| crate::launch::snes9x_saves::is_restorable_state(&payload)))
    {
        refusals.push(SaveRestoreRefusal::SaveStateRestoreNotSupported);
    }
    if GenericSingleFileSaveFamily::from_artifact_type(snapshot.manifest.artifact_type).is_none()
        && !snes9x_state
    {
        let refusal = match snapshot.manifest.artifact_type {
            SaveArtifactType::MemoryCard
            | SaveArtifactType::PsMemoryCard
            | SaveArtifactType::DolphinMemoryCard
            | SaveArtifactType::Vmu => Some(SaveRestoreRefusal::SharedContainerRestoreNotSupported),
            SaveArtifactType::SaveState => match state {
                None => Some(SaveRestoreRefusal::SaveStateRestoreNotSupported),
                Some(gate) => gate.refusal(),
            },
            SaveArtifactType::SaveDirectory => {
                Some(SaveRestoreRefusal::MultiFileRestoreNotSupported)
            }
            artifact_type => Some(SaveRestoreRefusal::UnsupportedArtifactType(artifact_type)),
        };
        refusals.extend(refusal);
    }
    if binding.snapshot_id != snapshot.manifest.snapshot_id
        || binding.target_path != snapshot.manifest.original_save_path
        || binding.artifact_type != snapshot.manifest.artifact_type
        || binding.emulator != snapshot.manifest.emulator
        || binding.profile != snapshot.manifest.emulator_profile
        || (snapshot.manifest.game_identity.is_some()
            && binding.game_identity != snapshot.manifest.game_identity)
    {
        refusals.push(SaveRestoreRefusal::SnapshotAssociationMismatch);
    }
    if !safe_target_path(&binding.target_path) {
        refusals.push(SaveRestoreRefusal::TargetPathUnsafe);
    }
    let target_exists = match fs::symlink_metadata(&binding.target_path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            refusals.push(SaveRestoreRefusal::TargetSymlinkOrSpecial);
            true
        }
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(_) => {
            refusals.push(SaveRestoreRefusal::TargetPathUnsafe);
            false
        }
    };
    if let Some(parent) = binding.target_path.parent()
        && !safe_existing_parent(parent)
    {
        refusals.push(SaveRestoreRefusal::TargetPathUnsafe);
    }
    let target_fingerprint =
        if target_exists && !refusals.contains(&SaveRestoreRefusal::TargetSymlinkOrSpecial) {
            match hash_and_metadata(&binding.target_path) {
                Ok((_, hash, _)) => Some(hash),
                Err(_) => {
                    refusals.push(SaveRestoreRefusal::TargetPathUnsafe);
                    None
                }
            }
        } else {
            None
        };
    match quiescence {
        SaveQuiescenceRequirement::ConfirmedClosed => {}
        SaveQuiescenceRequirement::Running => refusals.push(SaveRestoreRefusal::EmulatorRunning),
        SaveQuiescenceRequirement::InUse => refusals.push(SaveRestoreRefusal::SaveInUse),
        SaveQuiescenceRequirement::Unknown => {
            refusals.push(SaveRestoreRefusal::EmulatorStateUnknown)
        }
    }
    if verify_snapshot(snapshot).is_err() {
        refusals.push(SaveRestoreRefusal::SnapshotUnreadable);
    }

    SaveRestorePreflight {
        snapshot_id: snapshot.manifest.snapshot_id.clone(),
        snapshot_sha256,
        target_binding: binding.clone(),
        target_fingerprint,
        target_exists,
        quiescence,
        refusals,
    }
}

/// Apply one exact single-file native save.  The function creates and verifies
/// a pre-restore snapshot before touching the destination, stages beside the
/// destination's filesystem, publishes with rename, and records a durable
/// receipt.  It never applies a directory, memory card, save state, or opaque
/// artifact.
pub fn apply_single_file_restore(
    snapshot: &SaveSnapshot,
    preflight: &SaveRestorePreflight,
    options: &SaveRestoreApplyOptions,
) -> Result<SaveRestoreResult, SaveRestoreError> {
    apply_single_file_restore_gated(snapshot, preflight, options, &|| true)
}

/// [`apply_single_file_restore`] with a last-moment gate. `still_safe` is
/// called after the journal is durable and immediately before the atomic
/// publication; if it returns false nothing is published, the journal is
/// discarded and the restore is refused as `SaveInUse`.
pub fn apply_single_file_restore_gated(
    snapshot: &SaveSnapshot,
    preflight: &SaveRestorePreflight,
    options: &SaveRestoreApplyOptions,
    still_safe: &dyn Fn() -> bool,
) -> Result<SaveRestoreResult, SaveRestoreError> {
    apply_single_file(snapshot, preflight, None, options, still_safe)
}

/// [`apply_single_file_restore_gated`] for a save state: the preflight is
/// rebuilt with `gate`, whose compatibility the caller decides again now, so
/// a build that changed since the preview refuses.
pub fn apply_state_restore_gated(
    snapshot: &SaveSnapshot,
    preflight: &SaveRestorePreflight,
    gate: &StateRestoreGate,
    options: &SaveRestoreApplyOptions,
    still_safe: &dyn Fn() -> bool,
) -> Result<SaveRestoreResult, SaveRestoreError> {
    apply_single_file(snapshot, preflight, Some(gate), options, still_safe)
}

fn apply_single_file(
    snapshot: &SaveSnapshot,
    preflight: &SaveRestorePreflight,
    state: Option<&StateRestoreGate>,
    options: &SaveRestoreApplyOptions,
    still_safe: &dyn Fn() -> bool,
) -> Result<SaveRestoreResult, SaveRestoreError> {
    // R4: nothing is put back into the ordinary folder while the version
    // installed beside, with its own saves, is the one Play uses.
    if crate::managed_emulator_install::beside::separate_copy_chosen_for(
        snapshot.manifest.emulator.as_deref(),
        &snapshot.manifest.original_save_path,
    ) {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::SeparateVersionChosen,
        ));
    }
    if !preflight.ready() {
        return Err(SaveRestoreError::Refused(
            preflight
                .refusals
                .first()
                .cloned()
                .unwrap_or(SaveRestoreRefusal::TargetBindingMismatch),
        ));
    }
    let current = single_file_preflight(
        snapshot,
        &preflight.target_binding,
        preflight.quiescence,
        state,
    );
    if current.snapshot_sha256 != preflight.snapshot_sha256
        || current.target_fingerprint != preflight.target_fingerprint
        || current.target_exists != preflight.target_exists
    {
        return Err(SaveRestoreError::Refused(
            if current.snapshot_sha256 != preflight.snapshot_sha256 {
                SaveRestoreRefusal::SnapshotHashChanged
            } else {
                SaveRestoreRefusal::DestinationChanged
            },
        ));
    }
    if !current.ready() {
        return Err(SaveRestoreError::Refused(
            current
                .refusals
                .first()
                .cloned()
                .unwrap_or(SaveRestoreRefusal::DestinationChanged),
        ));
    }

    let target = &preflight.target_binding.target_path;
    let parent = target
        .parent()
        .ok_or_else(|| SaveRestoreError::Refused(SaveRestoreRefusal::TargetPathUnsafe))?;
    ensure_directory(parent)?;
    ensure_directory_durable(&options.backup_root)
        .map_err(|_| SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed))?;
    ensure_directory_durable(&options.receipt_root)
        .map_err(|_| SaveRestoreError::Refused(SaveRestoreRefusal::ReceiptWriteFailed))?;
    verify_snapshot(snapshot)?;

    let transaction_id = format!(
        "save-restore-{}-{}",
        options.now_unix_seconds,
        short_path_token(target)
    );
    // Before anything is written: a record of this name would be replaced
    // (`persist_receipt` renames over it) and the earlier restore's Undo lost.
    if fs::symlink_metadata(options.receipt_root.join(format!("{transaction_id}.json"))).is_ok() {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::ReceiptNameTaken,
        ));
    }
    let backup_snapshot = if preflight.target_exists {
        let backup_request = SaveSnapshotRequest {
            location: SaveLocation {
                path: target.clone(),
                emulator: preflight.target_binding.emulator.clone(),
                profile: preflight.target_binding.profile.clone(),
                artifact_type: preflight.target_binding.artifact_type,
                provenance: SaveProvenance::ConfiguredPath,
            },
            game_identity: preflight.target_binding.game_identity.clone(),
            platform: None,
            storage_root: options.backup_root.clone(),
            available_space_bytes: None,
            snapshot_id: Some(format!("{transaction_id}-preimage")),
            now_unix_seconds: Some(options.now_unix_seconds),
            emulator_use: EmulatorUseStatus::NotDetected,
        };
        let backup = create_snapshot(&backup_request)
            .map_err(|_| SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed))?;
        verify_snapshot(&backup)
            .map_err(|_| SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed))?;
        // The backup's own folders are durable (create_snapshot); its entry in
        // backup_root must be too before the receipt that names it is.
        sync_parent(&options.backup_root)
            .map_err(|_| SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed))?;
        Some(backup)
    } else {
        None
    };

    if !live_target_matches(preflight) {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::DestinationChanged,
        ));
    }

    let source = snapshot_file_path(snapshot)?;
    let stage = parent.join(format!(
        ".{}.emuwiz-restore-stage-{}",
        target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("save"),
        short_path_token(Path::new(&transaction_id))
    ));
    if stage.exists() {
        return Err(SaveRestoreError::Refused(SaveRestoreRefusal::StagingFailed));
    }
    if let Err(error) = copy_and_verify(&source, &stage, &preflight.snapshot_sha256) {
        let _ = fs::remove_file(&stage);
        return Err(error);
    }
    if !live_target_matches(preflight) {
        let _ = fs::remove_file(&stage);
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::DestinationChanged,
        ));
    }
    // Journal first: the receipt is durable before the live save changes, so a
    // crash after publication still leaves a way to Undo. It names the bytes
    // the restore is about to publish; Undo re-hashes the target and refuses
    // unless those exact bytes are there, so a receipt for a restore that
    // never happened can only be refused, never applied.
    let receipt_path = options.receipt_root.join(format!("{transaction_id}.json"));
    let mut receipt = SaveRestoreReceipt {
        transaction_id,
        snapshot_id: preflight.snapshot_id.clone(),
        snapshot_sha256: preflight.snapshot_sha256.clone(),
        target_binding: preflight.target_binding.clone(),
        pre_restore_target_sha256: preflight.target_fingerprint.clone(),
        backup_snapshot_id: backup_snapshot
            .as_ref()
            .map(|backup| backup.manifest.snapshot_id.clone()),
        backup_snapshot_path: backup_snapshot
            .as_ref()
            .map(|backup| backup.storage_path.clone()),
        post_restore_expected_sha256: preflight.snapshot_sha256.clone(),
        post_restore_actual_sha256: preflight.snapshot_sha256.clone(),
        quiescence: preflight.quiescence,
        applied_unix_seconds: options.now_unix_seconds,
        target_was_missing: !preflight.target_exists,
        rollback_eligible: true,
        receipt_path,
        post_restore_identity: None,
    };
    if let Err(error) = persist_receipt(&receipt) {
        let _ = fs::remove_file(&stage);
        let _ = fs::remove_file(receipt.receipt_path.with_extension("json.partial"));
        return Err(error);
    }
    let discard_journal = |receipt: &SaveRestoreReceipt| {
        let _ = fs::remove_file(&receipt.receipt_path);
    };
    if !still_safe() {
        let _ = fs::remove_file(&stage);
        discard_journal(&receipt);
        return Err(SaveRestoreError::Refused(SaveRestoreRefusal::SaveInUse));
    }
    // A save that did not exist is published only if nothing appeared at
    // its name meanwhile: whatever appeared is left alone, and only our own
    // staged file is removed.
    let published = if preflight.target_exists {
        fs::rename(&stage, target)
    } else {
        rename_noreplace(&stage, target)
    };
    if let Err(error) = published {
        let _ = fs::remove_file(&stage);
        discard_journal(&receipt);
        if !preflight.target_exists && error.kind() == io::ErrorKind::AlreadyExists {
            return Err(SaveRestoreError::Refused(
                SaveRestoreRefusal::DestinationChanged,
            ));
        }
        return Err(SaveRestoreError::Io {
            path: target.clone(),
            detail: format!("atomic publication failed: {error}"),
        });
    }
    sync_parent(parent).map_err(|error| SaveRestoreError::Io {
        path: parent.to_path_buf(),
        detail: error,
    })?;
    if !preflight.target_exists {
        receipt.post_restore_identity = fs::symlink_metadata(target)
            .ok()
            .filter(|metadata| metadata.is_file())
            .map(|metadata| {
                use std::os::unix::fs::MetadataExt;
                (metadata.dev(), metadata.ino())
            });
    }

    let actual = match hash_and_metadata(target).map(|(_, hash, _)| hash) {
        Ok(actual) => actual,
        Err(error) => {
            let rollback = rollback_after_failed_restore(
                target,
                preflight,
                backup_snapshot.as_ref(),
                receipt.post_restore_identity,
            );
            return Err(if rollback.is_ok() {
                discard_journal(&receipt);
                SaveRestoreError::Snapshot(error)
            } else {
                SaveRestoreError::Refused(SaveRestoreRefusal::RollbackFailed)
            });
        }
    };
    if actual != preflight.snapshot_sha256 {
        let rollback = rollback_after_failed_restore(
            target,
            preflight,
            backup_snapshot.as_ref(),
            receipt.post_restore_identity,
        );
        return Err(if rollback.is_ok() {
            discard_journal(&receipt);
            SaveRestoreError::Refused(SaveRestoreRefusal::PostWriteVerificationFailed)
        } else {
            SaveRestoreError::Refused(SaveRestoreRefusal::RollbackFailed)
        });
    }
    receipt.post_restore_actual_sha256 = actual;
    persist_receipt(&receipt).map_err(|error| {
        let rollback = rollback_after_failed_restore(
            target,
            preflight,
            backup_snapshot.as_ref(),
            receipt.post_restore_identity,
        );
        if rollback.is_ok() {
            discard_journal(&receipt);
            error
        } else {
            SaveRestoreError::Refused(SaveRestoreRefusal::RollbackFailed)
        }
    })?;
    Ok(SaveRestoreResult {
        receipt,
        backup_snapshot,
    })
}

/// Receipts of single-file restores under `receipt_root`, newest first.
/// Unreadable or oversized files are skipped; nothing is repaired or removed.
///
/// Only receipts this module could have written are returned: a RetroArch
/// or Snes9x SRAM target or a Snes9x state slot, a file named after its transaction, and a backup that lives
/// under `backup_root` without links or `..`. Undo trusts a receipt's paths,
/// so anything else is ignored rather than offered.
pub fn list_single_file_restore_receipts(
    receipt_root: &Path,
    backup_root: &Path,
) -> Vec<SaveRestoreReceipt> {
    let Ok(entries) = fs::read_dir(receipt_root) else {
        return Vec::new();
    };
    let mut receipts = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
                && fs::symlink_metadata(path)
                    .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= 1024 * 1024)
        })
        .filter_map(|path| {
            let mut receipt: SaveRestoreReceipt =
                serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            // The file's own location decides where it lives, not its contents.
            let named_for_itself = path.file_stem().and_then(|stem| stem.to_str())
                == Some(receipt.transaction_id.as_str());
            let backup_ok = match (&receipt.backup_snapshot_path, receipt.target_was_missing) {
                (None, true) => true,
                (Some(backup), false) => {
                    backup.is_absolute()
                        && backup.starts_with(backup_root)
                        && backup
                            .components()
                            .all(|part| !matches!(part, Component::ParentDir))
                        && fs::symlink_metadata(backup).is_ok_and(|metadata| {
                            metadata.is_dir() && !metadata.file_type().is_symlink()
                        })
                }
                _ => false,
            };
            let binding = &receipt.target_binding;
            let emulator = binding.emulator.as_deref().unwrap_or_default();
            // The emulators whose closure the guard can prove, and the save
            // kinds restored for each: RetroArch SRAM and states, Snes9x SRAM
            // and state slots, FS-UAE states.
            let supported = match binding.artifact_type {
                SaveArtifactType::Sram => {
                    emulator.eq_ignore_ascii_case("retroarch")
                        || emulator.eq_ignore_ascii_case("snes9x")
                }
                SaveArtifactType::SaveState => {
                    emulator.eq_ignore_ascii_case("retroarch")
                        || emulator.eq_ignore_ascii_case("fs-uae")
                        || (emulator.eq_ignore_ascii_case("snes9x")
                            && crate::launch::snes9x_saves::is_state_slot(&binding.target_path))
                }
                _ => false,
            };
            if !named_for_itself || !backup_ok || !supported {
                return None;
            }
            receipt.receipt_path = path;
            Some(receipt)
        })
        .collect::<Vec<_>>();
    receipts.sort_by(|a, b| {
        b.applied_unix_seconds
            .cmp(&a.applied_unix_seconds)
            .then_with(|| b.transaction_id.cmp(&a.transaction_id))
    });
    receipts
}

/// Stale Undo (owner 2026-12-24): read afresh from the receipts beside this
/// one, a later restore of the same save that has not been undone means this
/// restore is no longer the last one, so its Undo would skip that one.
/// "Later" is a restore applied strictly later, not undone, whose written
/// bytes are the ones in the save now (`current`). A damaged record that may
/// be this save's refuses (owner 2026-12-24); another save's is skipped by
/// its name. Fails closed when the records cannot be read.
fn refuse_unless_last_restore(
    receipt: &SaveRestoreReceipt,
    current: &str,
) -> Result<(), SaveRestoreError> {
    let unreadable = |path: &Path| {
        SaveRestoreError::Refused(SaveRestoreRefusal::RestoreRecordsUnreadable(
            path.to_path_buf(),
        ))
    };
    let damaged =
        |path: PathBuf| SaveRestoreError::Refused(SaveRestoreRefusal::DamagedRestoreRecord(path));
    let this_save = &receipt.target_binding.target_path;
    // The tokens this save's records can carry: of its path as recorded, and
    // as the same path written plainly (a doubled `/`, a `.` part).
    let plain: PathBuf = this_save.components().collect();
    let this_tokens = [short_path_token(this_save), short_path_token(&plain)];
    let folder = receipt
        .receipt_path
        .parent()
        .ok_or_else(|| unreadable(&receipt.receipt_path))?;
    let entries = fs::read_dir(folder).map_err(|_| unreadable(folder))?;
    for entry in entries {
        let path = entry.map_err(|_| unreadable(folder))?.path();
        if path == receipt.receipt_path
            || path.extension().is_none_or(|extension| extension != "json")
        {
            continue;
        }
        // Whose it is, from its name alone (written by EmuWiz from the save's
        // path, see `apply_single_file_restore`): another save's restore is
        // never even opened, so its damage cannot block this one.
        //
        // Another path's token is proof enough here (ORACLE 2026-12-24):
        // every restore and Undo is bound to one path, which never runs
        // through a link (`safe_existing_parent`, checked in the preflight and
        // in Undo; a linked save is refused), and this Undo goes ahead only
        // while the bytes AT this path are exactly what its restore wrote. A
        // save renamed or moved and restored elsewhere was a restore of
        // another path; whatever it replaced has its own verified backup.
        // Not covered: one folder reachable by two paths through a bind
        // mount, or a save with a second hard link.
        let named = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(restore_receipt_name);
        if named
            .as_ref()
            .is_some_and(|(_, token)| !this_tokens.contains(token))
        {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            return Err(unreadable(&path));
        };
        if !metadata.is_file() {
            continue;
        }
        let bytes = if metadata.len() > 1024 * 1024 {
            None
        } else {
            Some(fs::read(&path).map_err(|_| unreadable(&path))?)
        };
        let parsed = bytes
            .as_deref()
            .map(serde_json::from_slice::<SaveRestoreReceipt>);
        match parsed {
            Some(Ok(mut other)) => {
                if other.transaction_id == receipt.transaction_id
                    || &other.target_binding.target_path != this_save
                {
                    continue;
                }
                other.receipt_path = path;
                // A later restore whose bytes are the ones there now (ORACLE
                // 2026-12-24): its Undo goes first. Judged by what it WROTE,
                // not by what it replaced: restoring the same backup again
                // after playing is caught, and one whose bytes are gone
                // blocks nothing. The receipt is written before the save
                // (journal first), so an interrupted restore can leave one
                // behind: if its bytes are not there it blocks nothing; if
                // they are (the same backup was already there), its own Undo
                // puts back its verified copy of those same bytes and marks
                // it undone, after which this Undo is judged afresh.
                // `current` is what the save holds now: for the plain Undo
                // that is this restore's bytes; for "keep my newer progress"
                // a later restore still standing there is caught too.
                let later = other.applied_unix_seconds > receipt.applied_unix_seconds
                    && other.post_restore_actual_sha256 == current;
                if later && !single_file_restore_undo_finished(&other) {
                    return Err(SaveRestoreError::Refused(
                        SaveRestoreRefusal::LaterRestoreStands,
                    ));
                }
            }
            // Complete JSON of another kind kept in this folder: not a
            // damaged restore record.
            Some(Err(_))
                if bytes
                    .as_deref()
                    .is_some_and(|b| serde_json::from_slice::<serde_json::Value>(b).is_ok()) => {}
            // Damaged (or too large to be one of ours).
            _ => {
                // Its name's time, written by EmuWiz, strictly older than
                // this restore: it cannot be a later restore of this save.
                if named
                    .as_ref()
                    .is_some_and(|(seconds, _)| *seconds < receipt.applied_unix_seconds)
                {
                    continue;
                }
                // Not named for a save: the readable beginning may still say
                // whose it is. Only a complete save path counts.
                if named.is_none()
                    && let Some(owner) = bytes.as_deref().and_then(readable_target_path)
                    && &owner != this_save
                {
                    continue;
                }
                return Err(damaged(path));
            }
        }
    }
    Ok(())
}

/// `save-restore-<seconds>-<token>`: the name `apply_single_file_restore`
/// gives a receipt, with the time it was applied and its save's path token.
fn restore_receipt_name(stem: &str) -> Option<(u64, String)> {
    let rest = stem.strip_prefix("save-restore-")?;
    let (seconds, token) = rest.split_once('-')?;
    let seconds = seconds.parse().ok()?;
    (token.len() == 12 && token.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| (seconds, token.to_string()))
}

/// The save path a cut-off receipt still names in full, if any: the
/// complete JSON string after `"target_path":`.
fn readable_target_path(bytes: &[u8]) -> Option<PathBuf> {
    let text = String::from_utf8_lossy(bytes);
    let key = "\"target_path\"";
    let after = text[text.find(key)? + key.len()..].trim_start();
    let after = after.strip_prefix(':')?.trim_start();
    if !after.starts_with('"') {
        return None;
    }
    let mut end = None;
    let mut escaped = false;
    for (i, c) in after.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => {
                end = Some(i);
                break;
            }
            _ => {}
        }
    }
    serde_json::from_str::<String>(&after[..=end?])
        .ok()
        .map(PathBuf::from)
}

/// Of restore records listed newest first, the newest whose Undo is not
/// finished (review B1, 2026-12-24): undoing restores of A, B and A again in
/// turn then reaches the save from before them, instead of undoing a
/// finished one again and swapping A and B for ever. A finished one only
/// when there is no other, because an older EmuWiz marked `.undone` before
/// it wrote.
pub fn newest_not_undone(
    newest_first: impl Iterator<Item = SaveRestoreReceipt>,
) -> Option<SaveRestoreReceipt> {
    let mut finished = None;
    for receipt in newest_first {
        if !single_file_restore_undo_finished(&receipt) {
            return Some(receipt);
        }
        finished.get_or_insert(receipt);
    }
    finished
}

/// Owner 2026-12-24: a damaged restore record is never deleted by EmuWiz.
/// Asked for by name, after the person confirmed, it is moved into
/// `set-aside` beside it, never over a file already there. Returns where it
/// is now. [`put_back_restore_record`] moves it back.
pub fn set_aside_damaged_restore_record(record: &Path) -> Result<PathBuf, String> {
    let fail = |why: &str| {
        format!(
            "{} was not moved: {why}. Nothing was changed.",
            record.display()
        )
    };
    let metadata = fs::symlink_metadata(record).map_err(|_| fail("it cannot be found"))?;
    if !metadata.is_file() || record.extension().is_none_or(|e| e != "json") {
        return Err(fail("it is not a restore record"));
    }
    // Checked again just before the move: only a record still damaged goes.
    if metadata.len() <= 1024 * 1024 {
        let bytes = fs::read(record).map_err(|_| fail("it cannot be read"))?;
        if serde_json::from_slice::<serde_json::Value>(&bytes).is_ok() {
            return Err(fail("it is readable now, so it is not set aside"));
        }
    }
    let folder = record.parent().ok_or_else(|| fail("it has no folder"))?;
    let kept = folder.join(SET_ASIDE_FOLDER);
    ensure_directory_durable(&kept).map_err(|_| fail("the set-aside folder could not be made"))?;
    let to = kept.join(record.file_name().ok_or_else(|| fail("it has no name"))?);
    rename_noreplace(record, &to).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            fail("a record with that name is already set aside")
        } else {
            fail(&error.to_string())
        }
    })?;
    let _ = sync_parent(folder);
    let _ = sync_parent(&kept);
    Ok(to)
}

/// Moves a set-aside restore record back where it was, never over a file.
pub fn put_back_restore_record(kept: &Path) -> Result<PathBuf, String> {
    let fail = |why: &str| {
        format!(
            "{} was not put back: {why}. Nothing was changed.",
            kept.display()
        )
    };
    let set_aside = kept.parent().ok_or_else(|| fail("it has no folder"))?;
    if set_aside
        .file_name()
        .is_none_or(|name| name != SET_ASIDE_FOLDER)
    {
        return Err(fail("it is not a set-aside record"));
    }
    let folder = set_aside.parent().ok_or_else(|| fail("it has no folder"))?;
    let to = folder.join(kept.file_name().ok_or_else(|| fail("it has no name"))?);
    rename_noreplace(kept, &to).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            fail("a record with that name is there again")
        } else {
            fail(&error.to_string())
        }
    })?;
    let _ = sync_parent(folder);
    let _ = sync_parent(set_aside);
    Ok(to)
}

/// The restore records set aside beside `receipt_root`, by name.
pub fn set_aside_restore_records(receipt_root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(receipt_root.join(SET_ASIDE_FOLDER)) else {
        return Vec::new();
    };
    let mut kept: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .collect();
    kept.sort();
    kept
}

/// Where damaged restore records go when the person sets them aside.
pub const SET_ASIDE_FOLDER: &str = "set-aside";

/// Undo a completed generic single-file restore only while the destination
/// still contains the bytes created by that transaction.
pub fn undo_single_file_restore(
    receipt: &SaveRestoreReceipt,
    quiescence: SaveQuiescenceRequirement,
) -> Result<(), SaveRestoreError> {
    undo_single_file_restore_gated(receipt, quiescence, &|| true)
}

/// As [`undo_single_file_restore`]; `still_safe` is asked once more after the
/// previous save has been staged, immediately before it is published over the
/// restored file. If it says no, the stage is discarded and `SaveInUse` is
/// returned with the restored file untouched.
pub fn undo_single_file_restore_gated(
    receipt: &SaveRestoreReceipt,
    quiescence: SaveQuiescenceRequirement,
    still_safe: &dyn Fn() -> bool,
) -> Result<(), SaveRestoreError> {
    undo_single_file_restore_inner(receipt, quiescence, still_safe, None).map(|_| ())
}

/// Where Undo keeps the save as it is now when it has been played since the
/// restore (see [`undo_single_file_restore_keeping_newer`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewerProgressKeep {
    pub backup_root: PathBuf,
    pub now_unix_seconds: u64,
}

/// Undo after the game was played since the restore (owner decision
/// 2026-12-06). The save no longer holds the bytes the restore published, so
/// the plain Undo refuses. This one, asked for by name and never run by
/// itself, first keeps a verified copy of the save as it is now in
/// `keep.backup_root`, then puts back the save from before the restore under
/// the same proof of closure. It returns where the newer progress was kept
/// (`None` when the save still held the restore's bytes, in which case this
/// is the plain Undo). The save is re-read just before it is replaced: bytes
/// that are not the ones kept are never overwritten.
pub fn undo_single_file_restore_keeping_newer(
    receipt: &SaveRestoreReceipt,
    quiescence: SaveQuiescenceRequirement,
    still_safe: &dyn Fn() -> bool,
    keep: &NewerProgressKeep,
) -> Result<Option<PathBuf>, SaveRestoreError> {
    undo_single_file_restore_inner(receipt, quiescence, still_safe, Some(keep))
}

/// A verified copy of the save as it is now, under `keep.backup_root`.
fn keep_newer_progress(
    receipt: &SaveRestoreReceipt,
    keep: &NewerProgressKeep,
    current: &str,
) -> Result<PathBuf, SaveRestoreError> {
    let binding = &receipt.target_binding;
    ensure_directory_durable(&keep.backup_root)
        .map_err(|_| SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed))?;
    let request = SaveSnapshotRequest {
        location: SaveLocation {
            path: binding.target_path.clone(),
            emulator: binding.emulator.clone(),
            profile: binding.profile.clone(),
            artifact_type: binding.artifact_type,
            provenance: SaveProvenance::ConfiguredPath,
        },
        game_identity: binding.game_identity.clone(),
        platform: None,
        storage_root: keep.backup_root.clone(),
        available_space_bytes: None,
        snapshot_id: Some(format!(
            "{}-newer-progress-{}",
            receipt.transaction_id, keep.now_unix_seconds
        )),
        now_unix_seconds: Some(keep.now_unix_seconds),
        emulator_use: EmulatorUseStatus::NotDetected,
    };
    let backup = create_snapshot(&request)
        .map_err(|_| SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed))?;
    verify_snapshot(&backup)
        .map_err(|_| SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed))?;
    sync_parent(&keep.backup_root)
        .map_err(|_| SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed))?;
    // What was kept must be exactly what is on disk now.
    let kept = snapshot_file_path(&backup)
        .and_then(|path| hash_and_metadata(&path).map_err(SaveRestoreError::Snapshot))
        .map(|(_, hash, _)| hash)?;
    if kept != current {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::DestinationChanged,
        ));
    }
    Ok(backup.storage_path)
}

fn undo_single_file_restore_inner(
    receipt: &SaveRestoreReceipt,
    quiescence: SaveQuiescenceRequirement,
    still_safe: &dyn Fn() -> bool,
    keep: Option<&NewerProgressKeep>,
) -> Result<Option<PathBuf>, SaveRestoreError> {
    // R4: undoing an earlier restore into the ordinary folder is a write too.
    if crate::managed_emulator_install::beside::separate_copy_chosen_for(
        receipt.target_binding.emulator.as_deref(),
        &receipt.target_binding.target_path,
    ) {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::SeparateVersionChosen,
        ));
    }
    match quiescence {
        SaveQuiescenceRequirement::ConfirmedClosed => {}
        SaveQuiescenceRequirement::Running => {
            return Err(SaveRestoreError::Refused(
                SaveRestoreRefusal::EmulatorRunning,
            ));
        }
        SaveQuiescenceRequirement::InUse => {
            return Err(SaveRestoreError::Refused(SaveRestoreRefusal::SaveInUse));
        }
        SaveQuiescenceRequirement::Unknown => {
            return Err(SaveRestoreError::Refused(
                SaveRestoreRefusal::EmulatorStateUnknown,
            ));
        }
    }
    if !receipt.rollback_eligible {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::DestinationChanged,
        ));
    }
    let target = &receipt.target_binding.target_path;
    if !safe_target_path(target)
        || target
            .parent()
            .is_none_or(|parent| !safe_existing_parent(parent))
    {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::TargetPathUnsafe,
        ));
    }
    if fs::symlink_metadata(target)
        .map(|metadata| metadata.file_type().is_symlink() || !metadata.is_file())
        .unwrap_or(true)
    {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::TargetSymlinkOrSpecial,
        ));
    }
    let current = hash_and_metadata(target)
        .map(|(_, hash, _)| hash)
        .map_err(SaveRestoreError::Snapshot)?;
    // Before anything is written (the newer progress kept, the markers, the
    // save): no later restore of this save may still stand there.
    refuse_unless_last_restore(receipt, &current)?;
    // Played since the restore: only the explicit variant goes on, and only
    // after the save as it is now has been kept and verified.
    let newer_kept = if current == receipt.post_restore_actual_sha256 {
        None
    } else {
        let keep = keep.ok_or(SaveRestoreError::Refused(
            SaveRestoreRefusal::DestinationChanged,
        ))?;
        Some(keep_newer_progress(receipt, keep, &current)?)
    };
    let live_is_what_was_kept = || {
        newer_kept.is_none() || hash_and_metadata(target).is_ok_and(|(_, hash, _)| hash == current)
    };
    // Recorded before the save is touched, so a restore that may have been
    // undone never again counts as having put its bytes there (save
    // tracking trusts identical bytes only from a restore that still
    // stands; review of #780, C2). If this Undo then fails, the save only
    // leaves tracking, the safe side.
    if receipt.target_was_missing {
        // The file the restore created is removed only while it is exactly
        // the one it published (bytes checked above, identity here) and the
        // emulator is still proved closed.
        let identity = fs::symlink_metadata(target).ok().map(|metadata| {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        });
        if receipt.post_restore_identity.is_none() || identity != receipt.post_restore_identity {
            return Err(SaveRestoreError::Refused(
                SaveRestoreRefusal::DestinationChanged,
            ));
        }
        if !still_safe() {
            return Err(SaveRestoreError::Refused(SaveRestoreRefusal::SaveInUse));
        }
    }
    mark_undo_not_finished(receipt)?;
    mark_undone(receipt)?;
    if receipt.target_was_missing {
        if !live_is_what_was_kept() {
            return Err(SaveRestoreError::Refused(
                SaveRestoreRefusal::DestinationChanged,
            ));
        }
        fs::remove_file(target).map_err(|error| SaveRestoreError::Io {
            path: target.clone(),
            detail: error.to_string(),
        })?;
        sync_parent(
            target
                .parent()
                .ok_or_else(|| SaveRestoreError::Refused(SaveRestoreRefusal::TargetPathUnsafe))?,
        )
        .map_err(|error| SaveRestoreError::Io {
            path: target.clone(),
            detail: error,
        })?;
        mark_undo_finished(receipt);
        return Ok(newer_kept);
    }
    let backup_root = receipt
        .backup_snapshot_path
        .as_deref()
        .ok_or(SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed))?;
    let backup = backup_root.join("files").join(
        target
            .file_name()
            .ok_or_else(|| SaveRestoreError::Refused(SaveRestoreRefusal::TargetPathUnsafe))?,
    );
    if fs::symlink_metadata(&backup)
        .map(|metadata| metadata.file_type().is_symlink() || !metadata.is_file())
        .unwrap_or(true)
    {
        return Err(SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed));
    }
    let backup_hash = hash_and_metadata(&backup)
        .map(|(_, hash, _)| hash)
        .map_err(SaveRestoreError::Snapshot)?;
    if receipt.pre_restore_target_sha256.as_deref() != Some(backup_hash.as_str()) {
        return Err(SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed));
    }
    let parent = target
        .parent()
        .ok_or_else(|| SaveRestoreError::Refused(SaveRestoreRefusal::TargetPathUnsafe))?;
    // An earlier Undo of this receipt that died mid-copy (kill, ENOSPC, EIO)
    // leaves its stage behind; it is ours, so it is cleared before copying.
    let prefix = stage_prefix(target, "undo", &short_path_token(&receipt.receipt_path));
    remove_owned_stale_stages(parent, &prefix);
    let stage = parent.join(unique_stage_name(&prefix));
    copy_and_verify(&backup, &stage, &backup_hash)?;
    // The file put back keeps the permissions of the one it replaces, as
    // far as the system allows: never a reason for an Undo to fail (the
    // copy has the usual permissions of a new file if it cannot).
    if let Ok(live) = fs::symlink_metadata(target)
        && live.is_file()
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::Permissions::from_mode(live.permissions().mode() & 0o7777);
        let _ = fs::set_permissions(&stage, mode);
        // The same group as the file it replaces, where the system allows
        // it. An exchanged image (an Xbox drive) must end up with the same
        // owner and group, exactly as its restore requires: refused before
        // anything changes when that is impossible.
        use std::os::unix::fs::MetadataExt;
        let _ = std::os::unix::fs::chown(&stage, None, Some(live.gid()));
        let owner = |m: &fs::Metadata| (m.uid(), m.gid());
        let same = fs::symlink_metadata(&stage).is_ok_and(|staged| owner(&staged) == owner(&live));
        if !same && large_file_swap::is_swap_receipt(receipt) {
            let _ = fs::remove_file(&stage);
            return Err(SaveRestoreError::Io {
                path: target.clone(),
                detail: "the drive belongs to another user account or group, so EmuWiz cannot put the earlier one back with the same owner".into(),
            });
        }
    }
    if !still_safe() {
        let _ = fs::remove_file(&stage);
        return Err(SaveRestoreError::Refused(SaveRestoreRefusal::SaveInUse));
    }
    if !live_is_what_was_kept() {
        let _ = fs::remove_file(&stage);
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::DestinationChanged,
        ));
    }
    if let Err(error) = fs::rename(&stage, target) {
        let _ = fs::remove_file(&stage);
        return Err(SaveRestoreError::Io {
            path: target.clone(),
            detail: format!("atomic undo publication failed: {error}"),
        });
    }
    #[cfg(test)]
    if UNDO_FAILS_AFTER_RENAME.with(|fail| fail.replace(false)) {
        return Err(SaveRestoreError::Io {
            path: parent.to_path_buf(),
            detail: "test: stopped after the rename".into(),
        });
    }
    sync_parent(parent).map_err(|error| SaveRestoreError::Io {
        path: parent.to_path_buf(),
        detail: error,
    })?;
    let restored = hash_and_metadata(target)
        .map(|(_, hash, _)| hash)
        .map_err(SaveRestoreError::Snapshot)?;
    if restored != backup_hash {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::PostWriteVerificationFailed,
        ));
    }
    mark_undo_finished(receipt);
    Ok(newer_kept)
}

fn undone_marker(receipt: &SaveRestoreReceipt) -> PathBuf {
    receipt.receipt_path.with_extension("undone")
}

#[cfg(test)]
thread_local! {
    /// Test only: the next single-file Undo fails right after its rename.
    pub(crate) static UNDO_FAILS_AFTER_RENAME: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
    /// Test only: the next verified copy fails part way, as a full disk does.
    pub(crate) static COPY_FAILS_MIDWAY: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Written before an Undo starts (before `.undone`) and removed only once it
/// has put the earlier save back and checked it; also written when a restore
/// writes a receipt that an earlier Undo marked `.undone`. So `.undone`
/// without it is a finished Undo, which is also how every record an older
/// EmuWiz left (`.undone` alone, after its Undo) is read; `.undone` with it
/// is an Undo that did not finish, or a restore made again since.
fn undo_not_finished_marker(receipt: &SaveRestoreReceipt) -> PathBuf {
    receipt.receipt_path.with_extension("undo-not-finished")
}

fn mark_undo_not_finished(receipt: &SaveRestoreReceipt) -> Result<(), SaveRestoreError> {
    let marker = undo_not_finished_marker(receipt);
    fs::File::create(&marker)
        .and_then(|file| file.sync_all())
        .map_err(|error| SaveRestoreError::Io {
            path: marker.clone(),
            detail: format!("could not record the Undo: {error}"),
        })?;
    if let Some(parent) = marker.parent() {
        sync_parent(parent).map_err(|error| SaveRestoreError::Io {
            path: parent.to_path_buf(),
            detail: error,
        })?;
    }
    Ok(())
}

/// After an Undo put the earlier save back and it was checked. Best effort:
/// the Undo has already happened, so failing to record it is not reported
/// as a failure (the restore is then offered again only through the
/// explained played-since step, which keeps a verified copy first).
fn mark_undo_finished(receipt: &SaveRestoreReceipt) {
    let marker = undo_not_finished_marker(receipt);
    if fs::remove_file(&marker).is_ok()
        && let Some(parent) = marker.parent()
    {
        let _ = sync_parent(parent);
    }
}

/// Settles an Undo that put the earlier save back but could not record it
/// (a crash between the rename and the record, a record that could not be
/// written): when the save is seen holding exactly the bytes from before the
/// restore, that Undo is recorded as finished. Changes nothing otherwise.
pub fn settle_undo_from_save(receipt: &SaveRestoreReceipt, live_sha256: &str) {
    if single_file_restore_undone(receipt)
        && receipt.pre_restore_target_sha256.as_deref() == Some(live_sha256)
    {
        mark_undo_finished(receipt);
    }
}

/// Whether an Undo of this restore really finished (the earlier save was put
/// back and verified), including an Undo an older EmuWiz finished.
pub fn single_file_restore_undo_finished(receipt: &SaveRestoreReceipt) -> bool {
    single_file_restore_undone(receipt)
        && fs::symlink_metadata(undo_not_finished_marker(receipt)).is_err()
}

fn mark_undone(receipt: &SaveRestoreReceipt) -> Result<(), SaveRestoreError> {
    let marker = undone_marker(receipt);
    if single_file_restore_undone(receipt) {
        return Ok(());
    }
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
        .and_then(|file| file.sync_all())
        .map_err(|error| SaveRestoreError::Io {
            path: marker.clone(),
            detail: format!("could not record the Undo: {error}"),
        })?;
    if let Some(parent) = marker.parent() {
        sync_parent(parent).map_err(|error| SaveRestoreError::Io {
            path: parent.to_path_buf(),
            detail: error,
        })?;
    }
    Ok(())
}

/// Whether an Undo of this restore was started (and so the restore may no
/// longer stand). Kept beside the receipt; the receipt itself is unchanged.
pub fn single_file_restore_undone(receipt: &SaveRestoreReceipt) -> bool {
    fs::symlink_metadata(undone_marker(receipt)).is_ok_and(|metadata| metadata.is_file())
}

fn snapshot_file_path(snapshot: &SaveSnapshot) -> Result<PathBuf, SaveRestoreError> {
    let artifact = snapshot
        .manifest
        .artifacts
        .first()
        .ok_or(SaveRestoreError::Refused(
            SaveRestoreRefusal::SnapshotUnreadable,
        ))?;
    safe_join(
        &snapshot.storage_path.join("files"),
        &artifact.relative_path,
    )
    .map_err(SaveRestoreError::Snapshot)
}

fn safe_target_path(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::Prefix(_)))
}

/// Renames `from` to `to`, never over something already at `to` (EEXIST).
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let name = |path: &Path| {
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in name"))
    };
    let (from, to) = (name(from)?, name(to)?);
    // SAFETY: both are valid NUL-terminated paths; RENAME_NOREPLACE makes
    // the kernel refuse rather than replace a file at `to`.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn safe_existing_parent(path: &Path) -> bool {
    let mut current = Some(path);
    while let Some(candidate) = current {
        let Ok(metadata) = fs::symlink_metadata(candidate) else {
            return false;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return false;
        }
        let Some(parent) = candidate.parent() else {
            break;
        };
        if parent == candidate {
            break;
        }
        current = Some(parent);
    }
    true
}

fn live_target_matches(preflight: &SaveRestorePreflight) -> bool {
    match (
        preflight.target_exists,
        fs::symlink_metadata(&preflight.target_binding.target_path),
    ) {
        (false, Err(error)) if error.kind() == io::ErrorKind::NotFound => true,
        (true, Ok(metadata)) if metadata.is_file() && !metadata.file_type().is_symlink() => {
            hash_and_metadata(&preflight.target_binding.target_path)
                .map(|(_, hash, _)| Some(hash) == preflight.target_fingerprint)
                .unwrap_or(false)
        }
        _ => false,
    }
}

/// As [`ensure_directory`], and makes every folder it had to create durable
/// (each new folder and the existing parent that now lists the first one).
fn ensure_directory_durable(path: &Path) -> Result<(), SaveRestoreError> {
    let mut created = Vec::new();
    let mut cursor = path;
    while fs::symlink_metadata(cursor).is_err() {
        created.push(cursor.to_path_buf());
        match cursor.parent() {
            Some(parent) => cursor = parent,
            None => break,
        }
    }
    ensure_directory(path)?;
    if created.is_empty() {
        return Ok(());
    }
    for dir in created.iter().chain(std::iter::once(&cursor.to_path_buf())) {
        sync_parent(dir).map_err(|detail| SaveRestoreError::Io {
            path: dir.clone(),
            detail,
        })?;
    }
    Ok(())
}

fn ensure_directory(path: &Path) -> Result<(), SaveRestoreError> {
    fs::create_dir_all(path).map_err(|error| SaveRestoreError::Io {
        path: path.to_path_buf(),
        detail: error.to_string(),
    })?;
    let metadata = fs::symlink_metadata(path).map_err(|error| SaveRestoreError::Io {
        path: path.to_path_buf(),
        detail: error.to_string(),
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::TargetPathUnsafe,
        ));
    }
    Ok(())
}

/// Copies `source` to a new file at `destination` and checks its hash. The
/// destination is created with `create_new`; on any failure after that (read,
/// write, sync or hash mismatch) the partial file is removed, so a failed
/// attempt never blocks the next one.
fn copy_and_verify(
    source: &Path,
    destination: &Path,
    expected_sha256: &str,
) -> Result<(), SaveRestoreError> {
    let mut input = File::open(source).map_err(|error| SaveRestoreError::Io {
        path: source.to_path_buf(),
        detail: error.to_string(),
    })?;
    let mut output = File::options()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|error| SaveRestoreError::Io {
            path: destination.to_path_buf(),
            detail: error.to_string(),
        })?;
    // Test only: a disk filling part way, through the same clean-up below.
    #[cfg(test)]
    let fails_midway = COPY_FAILS_MIDWAY.with(|fail| fail.replace(false));
    #[cfg(not(test))]
    let fails_midway = false;
    let result = if fails_midway {
        use std::io::Write;
        let _ = output.write_all(b"partial");
        Err(SaveRestoreError::Io {
            path: destination.to_path_buf(),
            detail: std::io::Error::from_raw_os_error(28).to_string(),
        })
    } else {
        copy_into(
            &mut input,
            &mut output,
            source,
            destination,
            expected_sha256,
        )
    };
    if result.is_err() {
        drop(output);
        let _ = fs::remove_file(destination);
    }
    result
}

fn copy_into(
    input: &mut File,
    output: &mut File,
    source: &Path,
    destination: &Path,
    expected_sha256: &str,
) -> Result<(), SaveRestoreError> {
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = input
            .read(&mut buffer)
            .map_err(|error| SaveRestoreError::Io {
                path: source.to_path_buf(),
                detail: error.to_string(),
            })?;
        if count == 0 {
            break;
        }
        output
            .write_all(&buffer[..count])
            .map_err(|error| SaveRestoreError::Io {
                path: destination.to_path_buf(),
                detail: error.to_string(),
            })?;
        digest.update(&buffer[..count]);
    }
    output.sync_all().map_err(|error| SaveRestoreError::Io {
        path: destination.to_path_buf(),
        detail: error.to_string(),
    })?;
    let actual = hex_digest(digest);
    if actual != expected_sha256 {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::StagedHashMismatch,
        ));
    }
    Ok(())
}

/// `.<save>.emuwiz-<kind>-stage-<token>`: the fixed part of a stage name,
/// so a leftover is attributable to its save and its receipt or target.
fn stage_prefix(target: &Path, kind: &str, token: &str) -> String {
    format!(
        ".{}.emuwiz-{kind}-stage-{token}",
        target
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("save")
    )
}

/// A stage name unique to this attempt (process id and a per-process
/// counter), so a leftover from an earlier attempt can never collide with it.
fn unique_stage_name(prefix: &str) -> String {
    static ATTEMPT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        ATTEMPT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Removes leftover stage files of our own in `parent`: regular files only
/// (lstat, never following a symlink) whose name starts with `prefix`. A
/// name that merely resembles a stage but is a symlink, directory or special
/// file is left alone.
fn remove_owned_stale_stages(parent: &Path, prefix: &str) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(prefix) {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path)
            .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        {
            let _ = fs::remove_file(&path);
        }
    }
}

fn rollback_after_failed_restore(
    target: &Path,
    preflight: &SaveRestorePreflight,
    backup: Option<&SaveSnapshot>,
    created: Option<(u64, u64)>,
) -> Result<(), SaveRestoreError> {
    let current = fs::symlink_metadata(target).map_err(|error| SaveRestoreError::Io {
        path: target.to_path_buf(),
        detail: error.to_string(),
    })?;
    if current.file_type().is_symlink() || !current.is_file() {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::TargetSymlinkOrSpecial,
        ));
    }
    if hash_and_metadata(target)
        .map(|(_, hash, _)| hash != preflight.snapshot_sha256)
        .unwrap_or(true)
    {
        return Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::DestinationChanged,
        ));
    }
    if !preflight.target_exists {
        // Only the file this restore created: same bytes and same identity.
        let identity = {
            use std::os::unix::fs::MetadataExt;
            Some((current.dev(), current.ino()))
        };
        if created.is_some_and(|created| Some(created) == identity)
            && hash_and_metadata(target)
                .map(|(_, hash, _)| hash == preflight.snapshot_sha256)
                .unwrap_or(false)
        {
            fs::remove_file(target).map_err(|error| SaveRestoreError::Io {
                path: target.to_path_buf(),
                detail: error.to_string(),
            })?;
        }
        return Ok(());
    }
    let backup = backup.ok_or(SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed))?;
    let source = snapshot_file_path(backup)?;
    let parent = target
        .parent()
        .ok_or_else(|| SaveRestoreError::Refused(SaveRestoreRefusal::TargetPathUnsafe))?;
    let prefix = stage_prefix(target, "rollback", &short_path_token(target));
    remove_owned_stale_stages(parent, &prefix);
    let stage = parent.join(unique_stage_name(&prefix));
    copy_and_verify(
        &source,
        &stage,
        preflight.target_fingerprint.as_deref().unwrap_or_default(),
    )?;
    if let Err(error) = fs::rename(&stage, target) {
        let _ = fs::remove_file(&stage);
        return Err(SaveRestoreError::Io {
            path: target.to_path_buf(),
            detail: error.to_string(),
        });
    }
    Ok(())
}

fn persist_receipt(receipt: &SaveRestoreReceipt) -> Result<(), SaveRestoreError> {
    // A restore writing this receipt again is not undone, whatever an
    // earlier Undo of the same record finished.
    if single_file_restore_undone(receipt) {
        mark_undo_not_finished(receipt)?;
    }
    let bytes = serde_json::to_vec_pretty(receipt).map_err(|error| SaveRestoreError::Io {
        path: receipt.receipt_path.clone(),
        detail: error.to_string(),
    })?;
    let staging = receipt.receipt_path.with_extension("json.partial");
    write_file(&staging, &bytes).map_err(SaveRestoreError::Snapshot)?;
    fs::rename(&staging, &receipt.receipt_path).map_err(|error| SaveRestoreError::Io {
        path: receipt.receipt_path.clone(),
        detail: error.to_string(),
    })?;
    if let Some(parent) = receipt.receipt_path.parent() {
        sync_parent(parent).map_err(|detail| SaveRestoreError::Io {
            path: parent.to_path_buf(),
            detail,
        })?;
    }
    Ok(())
}

/// fsync of a directory: makes its entries (renames, new files) durable.
fn sync_parent(path: &Path) -> Result<(), String> {
    #[cfg(test)]
    sync_log::record(path);
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|error| error.to_string())
}

/// Test-only record of directory fsyncs, in order, for this thread.
#[cfg(test)]
pub(crate) mod sync_log {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    thread_local! {
        static SYNCED: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
    }
    pub(super) fn record(path: &Path) {
        SYNCED.with(|synced| synced.borrow_mut().push(path.to_path_buf()));
    }
    /// Directory fsyncs since the last call, oldest first.
    pub(crate) fn take() -> Vec<PathBuf> {
        SYNCED.with(|synced| std::mem::take(&mut *synced.borrow_mut()))
    }
}

fn validate_source(path: &Path) -> Result<PathBuf, SaveSnapshotError> {
    if !path.is_absolute() {
        return Err(SaveSnapshotError::InvalidPath {
            path: path.to_path_buf(),
            detail: "path must be absolute".into(),
        });
    }
    let metadata = fs::symlink_metadata(path).map_err(|error| io_error(path, error))?;
    if metadata.file_type().is_symlink() {
        return Err(SaveSnapshotError::InvalidPath {
            path: path.to_path_buf(),
            detail: "symlink source is refused".into(),
        });
    }
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(SaveSnapshotError::InvalidPath {
            path: path.to_path_buf(),
            detail: "not a regular file or directory".into(),
        });
    }
    Ok(path.to_path_buf())
}

pub(crate) fn collect_files(
    source: &Path,
) -> Result<Vec<(PathBuf, fs::Metadata)>, SaveSnapshotError> {
    let metadata = fs::symlink_metadata(source).map_err(|error| io_error(source, error))?;
    if metadata.is_file() {
        return Ok(vec![(
            PathBuf::from(source.file_name().unwrap_or_default()),
            metadata,
        )]);
    }
    let mut files = Vec::new();
    collect_directory(source, source, 0, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

fn collect_directory(
    source: &Path,
    directory: &Path,
    depth: usize,
    files: &mut Vec<(PathBuf, fs::Metadata)>,
) -> Result<(), SaveSnapshotError> {
    if depth > MAX_SNAPSHOT_DEPTH {
        return Err(SaveSnapshotError::TooManyFiles);
    }
    let mut entries = fs::read_dir(directory)
        .map_err(|error| io_error(directory, error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| io_error(directory, error))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if files.len() >= MAX_SNAPSHOT_FILES {
            return Err(SaveSnapshotError::TooManyFiles);
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|error| io_error(&path, error))?;
        if metadata.file_type().is_symlink() {
            return Err(SaveSnapshotError::InvalidPath {
                path,
                detail: "symlink inside save is refused".into(),
            });
        }
        if metadata.is_dir() {
            collect_directory(source, &path, depth + 1, files)?;
        } else if metadata.is_file() {
            files.push((
                path.strip_prefix(source).unwrap_or(&path).to_path_buf(),
                metadata,
            ));
        }
    }
    Ok(())
}

fn destination_artifact_path(destination: &Path, relative: &Path) -> PathBuf {
    if destination.is_file() {
        destination.to_path_buf()
    } else {
        destination.join(relative)
    }
}

fn build_snapshot_files(
    source: &Path,
    destination: &Path,
    entries: &[(PathBuf, fs::Metadata)],
) -> Result<Vec<SaveArtifact>, SaveSnapshotError> {
    let mut artifacts = Vec::with_capacity(entries.len());
    for (relative, before) in entries {
        let source_path = if source.is_file() {
            source.to_path_buf()
        } else {
            safe_join(source, relative)?
        };
        let destination_path = safe_join(destination, relative)?;
        if let Some(parent) = destination_path.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        let mut input = File::open(&source_path).map_err(|error| io_error(&source_path, error))?;
        let mut output =
            File::create(&destination_path).map_err(|error| io_error(&destination_path, error))?;
        let mut digest = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut size = 0u64;
        loop {
            let count = input
                .read(&mut buffer)
                .map_err(|error| io_error(&source_path, error))?;
            if count == 0 {
                break;
            }
            output
                .write_all(&buffer[..count])
                .map_err(|error| io_error(&destination_path, error))?;
            digest.update(&buffer[..count]);
            size = size.saturating_add(count as u64);
            if size > MAX_SNAPSHOT_BYTES {
                return Err(SaveSnapshotError::TooLarge);
            }
        }
        output
            .sync_all()
            .map_err(|error| io_error(&destination_path, error))?;
        let after = fs::metadata(&source_path).map_err(|error| io_error(&source_path, error))?;
        if after.len() != before.len() || after.modified().ok() != before.modified().ok() {
            return Err(SaveSnapshotError::SourceChanged(source_path));
        }
        let modified_unix_seconds = after
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|value| value.as_secs());
        artifacts.push(SaveArtifact {
            relative_path: if source.is_file() {
                PathBuf::from(source.file_name().unwrap_or_default())
            } else {
                relative.clone()
            },
            size_bytes: size,
            sha256: hex_digest(digest),
            modified_unix_seconds,
        });
    }
    Ok(artifacts)
}

fn hash_and_metadata(path: &Path) -> Result<(u64, String, Option<u64>), SaveSnapshotError> {
    let metadata = fs::metadata(path).map_err(|error| io_error(path, error))?;
    let mut file = File::open(path).map_err(|error| io_error(path, error))?;
    let mut digest = Sha256::new();
    let mut size = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| io_error(path, error))?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
        size += count as u64;
    }
    Ok((
        size,
        hex_digest(digest),
        metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|value| value.as_secs()),
    ))
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), SaveSnapshotError> {
    let mut file = File::create(path).map_err(|error| io_error(path, error))?;
    file.write_all(bytes)
        .map_err(|error| io_error(path, error))?;
    file.sync_all().map_err(|error| io_error(path, error))
}

fn safe_join(root: &Path, relative: &Path) -> Result<PathBuf, SaveSnapshotError> {
    if relative.is_absolute()
        || relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(SaveSnapshotError::InvalidPath {
            path: relative.to_path_buf(),
            detail: "relative path escapes root".into(),
        });
    }
    Ok(root.join(relative))
}

fn io_error(path: &Path, error: io::Error) -> SaveSnapshotError {
    SaveSnapshotError::Io {
        path: path.to_path_buf(),
        detail: error.to_string(),
    }
}
fn safe_component(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}
fn short_path_token(path: &Path) -> String {
    let mut digest = Sha256::new();
    digest.update(path.to_string_lossy().as_bytes());
    hex_digest(digest)[..12].to_string()
}
fn hex_digest(digest: Sha256) -> String {
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
fn now_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use tempfile::tempdir;

    fn request(source: &Path, storage: &Path) -> SaveSnapshotRequest {
        SaveSnapshotRequest {
            location: SaveLocation {
                path: source.to_path_buf(),
                emulator: Some("TestEmulator".into()),
                profile: Some("test-profile".into()),
                artifact_type: SaveArtifactType::Sram,
                provenance: SaveProvenance::UserSpecified,
            },
            game_identity: Some("game-1".into()),
            platform: Some("Test".into()),
            storage_root: storage.to_path_buf(),
            available_space_bytes: Some(1024 * 1024),
            snapshot_id: Some("snapshot-1".into()),
            now_unix_seconds: Some(100),
            emulator_use: EmulatorUseStatus::NotDetected,
        }
    }

    #[test]
    fn single_file_snapshot_hashes_and_verifies() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        fs::write(&source, b"save").unwrap();
        let snapshot = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        assert_eq!(snapshot.manifest.artifacts.len(), 1);
        verify_snapshot(&snapshot).unwrap();
        assert!(snapshot.storage_path.join("manifest.json").is_file());
    }

    #[test]
    fn directory_snapshot_is_deterministic_and_save_states_remain_distinct() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("savedata");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("slot10"), b"10").unwrap();
        fs::write(source.join("slot2"), b"2").unwrap();
        let mut first = request(&source, &dir.path().join("a"));
        first.location.artifact_type = SaveArtifactType::SaveDirectory;
        first.snapshot_id = Some("first".into());
        let mut second = request(&source, &dir.path().join("b"));
        second.location.artifact_type = SaveArtifactType::SaveState;
        second.snapshot_id = Some("second".into());
        let one = create_snapshot(&first).unwrap();
        let two = create_snapshot(&second).unwrap();
        let paths = one
            .manifest
            .artifacts
            .iter()
            .map(|a| &a.relative_path)
            .collect::<Vec<_>>();
        assert_eq!(
            paths,
            two.manifest
                .artifacts
                .iter()
                .map(|a| &a.relative_path)
                .collect::<Vec<_>>()
        );
        assert!(two.manifest.artifact_type.is_save_state());
    }

    #[test]
    fn symlinks_and_insufficient_space_refuse_without_a_complete_snapshot() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save");
        fs::write(&source, b"save").unwrap();
        let link = dir.path().join("link");
        symlink(&source, &link).unwrap();
        assert!(matches!(
            create_snapshot(&request(&link, &dir.path().join("snapshots"))),
            Err(SaveSnapshotError::InvalidPath { .. })
        ));
        let mut low = request(&source, &dir.path().join("snapshots"));
        low.available_space_bytes = Some(0);
        assert!(matches!(
            create_snapshot(&low),
            Err(SaveSnapshotError::InsufficientSpace { .. })
        ));
    }

    #[test]
    fn restore_preview_reports_change_and_requires_pre_restore_snapshot() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        fs::write(&source, b"old").unwrap();
        let snapshot = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        fs::write(&source, b"new").unwrap();
        let plan = build_restore_plan(
            &snapshot,
            &request(&source, &dir.path().join("snapshots")).location,
            EmulatorUseStatus::NotDetected,
        );
        assert!(plan.automatic_pre_restore_snapshot_required);
        assert!(!plan.apply_supported);
        assert!(!plan.files_to_replace.is_empty());
    }

    #[test]
    fn running_or_unknown_emulator_is_not_safe() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save");
        fs::write(&source, b"save").unwrap();
        let mut request = request(&source, &dir.path().join("snapshots"));
        request.emulator_use = EmulatorUseStatus::Running;
        assert!(matches!(
            create_snapshot(&request),
            Err(SaveSnapshotError::EmulatorRunning)
        ));
        assert_eq!(
            assess_snapshot_readiness(&request.location, Some(10), 1, EmulatorUseStatus::Unknown),
            SaveSnapshotReadiness::EmulatorUseUnknown
        );
    }

    #[test]
    fn profile_mismatch_is_explicit() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save");
        fs::write(&source, b"save").unwrap();
        let snapshot = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        let mut destination = request(&source, &dir.path().join("snapshots")).location;
        destination.profile = Some("other".into());
        let plan = build_restore_plan(&snapshot, &destination, EmulatorUseStatus::NotDetected);
        assert!(
            plan.conflicts
                .contains(&SaveRestoreConflict::ProfileMismatch)
        );
    }

    fn restore_options(root: &Path) -> SaveRestoreApplyOptions {
        SaveRestoreApplyOptions {
            backup_root: root.join("backups"),
            receipt_root: root.join("receipts"),
            now_unix_seconds: 200,
        }
    }

    #[test]
    fn single_file_restore_backs_up_publishes_and_undoes_exact_bytes() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        fs::write(&source, b"before").unwrap();
        let snapshot = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        fs::write(&source, b"changed").unwrap();
        let binding = SaveTargetBinding::from_snapshot(&snapshot);
        let preflight = build_single_file_restore_preflight(
            &snapshot,
            &binding,
            SaveQuiescenceRequirement::ConfirmedClosed,
        );
        assert!(preflight.ready());
        let result =
            apply_single_file_restore(&snapshot, &preflight, &restore_options(dir.path())).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"before");
        assert!(result.receipt.rollback_eligible);
        assert!(result.receipt.backup_snapshot_path.is_some());
        assert!(result.receipt.receipt_path.is_file());
        undo_single_file_restore(&result.receipt, SaveQuiescenceRequirement::ConfirmedClosed)
            .unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"changed");
    }

    /// Review of #780, C2: save tracking trusts identical bytes at a path
    /// only from the newest restore there; while it stands, the bytes it
    /// published; once undone, only the bytes its Undo put back.
    #[test]
    fn save_tracking_trusts_only_the_newest_restore_and_after_undo_only_what_undo_put_back() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        let hash = |bytes: &[u8]| {
            let mut digest = Sha256::new();
            digest.update(bytes);
            hex_digest(digest)
        };
        fs::write(&source, b"first").unwrap();
        let first = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        fs::write(&source, b"second").unwrap();
        // Its own folder: snapshot ids are per folder.
        let second = create_snapshot(&request(&source, &dir.path().join("snapshots-2"))).unwrap();
        fs::write(&source, b"played").unwrap();
        let restore = |snapshot: &SaveSnapshot, now: u64| {
            let binding = SaveTargetBinding::from_snapshot(snapshot);
            let preflight = build_single_file_restore_preflight(
                snapshot,
                &binding,
                SaveQuiescenceRequirement::ConfirmedClosed,
            );
            let mut options = restore_options(dir.path());
            options.now_unix_seconds = now;
            apply_single_file_restore(snapshot, &preflight, &options)
                .unwrap()
                .receipt
        };
        let older = restore(&first, 200);
        let newer = restore(&second, 300);
        let trusts = |receipts: &[SaveRestoreReceipt], bytes: &[u8]| {
            crate::sram_provenance::restore_put_back(receipts, &source, &hash(bytes))
        };
        let both = [older.clone(), newer.clone()];
        assert!(trusts(&both, b"second"), "the newest restore's bytes");
        assert!(!trusts(&both, b"first"), "a superseded restore's bytes");
        assert!(
            !trusts(&both, b"played"),
            "what it replaced, before any Undo"
        );
        undo_single_file_restore(&newer, SaveQuiescenceRequirement::ConfirmedClosed).unwrap();
        assert!(single_file_restore_undone(&newer));
        assert_eq!(fs::read(&source).unwrap(), b"first");
        assert!(trusts(&both, b"first"), "what the Undo put back");
        assert!(!trusts(&both, b"second"), "an undone restore's bytes");
    }

    /// Stale Undo (owner 2026-12-24): the same backup restored twice leaves
    /// the save holding the same bytes, so the checksum alone cannot tell the
    /// first restore's Undo is late. It is refused while the later restore
    /// stands, changes nothing, and works once that one is undone.
    #[test]
    fn a_late_undo_after_another_restore_of_the_same_save_is_refused() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        fs::write(&source, b"before").unwrap();
        let snapshot = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        fs::write(&source, b"changed").unwrap();
        let restore = |now: u64| {
            let binding = SaveTargetBinding::from_snapshot(&snapshot);
            let preflight = build_single_file_restore_preflight(
                &snapshot,
                &binding,
                SaveQuiescenceRequirement::ConfirmedClosed,
            );
            let mut options = restore_options(dir.path());
            options.now_unix_seconds = now;
            apply_single_file_restore(&snapshot, &preflight, &options)
                .unwrap()
                .receipt
        };
        let first = restore(200);
        let second = restore(300);
        assert_eq!(
            first.post_restore_actual_sha256,
            second.post_restore_actual_sha256
        );
        let refused = undo_single_file_restore(&first, SaveQuiescenceRequirement::ConfirmedClosed)
            .unwrap_err();
        assert!(
            matches!(
                refused,
                SaveRestoreError::Refused(SaveRestoreRefusal::LaterRestoreStands)
            ),
            "{refused:?}"
        );
        assert!(refused.to_string().contains("later restore"), "{refused}");
        assert_eq!(fs::read(&source).unwrap(), b"before", "nothing was changed");
        assert!(!single_file_restore_undone(&first), "not even a marker");
        // The later one first, then the earlier one.
        undo_single_file_restore(&second, SaveQuiescenceRequirement::ConfirmedClosed).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"before");
        undo_single_file_restore(&first, SaveQuiescenceRequirement::ConfirmedClosed).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"changed");
    }

    /// ORACLE 2026-12-24: "later" is judged by the bytes a later restore
    /// wrote. (a) Restore X, play, restore X again: the first Undo is refused
    /// (it would undo over the second). (b) Restore X, restore Z, the save
    /// becomes X again by other means: nothing blocks for ever.
    #[test]
    fn a_later_restore_counts_by_the_bytes_it_wrote() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        let closed = SaveQuiescenceRequirement::ConfirmedClosed;
        let snap = |bytes: &[u8], id: &str, store: &str| {
            fs::write(&source, bytes).unwrap();
            let mut req = request(&source, &dir.path().join(store));
            req.snapshot_id = Some(id.into());
            create_snapshot(&req).unwrap()
        };
        let x = snap(b"X", "snapshot-x", "snapshots-x");
        let z = snap(b"Z", "snapshot-z", "snapshots-z");
        let restore = |snapshot: &SaveSnapshot, now: u64| {
            let binding = SaveTargetBinding::from_snapshot(snapshot);
            let preflight = build_single_file_restore_preflight(snapshot, &binding, closed);
            let mut options = restore_options(dir.path());
            options.now_unix_seconds = now;
            apply_single_file_restore(snapshot, &preflight, &options)
                .unwrap()
                .receipt
        };
        // (a)
        fs::write(&source, b"START").unwrap();
        let r1 = restore(&x, 200);
        fs::write(&source, b"PLAYED").unwrap();
        let r2 = restore(&x, 300);
        assert_ne!(
            r2.pre_restore_target_sha256.as_deref(),
            Some(r1.post_restore_actual_sha256.as_str())
        );
        let refused = undo_single_file_restore(&r1, closed).unwrap_err();
        assert!(
            matches!(
                refused,
                SaveRestoreError::Refused(SaveRestoreRefusal::LaterRestoreStands)
            ),
            "{refused:?}"
        );
        assert_eq!(fs::read(&source).unwrap(), b"X", "nothing was changed");
        undo_single_file_restore(&r2, closed).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"PLAYED");
        // R1's bytes are gone now: its Undo refuses on the checksum, never
        // over the played save.
        assert!(undo_single_file_restore(&r1, closed).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"PLAYED");
        // (b)
        let r3 = restore(&x, 400);
        let r4 = restore(&z, 500);
        fs::write(&source, b"X").unwrap();
        assert!(
            undo_single_file_restore(&r4, closed).is_err(),
            "the save is not Z"
        );
        undo_single_file_restore(&r3, closed).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"PLAYED");
    }

    /// Review B1 (2026-12-24): restores of A, B and A again; three Undos,
    /// each taking the newest not-finished record whose bytes are in the
    /// save, end at the player's own save X.
    #[test]
    fn three_undos_after_restoring_a_b_a_reach_the_original_save() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        let closed = SaveQuiescenceRequirement::ConfirmedClosed;
        let snap = |bytes: &[u8], id: &str| {
            fs::write(&source, bytes).unwrap();
            let mut req = request(&source, &dir.path().join(format!("store-{id}")));
            req.snapshot_id = Some(id.into());
            // An emulator whose closure EmuWiz can prove: only such restores
            // are listed for Undo (list_single_file_restore_receipts).
            req.location.emulator = Some("retroarch".into());
            create_snapshot(&req).unwrap()
        };
        let a = snap(b"A", "snapshot-a");
        let b = snap(b"B", "snapshot-b");
        fs::write(&source, b"X").unwrap();
        for (snapshot, now) in [(&a, 200), (&b, 300), (&a, 400)] {
            let binding = SaveTargetBinding::from_snapshot(snapshot);
            let preflight = build_single_file_restore_preflight(snapshot, &binding, closed);
            let mut options = restore_options(dir.path());
            options.now_unix_seconds = now;
            apply_single_file_restore(snapshot, &preflight, &options).unwrap();
        }
        let receipts = dir.path().join("receipts");
        let backups = dir.path().join("backups");
        for expected in [b"B", b"A", b"X"] {
            let current = hex_digest(Sha256::new_with_prefix(fs::read(&source).unwrap()));
            let receipt = newest_not_undone(
                list_single_file_restore_receipts(&receipts, &backups)
                    .into_iter()
                    .filter(|receipt| receipt.post_restore_actual_sha256 == current),
            )
            .expect("an Undo is offered");
            undo_single_file_restore(&receipt, closed).unwrap();
            assert_eq!(fs::read(&source).unwrap(), expected);
        }
    }

    /// Review F1: "Undo and keep my newer progress" of R1 while a later
    /// restore R2 still stands in the save is refused before anything is
    /// written.
    #[test]
    fn keeping_newer_progress_never_undoes_under_a_later_standing_restore() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        let closed = SaveQuiescenceRequirement::ConfirmedClosed;
        let snap = |bytes: &[u8], id: &str| {
            fs::write(&source, bytes).unwrap();
            let mut req = request(&source, &dir.path().join(format!("store-{id}")));
            req.snapshot_id = Some(id.into());
            create_snapshot(&req).unwrap()
        };
        let a = snap(b"A", "snapshot-a");
        let b = snap(b"B", "snapshot-b");
        fs::write(&source, b"X").unwrap();
        let mut receipts = Vec::new();
        for (snapshot, now) in [(&a, 200), (&b, 300)] {
            let binding = SaveTargetBinding::from_snapshot(snapshot);
            let preflight = build_single_file_restore_preflight(snapshot, &binding, closed);
            let mut options = restore_options(dir.path());
            options.now_unix_seconds = now;
            receipts.push(
                apply_single_file_restore(snapshot, &preflight, &options)
                    .unwrap()
                    .receipt,
            );
        }
        let keep = NewerProgressKeep {
            backup_root: dir.path().join("kept"),
            now_unix_seconds: 500,
        };
        let refused = undo_single_file_restore_keeping_newer(&receipts[0], closed, &|| true, &keep)
            .unwrap_err();
        assert!(
            matches!(
                refused,
                SaveRestoreError::Refused(SaveRestoreRefusal::LaterRestoreStands)
            ),
            "{refused:?}"
        );
        assert_eq!(fs::read(&source).unwrap(), b"B");
        assert!(
            !dir.path().join("kept").exists(),
            "nothing kept, nothing written"
        );
    }

    /// Owner 2026-12-24, damaged restore records: one blocks Undo only for
    /// the save it could belong to, is named, is never removed by EmuWiz, and
    /// can be set aside (moved, never over a file) and put back.
    #[test]
    fn a_damaged_restore_record_blocks_only_the_save_it_could_belong_to() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        fs::write(&source, b"before").unwrap();
        let snapshot = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        let restore = |now: u64| {
            fs::write(&source, b"changed").unwrap();
            let binding = SaveTargetBinding::from_snapshot(&snapshot);
            let preflight = build_single_file_restore_preflight(
                &snapshot,
                &binding,
                SaveQuiescenceRequirement::ConfirmedClosed,
            );
            let mut options = restore_options(dir.path());
            options.now_unix_seconds = now;
            apply_single_file_restore(&snapshot, &preflight, &options)
                .unwrap()
                .receipt
        };
        let cut_off = b"{\"transaction_id\":\"save-restore-";
        let receipts = dir.path().join("receipts");
        // A damaged record of ANOTHER save already there does not block
        // this save's restore, nor (by its name) its Undo.
        let token_of = |path: &Path| short_path_token(path);
        fs::create_dir_all(&receipts).unwrap();
        let another = receipts.join(format!(
            "save-restore-900-{}.json",
            token_of(&dir.path().join("other game.srm"))
        ));
        fs::write(&another, cut_off).unwrap();
        let receipt = restore(500);
        let undo = |receipt: &SaveRestoreReceipt| {
            undo_single_file_restore(receipt, SaveQuiescenceRequirement::ConfirmedClosed)
        };
        let refused_for = |result: Result<(), SaveRestoreError>| match result {
            Err(SaveRestoreError::Refused(SaveRestoreRefusal::DamagedRestoreRecord(path))) => path,
            other => panic!("expected a damaged-record refusal, got {other:?}"),
        };
        // This save's own damaged record (its name's time not older): refused,
        // named, nothing changed.
        // (Two restores of one save in the same second would share one name,
        // so a record named for this save is either this one or another time.)
        let own = receipts.join(format!("save-restore-501-{}.json", token_of(&source)));
        fs::write(&own, cut_off).unwrap();
        assert_eq!(refused_for(undo(&receipt)), own);
        assert_eq!(fs::read(&source).unwrap(), b"before", "nothing was changed");
        assert!(!single_file_restore_undone(&receipt));
        assert_eq!(
            fs::read(&own).unwrap(),
            cut_off,
            "never repaired or removed"
        );
        // Its name's time strictly older: it cannot be a later restore.
        let older = receipts.join(format!("save-restore-499-{}.json", token_of(&source)));
        fs::rename(&own, &older).unwrap();
        let unknown = receipts.join("odd record.json");
        // Unknown owner, cut off before it names its save: refused.
        fs::write(&unknown, cut_off).unwrap();
        assert_eq!(refused_for(undo(&receipt)), unknown);
        // Cut off after it names ANOTHER save in full: that is enough.
        fs::write(
            &unknown,
            format!(
                "{{\"transaction_id\":\"x\",\"snapshot_id\":\"y\",\"target_binding\":{{\"target_path\":{},\"artifact_",
                serde_json::to_string(&dir.path().join("other game.srm")).unwrap()
            ),
        )
        .unwrap();
        // Complete JSON of another kind is not a damaged record either.
        fs::write(
            receipts.join("notes.json"),
            b"{\"kind\":\"something else\"}",
        )
        .unwrap();
        // Set aside the unknown one instead: moved, never over a file.
        let blocking = receipts.join("blocking.json");
        fs::write(&blocking, cut_off).unwrap();
        assert_eq!(refused_for(undo(&receipt)), blocking);
        let kept_dir = receipts.join(SET_ASIDE_FOLDER);
        fs::create_dir_all(&kept_dir).unwrap();
        fs::write(kept_dir.join("blocking.json"), b"already here").unwrap();
        let why = set_aside_damaged_restore_record(&blocking).unwrap_err();
        assert!(why.contains("already set aside"), "{why}");
        // A record that has become readable is not moved.
        let readable = receipts.join("readable.json");
        fs::write(&readable, b"{\"repaired\":true}").unwrap();
        let why = set_aside_damaged_restore_record(&readable).unwrap_err();
        assert!(why.contains("readable now"), "{why}");
        assert!(readable.exists());
        assert_eq!(fs::read(&blocking).unwrap(), cut_off);
        assert_eq!(
            fs::read(kept_dir.join("blocking.json")).unwrap(),
            b"already here"
        );
        fs::remove_file(kept_dir.join("blocking.json")).unwrap();
        let kept = set_aside_damaged_restore_record(&blocking).unwrap();
        assert_eq!(fs::read(&kept).unwrap(), cut_off, "moved, bytes kept");
        assert!(!blocking.exists());
        assert_eq!(set_aside_restore_records(&receipts), vec![kept.clone()]);
        // And back: refused again; set aside once more, the Undo goes ahead.
        assert_eq!(put_back_restore_record(&kept).unwrap(), blocking);
        assert_eq!(refused_for(undo(&receipt)), blocking);
        let kept = set_aside_damaged_restore_record(&blocking).unwrap();
        // The other records stay where they are, untouched.
        assert_eq!(fs::read(&another).unwrap(), cut_off);
        assert_eq!(fs::read(&older).unwrap(), cut_off);
        undo(&receipt).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"changed");
        assert_eq!(fs::read(&kept).unwrap(), cut_off);
    }

    /// ORACLE 2026-12-24: a second restore of the same save in the same
    /// second would carry the first one's record name; it is refused before
    /// anything is written, so the first restore's record and Undo stay.
    #[test]
    fn a_second_restore_of_a_save_in_the_same_second_changes_nothing() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        fs::write(&source, b"before").unwrap();
        let snapshot = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        let restore = || {
            let binding = SaveTargetBinding::from_snapshot(&snapshot);
            let preflight = build_single_file_restore_preflight(
                &snapshot,
                &binding,
                SaveQuiescenceRequirement::ConfirmedClosed,
            );
            apply_single_file_restore(&snapshot, &preflight, &restore_options(dir.path()))
        };
        fs::write(&source, b"changed").unwrap();
        let first = restore().unwrap().receipt;
        let record = fs::read(&first.receipt_path).unwrap();
        fs::write(&source, b"played").unwrap();
        let refused = restore().unwrap_err();
        assert!(
            matches!(
                refused,
                SaveRestoreError::Refused(SaveRestoreRefusal::ReceiptNameTaken)
            ),
            "{refused:?}"
        );
        assert_eq!(fs::read(&source).unwrap(), b"played", "nothing was written");
        assert_eq!(
            fs::read(&first.receipt_path).unwrap(),
            record,
            "first record kept"
        );
    }

    /// The records folder itself cannot be listed (here: replaced by a plain
    /// file, which works as root too): refused, nothing changed.
    #[test]
    fn an_undo_whose_restore_records_cannot_be_listed_is_refused() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        fs::write(&source, b"before").unwrap();
        let snapshot = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        fs::write(&source, b"changed").unwrap();
        let binding = SaveTargetBinding::from_snapshot(&snapshot);
        let preflight = build_single_file_restore_preflight(
            &snapshot,
            &binding,
            SaveQuiescenceRequirement::ConfirmedClosed,
        );
        let receipt =
            apply_single_file_restore(&snapshot, &preflight, &restore_options(dir.path()))
                .unwrap()
                .receipt;
        let receipts = dir.path().join("receipts");
        fs::rename(&receipts, dir.path().join("receipts-away")).unwrap();
        fs::write(&receipts, b"not a folder").unwrap();
        let refused =
            undo_single_file_restore(&receipt, SaveQuiescenceRequirement::ConfirmedClosed)
                .unwrap_err();
        assert!(
            matches!(
                refused,
                SaveRestoreError::Refused(SaveRestoreRefusal::RestoreRecordsUnreadable(_))
            ),
            "{refused:?}"
        );
        assert_eq!(fs::read(&source).unwrap(), b"before");
    }

    #[test]
    fn single_file_restore_missing_target_is_removed_by_undo() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        fs::write(&source, b"save").unwrap();
        let snapshot = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        fs::remove_file(&source).unwrap();
        let preflight = build_single_file_restore_preflight(
            &snapshot,
            &SaveTargetBinding::from_snapshot(&snapshot),
            SaveQuiescenceRequirement::ConfirmedClosed,
        );
        let result =
            apply_single_file_restore(&snapshot, &preflight, &restore_options(dir.path())).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"save");
        undo_single_file_restore(&result.receipt, SaveQuiescenceRequirement::ConfirmedClosed)
            .unwrap();
        assert!(!source.exists());
    }

    #[test]
    fn single_file_restore_refuses_stale_destination_and_external_undo() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        fs::write(&source, b"before").unwrap();
        let snapshot = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        fs::write(&source, b"changed-before-preview").unwrap();
        let preflight = build_single_file_restore_preflight(
            &snapshot,
            &SaveTargetBinding::from_snapshot(&snapshot),
            SaveQuiescenceRequirement::ConfirmedClosed,
        );
        fs::write(&source, b"changed-after-preview").unwrap();
        assert!(matches!(
            apply_single_file_restore(&snapshot, &preflight, &restore_options(dir.path())),
            Err(SaveRestoreError::Refused(
                SaveRestoreRefusal::DestinationChanged
            ))
        ));

        let fresh = build_single_file_restore_preflight(
            &snapshot,
            &SaveTargetBinding::from_snapshot(&snapshot),
            SaveQuiescenceRequirement::ConfirmedClosed,
        );
        let result =
            apply_single_file_restore(&snapshot, &fresh, &restore_options(dir.path())).unwrap();
        fs::write(&source, b"external-change").unwrap();
        assert!(matches!(
            undo_single_file_restore(&result.receipt, SaveQuiescenceRequirement::ConfirmedClosed),
            Err(SaveRestoreError::Refused(
                SaveRestoreRefusal::DestinationChanged
            ))
        ));
    }

    #[test]
    fn single_file_restore_refuses_unsafe_families_and_quiescence() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("card.mcr");
        fs::write(&source, b"card").unwrap();
        let mut card_request = request(&source, &dir.path().join("snapshots"));
        card_request.location.artifact_type = SaveArtifactType::MemoryCard;
        let card = create_snapshot(&card_request).unwrap();
        let card_preflight = build_single_file_restore_preflight(
            &card,
            &SaveTargetBinding::from_snapshot(&card),
            SaveQuiescenceRequirement::ConfirmedClosed,
        );
        assert!(
            card_preflight
                .refusals
                .contains(&SaveRestoreRefusal::SharedContainerRestoreNotSupported)
        );

        let mut state_request = request(&source, &dir.path().join("states"));
        state_request.location.artifact_type = SaveArtifactType::SaveState;
        let state = create_snapshot(&state_request).unwrap();
        let state_preflight = build_single_file_restore_preflight(
            &state,
            &SaveTargetBinding::from_snapshot(&state),
            SaveQuiescenceRequirement::Unknown,
        );
        assert!(
            state_preflight
                .refusals
                .contains(&SaveRestoreRefusal::SaveStateRestoreNotSupported)
        );
        assert!(
            state_preflight
                .refusals
                .contains(&SaveRestoreRefusal::EmulatorStateUnknown)
        );
    }

    #[test]
    fn single_file_restore_refuses_changed_snapshot_and_symlink_target() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("save.srm");
        fs::write(&source, b"save").unwrap();
        let snapshot = create_snapshot(&request(&source, &dir.path().join("snapshots"))).unwrap();
        let snapshot_file = snapshot.storage_path.join("files").join("save.srm");
        fs::write(snapshot_file, b"tampered").unwrap();
        let changed = build_single_file_restore_preflight(
            &snapshot,
            &SaveTargetBinding::from_snapshot(&snapshot),
            SaveQuiescenceRequirement::ConfirmedClosed,
        );
        assert!(
            changed
                .refusals
                .contains(&SaveRestoreRefusal::SnapshotUnreadable)
        );

        let replacement = dir.path().join("replacement.srm");
        fs::write(&replacement, b"replacement").unwrap();
        let link = dir.path().join("link.srm");
        symlink(&replacement, &link).unwrap();
        let mut link_binding = SaveTargetBinding::from_snapshot(&snapshot);
        link_binding.target_path = link;
        let link_preflight = build_single_file_restore_preflight(
            &snapshot,
            &link_binding,
            SaveQuiescenceRequirement::ConfirmedClosed,
        );
        assert!(
            link_preflight
                .refusals
                .contains(&SaveRestoreRefusal::SnapshotAssociationMismatch)
        );
        assert!(
            link_preflight
                .refusals
                .contains(&SaveRestoreRefusal::TargetSymlinkOrSpecial)
        );
    }
}
