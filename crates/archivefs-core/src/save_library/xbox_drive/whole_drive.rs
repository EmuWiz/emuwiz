//! Backing up and putting back a whole xemu drive.
//!
//! A drive holds every Original Xbox game's saves, so putting one back
//! changes all of them. [`preview_drive_restore`] lists, save by save, what
//! would be lost, go back in time or come back; the person confirms exactly
//! that drive and that backup (by SHA-256), and [`restore_drive`] hands the
//! exchange to the reviewed image swap (`save_snapshots::large_file_swap`):
//! verified backup of the current drive, durable receipt, atomic move, Undo.
//!
//! Every step checks first that no xemu is running and nothing holds the
//! drive open, and asks again immediately before the drive changes.

use super::{DriveRestoreLine, XboxDriveError, compare_drives, drive_binding};
use crate::save_snapshots::large_file_swap::{
    ImageSwap, ImageSwapOptions, ImageSwapRequest, ReplaceDecision, hash_large_file, list_swaps,
    swap_in, undo_swap,
};
use crate::save_snapshots::tree_restore::safety::{
    EmulatorQuiescence, FilesystemSpace, QuiescenceProvider, RestoreSpaceProvider,
};
use crate::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveQuiescenceRequirement,
    SaveRestoreReceipt, SaveSnapshot, SaveSnapshotRequest, create_snapshot_checked,
};
use std::path::{Path, PathBuf};

/// The identity every whole-drive backup is filed under: a drive belongs to
/// no single game.
pub const DRIVE_BACKUP_IDENTITY: &str = "xbox-hard-drive";

fn use_status(observer: &dyn QuiescenceProvider, drive: &Path) -> EmulatorUseStatus {
    match observer.observe(&drive_binding(drive)) {
        EmulatorQuiescence::Closed => EmulatorUseStatus::NotDetected,
        EmulatorQuiescence::Running => EmulatorUseStatus::Running,
        EmulatorQuiescence::CardInUse => EmulatorUseStatus::CardInUse,
        EmulatorQuiescence::Unknown => EmulatorUseStatus::Unknown,
    }
}

fn closed(observer: &dyn QuiescenceProvider, drive: &Path) -> Result<(), String> {
    match use_status(observer, drive) {
        EmulatorUseStatus::NotDetected => Ok(()),
        EmulatorUseStatus::Running => Err("xemu is running. Close it first.".into()),
        EmulatorUseStatus::CardInUse => {
            Err("Another program has this drive open. Close it first.".into())
        }
        EmulatorUseStatus::Unknown => {
            Err("EmuWiz could not confirm xemu is closed, so nothing was changed.".into())
        }
    }
}

/// A full copy of `drive` as an ordinary save backup under `snapshot_root`,
/// taken only while xemu is closed. `profile` is the xemu installation that
/// uses it. The drive is only read.
pub fn backup_drive(
    drive: &Path,
    profile: &str,
    snapshot_root: &Path,
    observer: &dyn QuiescenceProvider,
) -> Result<SaveSnapshot, String> {
    super::list_saves(drive).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(snapshot_root).map_err(|e| e.to_string())?;
    let request = SaveSnapshotRequest {
        location: SaveLocation {
            path: drive.to_path_buf(),
            emulator: Some("xemu".into()),
            profile: Some(profile.into()),
            artifact_type: SaveArtifactType::Other,
            provenance: SaveProvenance::EmulatorProfile,
        },
        game_identity: Some(DRIVE_BACKUP_IDENTITY.into()),
        platform: Some("Xbox".into()),
        storage_root: snapshot_root.to_path_buf(),
        available_space_bytes: FilesystemSpace.available_bytes(snapshot_root).ok(),
        snapshot_id: None,
        now_unix_seconds: None,
        emulator_use: use_status(observer, drive),
    };
    create_snapshot_checked(&request, &|| closed(observer, drive).is_ok())
        .map_err(|e| e.to_string())
}

/// The drive file inside a whole-drive backup, after checking the backup is
/// one of ours and is for exactly this drive.
fn backup_image(snapshot: &SaveSnapshot, drive: &Path) -> Result<(PathBuf, String), String> {
    let manifest = &snapshot.manifest;
    let name = drive
        .file_name()
        .ok_or("The drive path has no file name.")?;
    let artifact = manifest
        .artifacts
        .iter()
        .find(|a| a.relative_path.as_os_str() == name)
        .filter(|_| {
            manifest.artifacts.len() == 1
                && manifest.emulator.as_deref() == Some("xemu")
                && manifest.game_identity.as_deref() == Some(DRIVE_BACKUP_IDENTITY)
                && manifest.original_save_path == drive
        })
        .ok_or("This backup is not a backup of this xemu drive.")?;
    Ok((
        snapshot.storage_path.join("files").join(name),
        artifact.sha256.clone(),
    ))
}

/// What putting `snapshot` back onto `drive` would do, for the confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveRestorePreview {
    pub drive: PathBuf,
    /// Every save on either drive and what happens to it.
    pub lines: Vec<DriveRestoreLine>,
    /// The two exact images the person is asked to exchange.
    pub decision: ReplaceDecision,
}

