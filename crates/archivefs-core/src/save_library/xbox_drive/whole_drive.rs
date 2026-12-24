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
    /// EmuWiz-owned folder where a restore keeps its copy of the drive it
    /// replaces (the Undo copy).
    pub restore_backups: &'a Path,
}

/// Why this drive cannot be backed up as a file, in plain words, or `None`.
/// Backups are ordinary save snapshots, which hold files up to 4 GB; a raw
/// (uncompressed) xemu drive is 8 GB.
pub fn drive_backup_limit(drive: &Path) -> Option<String> {
    let size = std::fs::metadata(drive).ok()?.len();
    (size > crate::save_snapshots::MAX_SNAPSHOT_BYTES).then(|| {
        format!(
            "This drive file is {:.1} GB. EmuWiz can back up and restore drive files up to 4 GB, so it offers no backup for it. xemu's usual drive format (qcow2) stays small.",
            size as f64 / 1e9
        )
    })
}

/// Why EmuWiz offers no backup, restore or Undo for this drive, in plain
/// words: a link or a second name, a filesystem where no lease can be
/// trusted, or a file over 4 GB. `None` when all three are offered.
pub fn drive_change_limit(drive: &Path) -> Option<String> {
    unchangeable(drive).or_else(|| drive_backup_limit(drive))
}

/// Why EmuWiz will not change this drive file at all, in plain words.
fn unchangeable(drive: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(drive).ok()?;
    if metadata.file_type().is_symlink() {
        return Some("xemu's settings point to a link to the drive, not the drive itself. EmuWiz does not replace a drive through a link; point xemu at the drive file to restore it.".into());
    }
    if metadata.nlink() > 1 {
        return Some("This drive file also has another name (a hard link). Replacing it would leave the other name on the old drive, so EmuWiz does not replace it.".into());
    }
    if crate::memory_card_inventory::restore_guard::card_storage_unprotectable(drive) {
        return Some("This drive is on a kind of filesystem where EmuWiz cannot prove that no program writes to it while it is replaced (EmuWiz replaces drives only on ext4, XFS, btrfs, F2FS or tmpfs, not on network, FUSE, overlay, ZFS or bcachefs storage).".into());
    }
    None
}

/// Replacing a drive needs the kernel's lease on it: only that shows a
/// program opening the drive during the exchange. The real reason, if not.
fn needs_kernel_lease(held: &DriveClosed<'_>, drive: &Path) -> Result<(), String> {
    if held.kernel_backed() {
        return Ok(());
    }
    Err(match unchangeable(drive) {
        Some(why) => why,
        None => format!(
            "The system did not grant EmuWiz a lease on {} (the file belongs to another user account, or file leases are switched off), so EmuWiz cannot prove that xemu will not open the drive while it is being replaced. Nothing was changed.",
            drive.display()
        ),
    })
}

/// The number of snapshots xemu saved inside a qcow2 drive (its own "save
/// states"); `None` for a raw drive or an unreadable header.
pub fn emulator_snapshot_count(drive: &Path) -> Option<u32> {
    use std::io::Read;
    let mut header = [0u8; 64];
    std::fs::File::open(drive)
        .ok()?
        .read_exact(&mut header)
        .ok()?;
    (header[..4] == *b"QFI\xfb").then(|| u32::from_be_bytes(header[60..64].try_into().unwrap()))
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
    if let Some(why) = drive_backup_limit(context.drive) {
        return Err(why);
    }
    let held = DriveClosed::prove(observer, context.drive)?;
    held.guard(|| backup_drive_held(context, &held, None))
}

fn backup_drive_held(
    context: &DriveContext<'_>,
    held: &DriveClosed<'_>,
    snapshot_id: Option<String>,
) -> Result<SaveSnapshot, String> {
    let (drive, profile, snapshot_root) = (context.drive, context.profile, context.snapshot_root);
    // Only that it is an Xbox drive: a save EmuWiz cannot read never stops
    // the drive itself from being kept.
    super::recognise_drive(drive).map_err(|e| e.to_string())?;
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
    /// Free space the restore needs, per disk.
    pub space: RestoreSpace,
    /// Snapshots xemu itself keeps inside the current drive; they go back
    /// with the drive too (`None`: not a qcow2 drive).
    pub emulator_snapshots: Option<u32>,
}

