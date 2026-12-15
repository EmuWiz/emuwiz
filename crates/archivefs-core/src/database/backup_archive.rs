//! Keeping the upgrade-backup cap from ever leaving a person stuck.
//!
//! [`super::backup_ownership`] caps how many verified upgrade backups sit
//! beside the library database. Past the cap an upgrade used to be refused
//! with "remove old ones yourself". Here the oldest verified backups are
//! instead moved, never deleted, into an archive folder beside them
//! (`<database>.backup-archive/`) that the cap does not count. Each move is a
//! same-volume rename checked afterwards (same file, same size), is written to
//! a `MANIFEST.txt` with the backup's length and SHA-256 from its receipt, and
//! can be reversed by moving the file back ([`restore_archived`]).
//!
//! Nothing is deleted except by [`delete_backup`], which needs the exact file
//! name typed back, never touches the newest verified backup, and exists for
//! the Backups page.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::backup_ownership::{
    MAX_RETAINED_UPGRADE_BACKUPS, UpgradeBackupState, inspect_upgrade_backup, receipt_path_for,
    recognised_backups,
};
use crate::{ArchiveFsError, Result};

/// Newest backups that stay beside the database when older ones are archived.
pub const KEEP_LATEST_UPGRADE_BACKUPS: usize = 3;
const ARCHIVE_SUFFIX: &str = ".backup-archive";
const MANIFEST: &str = "MANIFEST.txt";

fn err(message: impl Into<String>) -> ArchiveFsError {
    ArchiveFsError::Database(message.into())
}

/// The folder older verified backups are moved to for `database_path`.
pub fn archive_folder_for(database_path: &Path) -> PathBuf {
    let mut name = database_path.as_os_str().to_os_string();
    name.push(ARCHIVE_SUFFIX);
    PathBuf::from(name)
}

/// One upgrade backup as the Backups page lists it. Listing reads only file
/// information; use [`verify_backup`] to check one against its receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupRow {
    pub path: PathBuf,
    pub size: u64,
    pub modified_unix: i64,
    /// Moved to the archive folder (not counted toward the cap).
    pub archived: bool,
}

impl BackupRow {
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

fn row_of(path: PathBuf, archived: bool) -> Option<BackupRow> {
    let meta = fs::symlink_metadata(&path).ok()?;
    meta.file_type().is_file().then(|| BackupRow {
        size: meta.len(),
        modified_unix: meta.mtime(),
        path,
        archived,
    })
}

/// Every upgrade backup beside the database and in its archive folder,
/// newest first. Read only; nothing is opened beyond directory listings.
pub fn list_backups(database_path: &Path) -> Result<Vec<BackupRow>> {
    let mut rows: Vec<BackupRow> = recognised_backups(database_path)?
        .into_iter()
        .filter_map(|path| row_of(path, false))
        .collect();
    let archive = archive_folder_for(database_path);
    if let Some(name) = database_path.file_name()
        && let Ok(entries) = fs::read_dir(&archive)
    {
        for entry in entries.flatten() {
            let file = entry.file_name();
            let text = file.to_string_lossy();
            if text.starts_with(&format!("{}.schema-", name.to_string_lossy()))
                && !text.ends_with(super::backup_ownership::BACKUP_RECEIPT_SUFFIX)
                && let Some(row) = row_of(entry.path(), true)
            {
                rows.push(row);
            }
        }
    }
    rows.sort_by(|a, b| {
        b.modified_unix
            .cmp(&a.modified_unix)
            .then_with(|| b.path.cmp(&a.path))
    });
    Ok(rows)
}

/// Re-checks one backup against its receipt (length, SHA-256, schema and
/// SQLite integrity). Reads the whole file; call it off the GUI thread.
pub fn verify_backup(database_path: &Path, backup_path: &Path) -> UpgradeBackupState {
    inspect_upgrade_backup(database_path, backup_path)
}

/// What an archive move did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveReport {
    /// File names moved to the archive folder, oldest first.
    pub moved: Vec<String>,
    /// Backups that stayed beside the database.
    pub kept: usize,
    pub folder: PathBuf,
}

