//! Backing up and putting back a whole xemu drive.
//!
//! A drive holds every Original Xbox game's saves, so putting one back
//! changes all of them. [`preview_drive_restore`] lists, save by save, what
//! would be lost, go back in time or come back; the person confirms exactly
//! that drive and that backup (by SHA-256), and [`restore_drive`] hands the
//! exchange to the reviewed image swap (`save_snapshots::large_file_swap`):
//! verified backup of the current drive, durable receipt, atomic move, Undo.
//!
//! Every step first proves that no xemu is running and nothing holds the
//! drive open ([`DriveClosed`], backed by a kernel lease), keeps that proof
//! for the whole step, and asks again immediately before the drive changes.
//!
//! Before a restore changes anything, a full backup of the drive as it is
//! is kept (named `…-before-restore`). Undo normally uses the swap's own
//! backup; if that was disturbed (a program opened the old drive during
//! the restore), the kept copy is still there, untouched, to put back.

use super::{DriveClosed, DriveRestoreLine, XboxDriveError, compare_drives};
use crate::save_snapshots::large_file_swap::{
    ImageSwap, ImageSwapOptions, ImageSwapRequest, ReplaceDecision, hash_large_file, list_swaps,
    swap_in, undo_swap,
};
use crate::save_snapshots::tree_restore::safety::{
    FilesystemSpace, QuiescenceProvider, RestoreSpaceProvider,
};
use crate::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveQuiescenceRequirement,
    SaveRestoreReceipt, SaveSnapshot, SaveSnapshotRequest, create_snapshot_checked,
};
use std::path::{Path, PathBuf};

/// The identity every whole-drive backup is filed under: a drive belongs to
/// no single game.
pub const DRIVE_BACKUP_IDENTITY: &str = "xbox-hard-drive";

/// The end of the id of the backup kept automatically before a restore.
pub const BEFORE_RESTORE_SUFFIX: &str = "-before-restore";

/// Where the drive and its console are, and where EmuWiz keeps its records.
pub struct DriveContext<'a> {
    pub drive: &'a Path,
    /// The xemu installation that uses the drive.
    pub profile: &'a str,
    /// That installation's console identity file (EEPROM), when its
    /// settings name one.
    pub eeprom: Option<&'a Path>,
    pub snapshot_root: &'a Path,
    /// EmuWiz-owned folder recording which console each backup came from.
    pub console_root: &'a Path,
}

/// Whether the console identity now is the one the backup was made with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleMatch {
    Same,
    /// The EEPROM differs: saves the console signed may be refused by the
    /// game after a restore.
    Different,
    /// No record for the backup, or the EEPROM could not be read now.
    Unknown,
}

fn eeprom_fingerprint(eeprom: Option<&Path>) -> String {
    eeprom
        .and_then(|path| hash_large_file(path).ok())
        .map_or_else(|| "unknown".into(), |hash| hash.sha256)
}

/// A full copy of the drive as an ordinary save backup, taken only while
/// xemu is closed, with a record of the console identity it belongs to.
/// The drive and the EEPROM are only read.
pub fn backup_drive(
    context: &DriveContext<'_>,
    observer: &dyn QuiescenceProvider,
) -> Result<SaveSnapshot, String> {
    let held = DriveClosed::prove(observer, context.drive)?;
    held.guard(|| backup_drive_held(context, &held, None))
}

fn backup_drive_held(
    context: &DriveContext<'_>,
    held: &DriveClosed<'_>,
    snapshot_id: Option<String>,
) -> Result<SaveSnapshot, String> {
    let (drive, profile, snapshot_root) = (context.drive, context.profile, context.snapshot_root);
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
        snapshot_id,
        now_unix_seconds: None,
        // Proved by `held`, and asked again before the copy is published.
        emulator_use: EmulatorUseStatus::NotDetected,
    };
    let snapshot =
        create_snapshot_checked(&request, &|| held.still_closed()).map_err(|e| e.to_string())?;
    // Best effort: without the record a later restore says it cannot tell.
    let _ = std::fs::create_dir_all(context.console_root).and_then(|()| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(console_record(context.console_root, &snapshot))?;
        std::io::Write::write_all(&mut file, eeprom_fingerprint(context.eeprom).as_bytes())?;
        file.sync_all()
    });
    Ok(snapshot)
}

fn console_record(console_root: &Path, snapshot: &SaveSnapshot) -> PathBuf {
    // The snapshot's own folder name is already a safe single component.
    let name = snapshot
        .storage_path
        .file_name()
        .map_or_else(|| "unnamed".into(), |n| n.to_string_lossy().into_owned());
    console_root.join(format!("{name}.eeprom-sha256"))
}