/// Free space a restore needs, one entry per disk (filesystem): the new
/// drive beside the old one, the kept copy of the drive as it is now, and
/// the restore's own Undo copy. Places on the same disk are added up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreSpace {
    pub disks: Vec<DiskNeed>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskNeed {
    /// A folder on that disk, for the message.
    pub folder: PathBuf,
    pub needed: u64,
    pub free: Option<u64>,
}

impl RestoreSpace {
    pub fn enough(&self) -> bool {
        self.disks
            .iter()
            .all(|disk| disk.free.is_some_and(|free| free >= disk.needed))
    }
}

#[cfg(test)]
thread_local! {
    /// Test only: the free space every disk reports.
    pub(super) static FREE_BYTES: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

pub(super) fn free_bytes(dir: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(free) = FREE_BYTES.with(std::cell::Cell::get) {
        return Some(free);
    }
    FilesystemSpace.available_bytes(dir).ok()
}

fn restore_space(
    drive: &Path,
    image: &Path,
    snapshot_root: &Path,
    restore_backups: &Path,
) -> Result<RestoreSpace, String> {
    use std::os::unix::fs::MetadataExt;
    let size = |path: &Path| {
        std::fs::metadata(path)
            .map(|m| m.len())
            .map_err(|e| e.to_string())
    };
    let (current, backup) = (size(drive)?, size(image)?);
    let parent = drive.parent().ok_or("The drive has no folder.")?;
    let mut disks: Vec<(Option<u64>, DiskNeed)> = Vec::new();
    for (folder, needed) in [
        (parent, backup),
        (snapshot_root, current),
        (restore_backups, current),
    ] {
        let existing = crate::save_snapshots::history::nearest_existing_directory(folder);
        let device = existing
            .as_deref()
            .and_then(|dir| std::fs::metadata(dir).ok())
            .map(|m| m.dev());
        // Unknown disks are never added together with another.
        match disks.iter_mut().find(|(d, _)| d.is_some() && *d == device) {
            Some((_, need)) => need.needed = need.needed.saturating_add(needed),
            None => disks.push((
                device,
                DiskNeed {
                    folder: folder.to_path_buf(),
                    needed,
                    free: existing.and_then(|dir| free_bytes(&dir)),
                },
            )),
        }
    }
    Ok(RestoreSpace {
        disks: disks.into_iter().map(|(_, need)| need).collect(),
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
    if let Some(why) = unchangeable(drive).or_else(|| drive_backup_limit(drive)) {
        return Err(why);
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
    // A drive that cannot be read cannot be compared; EmuWiz says so rather
    // than restore over something it cannot describe.
    if let Err(error) = super::list_saves(drive) {
        return Err(format!(
            "The drive as it is now cannot be read ({error}), so EmuWiz cannot show what a restore would change and does not restore over it. Your backups are unchanged."
        ));
    }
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
        space: restore_space(
            drive,
            &image,
            context.snapshot_root,
            context.restore_backups,
        )?,
        emulator_snapshots: emulator_snapshot_count(drive),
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
    /// A program (xemu or another) opened the new drive, or the old one,
    /// while it was being exchanged. Nothing is reversed automatically.
    pub opened_during: bool,
    /// Leftover files of an earlier interrupted restore that were removed.
    pub leftovers_removed: usize,
}

#[cfg(test)]
thread_local! {
    /// Test only: the next copy of a backup onto the drive's folder fails
    /// part way, as a disk filling up does.
    pub(crate) static DRIVE_COPY_FAILS_MIDWAY: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// What is on the drive after a failed Undo, by its SHA-256: never assumed.
fn what_is_there_after_undo(drive: &Path, restored: &str, earlier: &str, why: &str) -> String {
    match hash_large_file(drive) {
        Ok(now) if now.sha256 == restored => {
            format!(
                "Nothing was changed: {why}. The restore is still in place and Undo is still offered."
            )
        }
        Ok(now) if now.sha256 == earlier => format!(
            "The Undo WAS done: the drive is the one from before the restore and is complete, but EmuWiz could not finish checking it ({why}). Nothing more needs doing; start xemu as usual."
        ),
        _ => format!(
            "EmuWiz cannot tell what is on the drive now ({why}). Do not start xemu; both the drive from before the restore and the restored one are kept in your drive backups."
        ),
    }
}

/// What is on the drive after a failed step, by its SHA-256: never assumed.
fn what_is_there(drive: &Path, before: &str, after: &str, why: &str) -> String {
    match hash_large_file(drive) {
        Ok(now) if now.sha256 == before => format!("Nothing was changed: {why}."),
        Ok(now) if now.sha256 == after => format!(
            "The drive WAS changed and is complete, but EmuWiz could not finish recording it ({why}), so Undo may not be offered. The drive as it was before is kept under Whole drive backups (\"Kept before the restore\"); putting that backup back returns the drive to it."
        ),
        _ => format!(
            "EmuWiz cannot tell what is on the drive now ({why}). Do not start xemu; the drive as it was is kept in your drive backups."
        ),
    }
}

/// Removes files an interrupted restore of this drive left beside it
/// (`.<drive name>.emuwiz-restore-<time>`): only plain files of that exact
/// form that are not the drive itself.
fn remove_leftover_stages(drive: &Path) -> usize {
    use std::os::unix::fs::MetadataExt;
    let (Some(parent), Some(name)) = (drive.parent(), drive.file_name()) else {
        return 0;
    };
    let prefix = format!(".{}.emuwiz-restore-", name.to_string_lossy());
    let live = std::fs::metadata(drive).ok().map(|m| (m.dev(), m.ino()));
    let Ok(entries) = std::fs::read_dir(parent) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let Some(rest) = file_name.strip_prefix(&prefix) else {
            continue;
        };
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let path = entry.path();
        let plain = std::fs::symlink_metadata(&path).is_ok_and(|m| {
            m.is_file() && !m.file_type().is_symlink() && Some((m.dev(), m.ino())) != live
        });
        if plain && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Puts `snapshot` back onto the drive, exactly as `preview` showed and the
/// person confirmed. First a full backup of the drive as it is now is kept
/// and read back; then the image swap copies it again (its receipt is the
/// Undo) and moves a staged copy of the backup into place, so the stored
/// backup itself is never moved or changed.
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
    if context.restore_backups != backup_root {
        return Err("The restore's backup folder is not the one its space was checked for.".into());
    }
    if let Some(why) = unchangeable(drive) {
        return Err(why);
    }
    let held = DriveClosed::prove(observer, drive)?;
    needs_kernel_lease(&held, drive)?;
    let result = held.guard(|| {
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
    });
    result.map_err(|(why, may_have_replaced)| {
        if may_have_replaced {
            what_is_there(
                drive,
                &preview.decision.replace_sha256,
                &preview.decision.with_sha256,
                &why,
            )
        } else {
            why
        }
    })
}

/// The error and whether the drive may have been replaced.
type Failed = (String, bool);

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
) -> Result<DriveRestoreDone, Failed> {
    let not = |why: String| (why, false);
    let drive = preview.drive.as_path();
    let (image, recorded) = backup_image(snapshot, drive).map_err(not)?;
    if recorded != preview.decision.with_sha256 {
        return Err(not("The backup is not the one that was confirmed.".into()));
    }
    let parent = drive
        .parent()
        .ok_or_else(|| not("The drive has no folder.".into()))?;
    let leftovers_removed = remove_leftover_stages(drive);
    let space = restore_space(drive, &image, context.snapshot_root, backup_root).map_err(not)?;
    if !space.enough() {
        let lines: Vec<String> = space
            .disks
            .iter()
            .map(|d| {
                format!(
                    "{} MB on the disk of {}",
                    d.needed / (1024 * 1024),
                    d.folder.display()
                )
            })
            .collect();
        return Err(not(format!(
            "Not enough free space: {} are needed. Nothing was changed.",
            lines.join(" and ")
        )));
    }
    if hash_large_file(drive)
        .map_err(|e| not(e.to_string()))?
        .sha256
        != preview.decision.replace_sha256
    {
        return Err(not(
            "The drive has changed since you confirmed. Nothing was changed; check again.".into(),
        ));
    }
    // The untouched copy of the drive as it is now, kept before anything
    // changes (its own free-space check is in the snapshot), then read back.
    let before = backup_drive_held(
        context,
        held,
        Some(format!("{now_unix_seconds}{BEFORE_RESTORE_SUFFIX}")),
    )
    .map_err(|why| {
        not(format!(
            "The drive could not be backed up first, so nothing was changed. {why}"
        ))
    })?;
    let (kept, _) = backup_image(&before, drive).map_err(not)?;
    if hash_large_file(&kept).map(|h| h.sha256).ok().as_deref()
        != Some(preview.decision.replace_sha256.as_str())
    {
        return Err(not(
            "The copy of the drive kept before restoring did not read back correctly, so nothing was changed.".into(),
        ));
    }
    let name = drive
        .file_name()
        .ok_or_else(|| not("The drive path has no file name.".into()))?;
    let staged = parent.join(format!(
        ".{}.emuwiz-restore-{now_unix_seconds}",
        name.to_string_lossy()
    ));
    let remove_staged = || {
        let _ = std::fs::remove_file(&staged);
    };
    // `create_new` semantics: never write over an existing file.
    {
        let mut from = std::fs::File::open(&image).map_err(|e| not(e.to_string()))?;
        let mut to = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
            .map_err(|e| not(e.to_string()))?;
        // The new drive keeps the permissions of the one it replaces.
        #[cfg(test)]
        let from_copy = if DRIVE_COPY_FAILS_MIDWAY.with(|fail| fail.replace(false)) {
            use std::io::Write;
            let _ = to.write_all(b"partial");
            Err(std::io::Error::from_raw_os_error(28))
        } else {
            std::io::copy(&mut from, &mut to)
        };
        #[cfg(not(test))]
        let from_copy = std::io::copy(&mut from, &mut to);
        let copied = from_copy
            .and_then(|_| {
                let permissions = std::fs::metadata(drive)?.permissions();
                to.set_permissions(permissions)
            })
            .and_then(|()| to.sync_all());
        if let Err(error) = copied {
            remove_staged();
            let full = error.raw_os_error() == Some(28);
            return Err(not(format!(
                "EmuWiz could not copy the backup next to the drive ({error}){}. The partial copy was removed. Nothing was changed.",
                if full {
                    ": the disk is full. Free some space and try again"
                } else {
                    ""
                }
            )));
        }
    }
    // The new drive must end up with the same owner as the old one; EmuWiz
    // cannot change an owner, so a drive owned by someone else is refused.
    {
        use std::os::unix::fs::MetadataExt;
        let owner = |path: &Path| std::fs::metadata(path).map(|m| (m.uid(), m.gid()));
        if owner(drive).ok() != owner(&staged).ok() {
            remove_staged();
            return Err(not("The drive belongs to another user account, so EmuWiz cannot replace it with the same owner. Nothing was changed.".into()));
        }
    }
    // Leased before the exchange: the lease follows the file through the
    // rename, so xemu opening the new drive at once is seen and never has
    // the old drive put back under it.
    if let Err(why) = held.lease_incoming(&staged) {
        remove_staged();
        return Err(not(why));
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
    let after_place_safe = || held.still_closed_after_exchange();
    let options = ImageSwapOptions {
        backup_root: backup_root.to_path_buf(),
        receipt_root: receipt_root.to_path_buf(),
        now_unix_seconds,
        quiescence: SaveQuiescenceRequirement::ConfirmedClosed,
        space: &FilesystemSpace,
        still_safe: &still_safe,
        after_place_safe: &after_place_safe,
        // A link would give the live drive a second name, and no lease can
        // be taken on a file with two names.
        link_backup: false,
    };
    let result = swap_in(&request, &preview.decision, &options);
    // On success the staged copy was moved onto the drive's name; on a
    // refusal it is still ours to remove.
    if result.is_err() && staged.exists() {
        remove_staged();
    }
    let swap = result.map_err(|e| (e.to_string(), e.may_have_replaced()))?;
    // Neither the old drive nor the new one was opened for writing, and the
    // new drive is provably closed under a fresh lease of its own.
    let incoming_intact = held.release_incoming();
    let opened_during =
        !held.lease_intact() || !incoming_intact || DriveClosed::prove(observer, drive).is_err();
    Ok(DriveRestoreDone {
        swap,
        before,
        opened_during,
        leftovers_removed,
    })
}

/// Puts back the drive a [`restore_drive`] replaced. Refused, with the
/// reason in plain words, when xemu has been used since (the drive changed):
/// Undo would lose that newer progress in every game on the drive.
pub fn undo_drive_restore(
    receipt: &SaveRestoreReceipt,
    observer: &dyn QuiescenceProvider,
) -> Result<DriveUndoDone, DriveUndoError> {
    use DriveUndoError::{Failed, Refused};
    let drive = receipt.target_binding.target_path.clone();
    if let Some(why) = unchangeable(&drive) {
        return Err(Refused(why));
    }
    let held = DriveClosed::prove(observer, &drive).map_err(Refused)?;
    needs_kernel_lease(&held, &drive).map_err(Refused)?;
    let restored = receipt.post_restore_actual_sha256.clone();
    let earlier = receipt
        .pre_restore_target_sha256
        .clone()
        .unwrap_or_default();
    let now = held
        .guard(|| hash_large_file(&drive))
        .map_err(|e| Refused(e.to_string()))?;
    if now.sha256 == earlier {
        return Err(Refused(
            "This restore has already been undone: the drive is the one it replaced.".into(),
        ));
    }
    if now.sha256 != restored {
        return Err(Refused("The drive has changed since this restore: xemu has been used, or a later restore was made. Undo would put back the drive from before this restore and lose everything since, in every game on the drive, so EmuWiz does not do it. Undo the later restore first, or, to go back anyway, restore the backup \"kept before restoring\" (your current drive is backed up first).".into()));
    }
    let still_safe = || held.still_closed();
    held.guard(|| {
        undo_swap(
            receipt,
            SaveQuiescenceRequirement::ConfirmedClosed,
            &FilesystemSpace,
            &still_safe,
        )
    })
    .map_err(|e| {
        Failed(what_is_there_after_undo(
            &drive,
            &restored,
            &earlier,
            &e.to_string(),
        ))
    })?;
    // Neither drive was opened for writing during the Undo (the lease on the
    // drive it replaced), and the drive put back is provably closed now.
    let opened_during = !held.lease_intact() || DriveClosed::prove(observer, &drive).is_err();
    Ok(DriveUndoDone { opened_during })
}

/// Why an Undo of a drive restore did not happen as asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DriveUndoError {
    /// Refused before anything was touched (the drive is open, changed since
    /// the restore, already undone, ...): the drive was not changed.
    Refused(String),
    /// The Undo started and did not finish as asked; the text says what is
    /// on the drive now and what to do.
    Failed(String),
}

impl std::ops::Deref for DriveUndoError {
    type Target = str;
    fn deref(&self) -> &str {
        match self {
            Self::Refused(why) | Self::Failed(why) => why,
        }
    }
}

impl std::fmt::Display for DriveUndoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self)
    }
}

/// What an Undo of a drive restore did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriveUndoDone {
    /// A program (probably xemu) opened the drive while it was put back or
    /// right after. Nothing was reversed: the drive is the earlier one.
    pub opened_during: bool,
}