impl ArchiveReport {
    pub fn plain(&self) -> String {
        if self.moved.is_empty() {
            return "No older backups needed moving.".into();
        }
        format!(
            "Moved {} older verified backup{} to {} (nothing was deleted). Move a file back to restore it.",
            self.moved.len(),
            if self.moved.len() == 1 { "" } else { "s" },
            self.folder.display()
        )
    }
}

fn move_one(from: &Path, to_folder: &Path) -> Result<()> {
    let name = from.file_name().ok_or_else(|| err("backup has no name"))?;
    let target = to_folder.join(name);
    let receipt_from = receipt_path_for(from);
    let receipt_to = receipt_path_for(&target);
    if fs::symlink_metadata(&target).is_ok() || fs::symlink_metadata(&receipt_to).is_ok() {
        return Err(err(format!(
            "{} is already in the archive folder. Nothing was moved.",
            target.display()
        )));
    }
    let before = fs::symlink_metadata(from).map_err(|e| err(format!("{}: {e}", from.display())))?;
    // Same volume (a folder beside the backup), so these are renames.
    fs::rename(from, &target)
        .map_err(|e| err(format!("could not move {}: {e}", from.display())))?;
    let after = fs::symlink_metadata(&target)
        .map_err(|e| err(format!("could not confirm {}: {e}", target.display())))?;
    if (before.dev(), before.ino(), before.len()) != (after.dev(), after.ino(), after.len()) {
        return Err(err(format!(
            "{} did not match after the move; check it before using it.",
            target.display()
        )));
    }
    if fs::symlink_metadata(&receipt_from).is_ok()
        && let Err(e) = fs::rename(&receipt_from, &receipt_to)
    {
        // Never leave a backup without its receipt: put it back.
        let _ = fs::rename(&target, from);
        return Err(err(format!(
            "could not move {}: {e}. The backup was left where it was.",
            receipt_from.display()
        )));
    }
    Ok(())
}

/// Puts a backup just moved into `folder` back where it came from.
fn undo_move(folder: &Path, name: &std::ffi::OsStr, parent: &Path) {
    let (moved, home) = (folder.join(name), parent.join(name));
    let _ = fs::rename(&moved, &home);
    let _ = fs::rename(receipt_path_for(&moved), receipt_path_for(&home));
}

fn append_manifest(folder: &Path, line: &str) -> Result<()> {
    let path = folder.join(MANIFEST);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| err(format!("could not write {}: {e}", path.display())))?;
    writeln!(file, "{line}")
        .map_err(|e| err(format!("could not write {}: {e}", path.display())))?;
    file.sync_all()
        .map_err(|e| err(format!("could not save {}: {e}", path.display())))
}

/// Moves every verified upgrade backup except the newest `keep_latest` into
/// the archive folder. Backups that are not verified (unfinished, unknown
/// source, damaged) are never moved. Nothing is deleted.
pub fn archive_older_backups(database_path: &Path, keep_latest: usize) -> Result<ArchiveReport> {
    let folder = archive_folder_for(database_path);
    let mut active: Vec<BackupRow> = list_backups(database_path)?
        .into_iter()
        .filter(|row| !row.archived)
        .collect();
    // Newest first, so the first `keep_latest` stay.
    active.sort_by(|a, b| {
        b.modified_unix
            .cmp(&a.modified_unix)
            .then(b.path.cmp(&a.path))
    });
    let mut report = ArchiveReport {
        folder: folder.clone(),
        kept: active.len().min(keep_latest),
        ..ArchiveReport::default()
    };
    let mut candidates: Vec<(BackupRow, UpgradeBackupState)> = Vec::new();
    for row in active.into_iter().skip(keep_latest) {
        let state = inspect_upgrade_backup(database_path, &row.path);
        if matches!(state, UpgradeBackupState::Verified { .. }) {
            candidates.push((row, state));
        } else {
            report.kept += 1;
        }
    }
    if candidates.is_empty() {
        return Ok(report);
    }
    fs::create_dir_all(&folder)
        .map_err(|e| err(format!("could not create {}: {e}", folder.display())))?;
    let _ = fs::set_permissions(&folder, fs::Permissions::from_mode(0o700));
    candidates.reverse(); // oldest first
    for (row, state) in candidates {
        move_one(&row.path, &folder)?;
        let written = if let UpgradeBackupState::Verified {
            from_version,
            to_version,
            len,
            sha256,
        } = state
        {
            append_manifest(
                &folder,
                &format!(
                    "{}\tsha256={sha256}\tbytes={len}\tschema={from_version}->{to_version}\tmoved_unix={}",
                    row.name(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs())
                ),
            )
        } else {
            Ok(())
        };
        if let Err(error) = written {
            // Without its manifest line the move is not trusted: put it back.
            if let (Some(name), Some(parent)) = (row.path.file_name(), row.path.parent()) {
                undo_move(&folder, name, parent);
            }
            return Err(error);
        }
        report.moved.push(row.name());
    }
    Ok(report)
}