/// Reads both images (only while xemu is closed) and lists, save by save,
/// what a restore would change. The backup's file is checked against its
/// recorded SHA-256.
pub fn preview_drive_restore(
    snapshot: &SaveSnapshot,
    drive: &Path,
    observer: &dyn QuiescenceProvider,
) -> Result<DriveRestorePreview, String> {
    closed(observer, drive)?;
    let (image, recorded) = backup_image(snapshot, drive)?;
    let backup = hash_large_file(&image).map_err(|e| e.to_string())?;
    if backup.sha256 != recorded {
        return Err(
            "This backup's drive file has changed since it was made, so it is not used.".into(),
        );
    }
    let current = hash_large_file(drive).map_err(|e| e.to_string())?;
    let lines = compare_drives(drive, &image).map_err(|e: XboxDriveError| e.to_string())?;
    closed(observer, drive)?;
    Ok(DriveRestorePreview {
        drive: drive.to_path_buf(),
        lines,
        decision: ReplaceDecision {
            replace_sha256: current.sha256,
            with_sha256: backup.sha256,
        },
    })
}

/// Puts `snapshot` back onto the drive, exactly as `preview` showed and the
/// person confirmed. The current drive is backed up first by the image swap
/// (its receipt is the Undo). A copy of the backup is staged beside the
/// drive, so the stored backup itself is never moved or changed.
pub fn restore_drive(
    snapshot: &SaveSnapshot,
    preview: &DriveRestorePreview,
    backup_root: &Path,
    receipt_root: &Path,
    observer: &dyn QuiescenceProvider,
    now_unix_seconds: u64,
) -> Result<ImageSwap, String> {
    let drive = preview.drive.as_path();
    closed(observer, drive)?;
    let (image, recorded) = backup_image(snapshot, drive)?;
    if recorded != preview.decision.with_sha256 {
        return Err("The backup is not the one that was confirmed.".into());
    }
    let parent = drive.parent().ok_or("The drive has no folder.")?;
    let size = std::fs::metadata(&image).map_err(|e| e.to_string())?.len();
    let free = FilesystemSpace
        .available_bytes(parent)
        .map_err(|e| e.to_string())?;
    // A staged copy beside the drive, then (worst case) a copied backup of
    // the current drive.
    let needed = size.saturating_add(std::fs::metadata(drive).map_err(|e| e.to_string())?.len());
    if free < needed {
        return Err(format!(
            "Not enough free space beside the drive: {} MB needed, {} MB free. Nothing was changed.",
            needed / (1024 * 1024),
            free / (1024 * 1024)
        ));
    }
    let name = drive
        .file_name()
        .ok_or("The drive path has no file name.")?;
    let staged = parent.join(format!(
        ".{}.emuwiz-restore-{now_unix_seconds}",
        name.to_string_lossy()
    ));
    // `create_new` semantics: never write over an existing file.
    {
        let mut from = std::fs::File::open(&image).map_err(|e| e.to_string())?;
        let mut to = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
            .map_err(|e| e.to_string())?;
        let copied = std::io::copy(&mut from, &mut to).and_then(|n| to.sync_all().map(|_| n));
        if let Err(error) = copied {
            let _ = std::fs::remove_file(&staged);
            return Err(error.to_string());
        }
    }
    let request = ImageSwapRequest {
        staged_image: staged.clone(),
        staged_sha256: preview.decision.with_sha256.clone(),
        player_image: drive.to_path_buf(),
        player_sha256: preview.decision.replace_sha256.clone(),
        emulator: "xemu".into(),
        profile: snapshot.manifest.emulator_profile.clone(),
        game_identity: Some(DRIVE_BACKUP_IDENTITY.into()),
    };
    let still_safe = || closed(observer, drive).is_ok();
    let options = ImageSwapOptions {
        backup_root: backup_root.to_path_buf(),
        receipt_root: receipt_root.to_path_buf(),
        now_unix_seconds,
        quiescence: SaveQuiescenceRequirement::ConfirmedClosed,
        space: &FilesystemSpace,
        still_safe: &still_safe,
    };
    let result = swap_in(&request, &preview.decision, &options);
    // On success the staged copy was moved onto the drive's name; on a
    // refusal it is still ours to remove.
    if result.is_err() && staged.exists() {
        let _ = std::fs::remove_file(&staged);
    }
    result.map_err(|e| e.to_string())
}

/// Puts back the drive a [`restore_drive`] replaced.
pub fn undo_drive_restore(
    receipt: &SaveRestoreReceipt,
    observer: &dyn QuiescenceProvider,
) -> Result<(), String> {
    let drive = receipt.target_binding.target_path.clone();
    closed(observer, &drive)?;
    let still_safe = || closed(observer, &drive).is_ok();
    undo_swap(
        receipt,
        SaveQuiescenceRequirement::ConfirmedClosed,
        &FilesystemSpace,
        &still_safe,
    )
    .map_err(|e| e.to_string())
}

/// The drive restores recorded for `drive`, newest first.
pub fn drive_restores(
    drive: &Path,
    backup_root: &Path,
    receipt_root: &Path,
) -> Vec<SaveRestoreReceipt> {
    list_swaps(receipt_root, backup_root)
        .into_iter()
        .filter(|receipt| receipt.target_binding.target_path == drive)
        .collect()
}

/// The whole-drive backups of `drive` under `snapshot_root`, newest first.
pub fn drive_backups(drive: &Path, snapshot_root: &Path) -> Vec<SaveSnapshot> {
    let mut found: Vec<SaveSnapshot> =
        crate::save_snapshots::history::list_snapshots(snapshot_root)
            .snapshots
            .into_iter()
            .filter(|snapshot| backup_image(snapshot, drive).is_ok())
            .collect();
    found.sort_by(|a, b| {
        b.manifest
            .snapshot_unix_seconds
            .cmp(&a.manifest.snapshot_unix_seconds)
    });
    found
}