/// The drive restores recorded for `drive`, newest first.
pub fn drive_restores(
    drive: &Path,
    backup_root: &Path,
    receipt_root: &Path,
) -> Vec<SaveRestoreReceipt> {
    // The Undo marker is written before an Undo starts, and a repeated
    // restore of the same backup reuses the same record, so the marker alone
    // never hides a restore: while the drive still holds exactly what the
    // restore put there, its Undo is offered (decided by the drive's bytes,
    // as for every other save's Undo). Hashed once, only when needed.
    let current = std::cell::OnceCell::new();
    let drive_holds = |sha256: &str| {
        current
            .get_or_init(|| hash_large_file(drive).ok().map(|hash| hash.sha256))
            .as_deref()
            == Some(sha256)
    };
    let undone = crate::save_snapshots::single_file_restore_undone;
    let mut restores: Vec<SaveRestoreReceipt> = list_swaps(receipt_root, backup_root)
        .into_iter()
        .filter(|receipt| receipt.target_binding.target_path == drive)
        .filter(|receipt| !undone(receipt) || drive_holds(&receipt.post_restore_actual_sha256))
        .collect();
    // Review B1 (2026-12-24): a finished restore listed first (kept because
    // the drive holds its bytes again) must not hide the newest unfinished
    // one that wrote the bytes on the drive now, or restores of A, B, A
    // undone in turn swap A and B for ever. Only such a one goes in front
    // (the drive is already hashed); the finished one stays as fallback.
    // The order asks whether an Undo really FINISHED: a restore made again
    // after its Undo keeps `.undone` beside `.undo-not-finished` and stands.
    let finished = crate::save_snapshots::single_file_restore_undo_finished;
    if restores.first().is_some_and(finished)
        && let Some(index) = restores.iter().position(|receipt| {
            !finished(receipt) && drive_holds(&receipt.post_restore_actual_sha256)
        })
    {
        let newest = restores.remove(index);
        restores.insert(0, newest);
    }
    restores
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