fn console_match(context: &DriveContext<'_>, snapshot: &SaveSnapshot) -> ConsoleMatch {
    let Ok(then) = std::fs::read_to_string(console_record(context.console_root, snapshot)) else {
        return ConsoleMatch::Unknown;
    };
    let now = eeprom_fingerprint(context.eeprom);
    if then.trim() == "unknown" || now == "unknown" {
        ConsoleMatch::Unknown
    } else if then.trim() == now {
        ConsoleMatch::Same
    } else {
        ConsoleMatch::Different
    }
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
    pub console: ConsoleMatch,
    /// Free space the restore needs: beside the drive (the staged copy and,
    /// at worst, a copied backup of the current drive) and where backups
    /// are kept (the untouched copy of the drive as it is now).
    pub space: RestoreSpace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreSpace {
    pub beside_drive_needed: u64,
    pub beside_drive_free: Option<u64>,
    pub backups_needed: u64,
    pub backups_free: Option<u64>,
}

impl RestoreSpace {
    pub fn enough(&self) -> bool {
        self.beside_drive_free
            .is_some_and(|free| free >= self.beside_drive_needed)
            && self
                .backups_free
                .is_some_and(|free| free >= self.backups_needed)
    }
}

fn restore_space(drive: &Path, image: &Path, snapshot_root: &Path) -> Result<RestoreSpace, String> {
    let size = |path: &Path| {
        std::fs::metadata(path)
            .map(|m| m.len())
            .map_err(|e| e.to_string())
    };
    let (current, backup) = (size(drive)?, size(image)?);
    let free = |dir: Option<&Path>| {
        dir.and_then(crate::save_snapshots::history::nearest_existing_directory)
            .and_then(|dir| FilesystemSpace.available_bytes(&dir).ok())
    };
    Ok(RestoreSpace {
        beside_drive_needed: backup.saturating_add(current),
        beside_drive_free: free(drive.parent()),
        backups_needed: current,
        backups_free: free(Some(snapshot_root)),
    })
}

/// Reads both images (only while xemu is closed) and lists, save by save,
/// what a restore would change. The backup's file is checked against its
/// recorded SHA-256.
pub fn preview_drive_restore(
    snapshot: &SaveSnapshot,
    context: &DriveContext<'_>,
    observer: &dyn QuiescenceProvider,
) -> Result<DriveRestorePreview, String> {
    let drive = context.drive;
    if std::fs::symlink_metadata(drive).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("xemu's settings point to a link to the drive, not the drive itself. EmuWiz does not replace a drive through a link; point xemu at the drive file to restore it.".into());
    }
    let held = DriveClosed::prove(observer, drive)?;
    held.guard(|| preview_held(snapshot, context, &held))
}

fn preview_held(
    snapshot: &SaveSnapshot,
    context: &DriveContext<'_>,
    held: &DriveClosed<'_>,
) -> Result<DriveRestorePreview, String> {
    let drive = context.drive;
    let (image, recorded) = backup_image(snapshot, drive)?;
    let backup = hash_large_file(&image).map_err(|e| e.to_string())?;
    if backup.sha256 != recorded {
        return Err(
            "This backup's drive file has changed since it was made, so it is not used.".into(),
        );
    }
    let current = hash_large_file(drive).map_err(|e| e.to_string())?;
    let lines = compare_drives(drive, &image).map_err(|e: XboxDriveError| e.to_string())?;
    if !held.still_closed() {
        return Err("xemu or another program opened the drive while it was being checked. Close it and try again.".into());
    }
    Ok(DriveRestorePreview {
        drive: drive.to_path_buf(),
        lines,
        decision: ReplaceDecision {
            replace_sha256: current.sha256,
            with_sha256: backup.sha256,
        },
        console: console_match(context, snapshot),
        space: restore_space(drive, &image, context.snapshot_root)?,
    })
}

/// A finished whole-drive restore.
#[derive(Debug)]
pub struct DriveRestoreDone {
    /// The exchange; its receipt is what Undo uses.
    pub swap: ImageSwap,
    /// The full, untouched backup of the drive as it was just before the
    /// restore, kept whatever happens to the swap's own backup.
    pub before: SaveSnapshot,
    /// xemu or another program may have opened a drive while it was being
    /// exchanged. Nothing is reversed automatically; the person is told.
    pub opened_during: bool,
}