/// Before an upgrade takes its backup: when the cap is reached, archive the
/// older verified backups so the upgrade can go on. Does nothing below the
/// cap. When unverified backups alone fill the cap the upgrade still cannot
/// proceed, and the person is told exactly why.
pub fn make_room_for_upgrade_backup(database_path: &Path) -> Result<ArchiveReport> {
    let retained = recognised_backups(database_path)?.len();
    if retained < MAX_RETAINED_UPGRADE_BACKUPS {
        return Ok(ArchiveReport {
            kept: retained,
            folder: archive_folder_for(database_path),
            ..ArchiveReport::default()
        });
    }
    let report = archive_older_backups(database_path, KEEP_LATEST_UPGRADE_BACKUPS)?;
    if recognised_backups(database_path)?.len() >= MAX_RETAINED_UPGRADE_BACKUPS {
        return Err(err(
            "Too many older backups are not verified, so EmuWiz will not move them by itself. Open Backups, check them, and archive or remove the ones you no longer need. Nothing was changed.",
        ));
    }
    Ok(report)
}

/// Moves an archived backup (and its receipt) back beside the database.
pub fn restore_archived(database_path: &Path, name: &str) -> Result<()> {
    let folder = archive_folder_for(database_path);
    let parent = database_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if name.contains('/') || name.is_empty() || name == ".." || name == "." {
        return Err(err("not a backup name"));
    }
    let from = folder.join(name);
    if !list_backups(database_path)?
        .iter()
        .any(|row| row.archived && row.path == from)
    {
        return Err(err(format!("{name} is not an archived backup.")));
    }
    move_one(&from, parent)
}

/// Deletes one backup and its receipt, only when `typed_name` is exactly its
/// file name. The newest verified backup beside the database is never deleted
/// here: it is the one an upgrade is rolled back from.
pub fn delete_backup(database_path: &Path, backup_path: &Path, typed_name: &str) -> Result<()> {
    let rows = list_backups(database_path)?;
    let Some(row) = rows.iter().find(|row| row.path == backup_path) else {
        return Err(err(
            "That file is not one of the library's upgrade backups.",
        ));
    };
    if row.name() != typed_name {
        return Err(err("The name did not match, so nothing was deleted."));
    }
    if !row.archived {
        let newest = rows.iter().filter(|r| !r.archived).find(|r| {
            matches!(
                inspect_upgrade_backup(database_path, &r.path),
                UpgradeBackupState::Verified { .. }
            )
        });
        if newest.is_some_and(|newest| newest.path == row.path) {
            return Err(err(
                "This is the newest verified backup, the one an upgrade is rolled back from, so it cannot be deleted. Archive it instead once a newer one exists.",
            ));
        }
    }
    let receipt = receipt_path_for(&row.path);
    fs::remove_file(&row.path)
        .map_err(|e| err(format!("could not delete {}: {e}", row.path.display())))?;
    if fs::symlink_metadata(&receipt).is_ok() {
        let _ = fs::remove_file(&receipt);
    }
    Ok(())
}