/// Puts `snapshot` back onto the drive, exactly as `preview` showed and the
/// person confirmed. First a full backup of the drive as it is now is kept;
/// then the image swap backs it up again (its receipt is the Undo) and
/// moves a staged copy of the backup into place, so the stored backup
/// itself is never moved or changed.
pub fn restore_drive(
    snapshot: &SaveSnapshot,
    preview: &DriveRestorePreview,
    context: &DriveContext<'_>,
    backup_root: &Path,
    receipt_root: &Path,
    observer: &dyn QuiescenceProvider,
    now_unix_seconds: u64,
) -> Result<DriveRestoreDone, String> {
    let drive = preview.drive.as_path();
    if context.drive != drive {
        return Err("The confirmed restore is for another drive.".into());
    }
    let held = DriveClosed::prove(observer, drive)?;
    held.guard(|| {
        restore_held(
            snapshot,
            preview,
            context,
            backup_root,
            receipt_root,
            observer,
            &held,
            now_unix_seconds,
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn restore_held(
    snapshot: &SaveSnapshot,
    preview: &DriveRestorePreview,
    context: &DriveContext<'_>,
    backup_root: &Path,
    receipt_root: &Path,
    observer: &dyn QuiescenceProvider,
    held: &DriveClosed<'_>,
    now_unix_seconds: u64,
) -> Result<DriveRestoreDone, String> {
    let drive = preview.drive.as_path();
    let (image, recorded) = backup_image(snapshot, drive)?;
    if recorded != preview.decision.with_sha256 {
        return Err("The backup is not the one that was confirmed.".into());
    }
    let parent = drive.parent().ok_or("The drive has no folder.")?;
    let space = restore_space(drive, &image, context.snapshot_root)?;
    if !space.enough() {
        return Err(format!(
            "Not enough free space: {} MB needed beside the drive and {} MB where backups are kept. Nothing was changed.",
            space.beside_drive_needed / (1024 * 1024),
            space.backups_needed / (1024 * 1024)
        ));
    }
    if hash_large_file(drive).map_err(|e| e.to_string())?.sha256 != preview.decision.replace_sha256
    {
        return Err(
            "The drive has changed since you confirmed. Nothing was changed; check again.".into(),
        );
    }
    // The untouched copy of the drive as it is now, kept before anything
    // changes (its own free-space check is in the snapshot).
    let before = backup_drive_held(
        context,
        held,
        Some(format!("{now_unix_seconds}{BEFORE_RESTORE_SUFFIX}")),
    )
    .map_err(|why| {
        format!("The drive could not be backed up first, so nothing was changed. {why}")
    })?;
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
        // The new drive keeps the permissions of the one it replaces.
        let copied = std::io::copy(&mut from, &mut to)
            .and_then(|_| {
                let permissions = std::fs::metadata(drive)?.permissions();
                to.set_permissions(permissions)
            })
            .and_then(|()| to.sync_all());
        if let Err(error) = copied {
            let _ = std::fs::remove_file(&staged);
            return Err(error.to_string());
        }
    }
    // The new drive must end up with the same owner as the old one; EmuWiz
    // cannot change an owner, so a drive owned by someone else is refused.
    {
        use std::os::unix::fs::MetadataExt;
        let owner = |path: &Path| std::fs::metadata(path).map(|m| (m.uid(), m.gid()));
        if owner(drive).ok() != owner(&staged).ok() {
            let _ = std::fs::remove_file(&staged);
            return Err("The drive belongs to another user account, so EmuWiz cannot replace it with the same owner. Nothing was changed.".into());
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
    let still_safe = || held.still_closed();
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
    let swap = result.map_err(|e| e.to_string())?;
    // The old drive (now the swap's backup) still unopened for writing, and
    // the new drive provably closed under a fresh lease of its own.
    let opened_during = !held.lease_intact() || DriveClosed::prove(observer, drive).is_err();
    Ok(DriveRestoreDone {
        swap,
        before,
        opened_during,
    })
}

/// Puts back the drive a [`restore_drive`] replaced.
pub fn undo_drive_restore(
    receipt: &SaveRestoreReceipt,
    observer: &dyn QuiescenceProvider,
) -> Result<(), String> {
    let drive = receipt.target_binding.target_path.clone();
    let held = DriveClosed::prove(observer, &drive)?;
    let still_safe = || held.still_closed();
    held.guard(|| {
        undo_swap(
            receipt,
            SaveQuiescenceRequirement::ConfirmedClosed,
            &FilesystemSpace,
            &still_safe,
        )
    })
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

/// Deletes one whole-drive backup of `drive`, only when the person chose
/// it. Only a folder EmuWiz made for exactly this drive, directly under
/// `snapshot_root/xbox-hard-drive`, is ever removed. Never called
/// automatically.
pub fn delete_drive_backup(
    snapshot: &SaveSnapshot,
    drive: &Path,
    snapshot_root: &Path,
    console_root: &Path,
) -> Result<(), String> {
    backup_image(snapshot, drive)?;
    let folder = &snapshot.storage_path;
    let expected_parent = snapshot_root.join(DRIVE_BACKUP_IDENTITY);
    let real = |path: &Path| std::fs::canonicalize(path).map_err(|e| e.to_string());
    let is_plain_folder =
        std::fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
    if !is_plain_folder || folder.parent().map(real).transpose()? != Some(real(&expected_parent)?) {
        return Err("This is not a drive backup EmuWiz made, so it was not deleted.".into());
    }
    let record = console_record(console_root, snapshot);
    std::fs::remove_dir_all(folder).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(record);
    Ok(())
}
