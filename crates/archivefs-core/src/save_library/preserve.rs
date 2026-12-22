//! Verified backups and exports. The original is only ever read.
//!
//! Memory-card files keep using [`crate::memory_card_manager::backup`]. This
//! adds save states and PCSX2 folder cards, and plain copies of any of them
//! into a folder the person chooses.
//!
//! A copy is kept only if it reads back identical, and the original still
//! reads the same after the copy as before it (so something an emulator was
//! writing is never kept as a "backup"). Nothing is ever overwritten, and
//! nothing is written into a folder an emulator keeps saves in. Saves are read
//! from local storage only, and copies are made there only.

use super::path_text;
use super::states::open_plain;
use super::storage::{Guard, OTHER_INSIDE, Storage};
use crate::memory_card_manager::{CardError, backup as card_backup, sha256_hex, write_new_file};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_FILES: usize = 8192;
const MAX_DEPTH: usize = 8;
const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
const RECORD: &str = "backup.json";
const CONTENT: &str = "content";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackedUpFile {
    /// Path inside the save (just the name, for a single file).
    #[serde(with = "path_text::one")]
    pub name: PathBuf,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveBackup {
    pub format_version: u32,
    #[serde(with = "path_text::one")]
    pub source: PathBuf,
    /// `Save state`, `PS2 folder card`.
    pub what: String,
    pub emulator: String,
    pub product_code: Option<String>,
    pub title: Option<String>,
    pub created_unix_seconds: u64,
    /// The original is a folder.
    pub folder: bool,
    pub files: Vec<BackedUpFile>,
    /// Where this backup is now; not trusted from the record.
    #[serde(skip)]
    pub location: PathBuf,
}

impl SaveBackup {
    pub fn total_bytes(&self) -> u64 {
        self.files
            .iter()
            .fold(0, |total, file| total.saturating_add(file.size))
    }
}

/// What a backup is of, for its record.
#[derive(Debug, Clone, Default)]
pub struct Describe {
    pub what: String,
    pub emulator: String,
    pub product_code: Option<String>,
    pub title: Option<String>,
}

/// `<data dir>/save-backups`.
pub fn default_backup_root() -> crate::Result<PathBuf> {
    Ok(crate::app_dirs::data_dir()?.join("save-backups"))
}

/// `<data dir>/save-exports`.
pub fn default_export_root() -> crate::Result<PathBuf> {
    Ok(crate::app_dirs::data_dir()?.join("save-exports"))
}

fn refused(why: impl Into<String>) -> CardError {
    CardError::Refused(why.into())
}

fn io(context: &str, path: &Path, error: std::io::Error) -> CardError {
    CardError::Io(format!("{context} {}: {error}", path.display()))
}

fn read_plain(path: &Path) -> Result<Vec<u8>, CardError> {
    let (file, _) = open_plain(path, MAX_TOTAL_BYTES)
        .map_err(|why| CardError::Io(format!("{} {why}", path.display())))?;
    let mut bytes = Vec::new();
    file.take(MAX_TOTAL_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| io("cannot read", path, error))?;
    Ok(bytes)
}

/// Every file of a save, as paths inside it. A link, or anything that is not
/// a plain file or folder, is refused: the copy would not be the whole save.
fn members(source: &Path) -> Result<(bool, Vec<PathBuf>), CardError> {
    let meta = fs::symlink_metadata(source).map_err(|error| io("cannot read", source, error))?;
    if meta.is_file() {
        let name = source
            .file_name()
            .ok_or_else(|| CardError::NotAFile(source.to_path_buf()))?;
        return Ok((false, vec![PathBuf::from(name)]));
    }
    if !meta.is_dir() {
        return Err(CardError::NotAFile(source.to_path_buf()));
    }
    fn walk(
        base: &Path,
        inside: &Path,
        depth: usize,
        out: &mut Vec<PathBuf>,
    ) -> Result<(), CardError> {
        if depth > MAX_DEPTH {
            return Err(refused("folders are nested too deeply for a save"));
        }
        let folder = base.join(inside);
        for entry in fs::read_dir(&folder).map_err(|error| io("cannot list", &folder, error))? {
            let entry = entry.map_err(|error| io("cannot list", &folder, error))?;
            let kind = entry
                .file_type()
                .map_err(|error| io("cannot read", &entry.path(), error))?;
            let inside = inside.join(entry.file_name());
            if kind.is_dir() {
                walk(base, &inside, depth + 1, out)?;
            } else if kind.is_file() {
                out.push(inside);
            } else {
                return Err(refused(format!(
                    "{} is a link or a special file, so a copy would not be the whole save",
                    entry.path().display()
                )));
            }
            if out.len() > MAX_FILES {
                return Err(refused(format!("more than {MAX_FILES} files")));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(source, Path::new(""), 0, &mut out)?;
    out.sort();
    Ok((true, out))
}

/// Hashes of everything in the save as it is now.
fn fingerprint(source: &Path) -> Result<(bool, Vec<BackedUpFile>), CardError> {
    let (folder, names) = members(source)?;
    let mut total = 0;
    let files = names
        .into_iter()
        .map(|name| {
            let bytes = read_plain(&member_path(source, folder, &name))?;
            total += bytes.len() as u64;
            if total > MAX_TOTAL_BYTES {
                return Err(CardError::TooLarge(total));
            }
            Ok(BackedUpFile {
                name,
                size: bytes.len() as u64,
                sha256: sha256_hex(&bytes),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((folder, files))
}

fn member_path(source: &Path, folder: bool, name: &Path) -> PathBuf {
    if folder {
        source.join(name)
    } else {
        source.to_path_buf()
    }
}

/// Refuses a destination inside (or equal to) a folder emulators keep saves
/// in: a copy there could be picked up by the emulator as a save. Also one
/// that is not on local storage, before anything looks at it.
fn require_outside(
    destination: &Path,
    save_folders: &[PathBuf],
    guard: &Guard,
) -> Result<(), CardError> {
    guard
        .require_local_destination(destination)
        .map_err(CardError::Refused)?;
    // The nearest existing ancestor, so a folder not made yet is judged too.
    let existing = destination
        .ancestors()
        .find(|path| fs::metadata(path).is_ok())
        .ok_or_else(|| refused("the destination does not exist"))?;
    let real = fs::canonicalize(existing).map_err(|error| io("cannot read", existing, error))?;
    let rest = destination.strip_prefix(existing).unwrap_or(Path::new(""));
    if rest
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err(refused("the destination is not a plain path"));
    }
    let real = real.join(rest);
    let mounts = guard.mounts();
    for folder in save_folders {
        // One on remote storage is compared without touching it.
        let folder = if mounts.place(folder).storage == Storage::Local {
            fs::canonicalize(folder).unwrap_or_else(|_| folder.clone())
        } else {
            mounts.resolved(folder)
        };
        if real.starts_with(&folder) {
            return Err(refused(format!(
                "{} is where an emulator keeps its saves; choose another folder",
                folder.display()
            )));
        }
    }
    Ok(())
}

fn private_folder(path: &Path) -> Result<(), CardError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|error| io("cannot create", path, error))
}

/// Removes only what this module itself just made, not what may have taken
/// its place since.
struct Unfinished(Option<(PathBuf, u64, u64)>);

impl Unfinished {
    fn new(path: &Path) -> Self {
        let mut made = Self(None);
        made.made(path);
        made
    }

    fn made(&mut self, path: &Path) {
        self.0 = fs::symlink_metadata(path)
            .ok()
            .map(|meta| (path.to_path_buf(), meta.dev(), meta.ino()));
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some((path, device, inode)) = self.0.take() {
            let _ = match fs::symlink_metadata(&path) {
                Ok(meta) if (meta.dev(), meta.ino()) != (device, inode) => Ok(()),
                Ok(meta) if meta.is_dir() => fs::remove_dir_all(&path),
                Ok(_) => fs::remove_file(&path),
                Err(_) => Ok(()),
            };
        }
    }
}

/// Copies `source` (file or folder) to the new path `target`, then proves
/// the copy and the original agree.
pub(crate) fn copy_verified(
    source: &Path,
    target: &Path,
) -> Result<(bool, Vec<BackedUpFile>), CardError> {
    let (folder, files) = fingerprint(source)?;
    if fs::symlink_metadata(target).is_ok() {
        return Err(CardError::DestinationExists(target.to_path_buf()));
    }
    if folder {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(target)
            .map_err(|error| io("cannot create", target, error))?;
    }
    let mut unfinished = Unfinished(None);
    if folder {
        unfinished.made(target);
    }
    for file in &files {
        let to = member_path(target, folder, &file.name);
        if folder && let Some(parent) = to.parent() {
            private_folder(parent)?;
        }
        let bytes = read_plain(&member_path(source, folder, &file.name))?;
        write_new_file(&to, &bytes)?;
        if !folder {
            unfinished.made(target);
        }
    }
    let (_, copied) = fingerprint(target)?;
    let same = copied.len() == files.len()
        && copied
            .iter()
            .zip(&files)
            .all(|(copy, file)| copy.sha256 == file.sha256 && (!folder || copy.name == file.name));
    if !same {
        return Err(CardError::VerificationFailed(
            "the copy does not read back identical to the original".into(),
        ));
    }
    if fingerprint(source)? != (folder, files.clone()) {
        return Err(refused(
            "the save changed while it was being copied (is its emulator running?). Nothing \
             was kept; try again when the emulator is closed",
        ));
    }
    unfinished.0 = None;
    Ok((folder, files))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Letters, digits, `-`, `_`, `.`; never empty, never starting with a dot.
pub fn safe_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || "-_.".contains(character) {
                character
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    let safe = safe.trim_start_matches('.');
    if safe.is_empty() {
        "save".to_string()
    } else {
        safe.to_string()
    }
}

fn require_local(source: &Path, guard: &Guard) -> Result<(), CardError> {
    guard.require_whole(source).map_err(CardError::Refused)
}

/// Backs up a memory-card file with [`card_backup`].
pub fn back_up_card(
    card: &Path,
    backup_root: &Path,
    save_folders: &[PathBuf],
    guard: &Guard,
) -> Result<card_backup::CardBackup, CardError> {
    require_local(card, guard)?;
    require_outside(backup_root, save_folders, guard)?;
    card_backup::backup_card(card, backup_root)
}

/// Re-reads a card backup, and its card if that is on local storage.
pub fn check_card_backup(
    record_file: &Path,
    guard: &Guard,
) -> Result<card_backup::BackupCheck, CardError> {
    require_local(record_file, guard)?;
    card_backup::verify_backup_where(record_file, &|card| {
        compared(card, guard).map_err(String::from)
    })
}

/// Whether an original may be read to compare a backup with it. One that is
/// simply gone may: looking is how that is told.
fn compared(original: &Path, guard: &Guard) -> Result<(), &'static str> {
    let place = guard.place(original);
    if place.storage == Storage::Local && guard.mounts().other_inside(original) {
        return Err(OTHER_INSIDE);
    }
    if place.storage == Storage::Local || (place.absent && !place.through_link) {
        return Ok(());
    }
    Err(place.because())
}

/// Backs up a save state or a folder card.
pub fn back_up(
    source: &Path,
    describe: &Describe,
    backup_root: &Path,
    save_folders: &[PathBuf],
    guard: &Guard,
) -> Result<SaveBackup, CardError> {
    require_local(source, guard)?;
    require_outside(backup_root, save_folders, guard)?;
    private_folder(backup_root)?;
    let created_unix_seconds = now();
    let name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let location = unused(
        backup_root,
        &format!("{created_unix_seconds}-{}", safe_name(&name)),
        "",
    );
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&location)
        .map_err(|error| io("cannot create", &location, error))?;
    let mut unfinished = Unfinished::new(&location);
    let content = location.join(CONTENT);
    private_folder(&content)?;
    let (folder, files) = copy_verified(source, &content.join(safe_name(&name)))?;
    let backup = SaveBackup {
        format_version: 1,
        source: source.to_path_buf(),
        what: describe.what.clone(),
        emulator: describe.emulator.clone(),
        product_code: describe.product_code.clone(),
        title: describe.title.clone(),
        created_unix_seconds,
        folder,
        files,
        location: location.clone(),
    };
    let record = serde_json::to_vec_pretty(&backup)
        .map_err(|error| CardError::Io(format!("cannot write the backup record: {error}")))?;
    write_new_file(&location.join(RECORD), &record)?;
    unfinished.0 = None;
    Ok(backup)
}

fn load_backup(location: &Path) -> Option<SaveBackup> {
    let record = location.join(RECORD);
    let meta = fs::symlink_metadata(&record).ok()?;
    if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return None;
    }
    let mut backup: SaveBackup = serde_json::from_slice(&fs::read(&record).ok()?).ok()?;
    if backup.format_version != 1 {
        return None;
    }
    backup.location = location.to_path_buf();
    Some(backup)
}

/// Every backup in `root`, newest first.
pub fn list_backups(root: &Path) -> Vec<SaveBackup> {
    let mut backups: Vec<SaveBackup> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| load_backup(&entry.path()))
        .collect();
    backups.sort_by(|a, b| {
        (b.created_unix_seconds, &a.location).cmp(&(a.created_unix_seconds, &b.location))
    });
    backups
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Original {
    Unchanged,
    Changed,
    Missing,
    /// Not looked at, for the storage it is on.
    NotRead(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackupCheck {
    pub intact: bool,
    pub original: Original,
}

impl BackupCheck {
    pub fn detail(self) -> String {
        let text = match (self.intact, self.original) {
            (true, Original::NotRead(why)) => {
                return format!("The backup is intact. The original was not compared: {why}.");
            }
            (false, _) => "The backup is missing files or no longer matches its record.",
            (true, Original::Unchanged) => {
                "The backup is intact, and the original still has exactly this content."
            }
            (true, Original::Changed) => {
                "The backup is intact. The original has changed since it was made."
            }
            (true, Original::Missing) => {
                "The backup is intact. The original is no longer where it was."
            }
        };
        text.to_string()
    }
}

fn same_content(path: &Path, backup: &SaveBackup) -> bool {
    fingerprint(path).is_ok_and(|(folder, files)| {
        folder == backup.folder
            && files.len() == backup.files.len()
            && files
                .iter()
                .zip(&backup.files)
                .all(|(now, then)| now.sha256 == then.sha256 && (!folder || now.name == then.name))
    })
}

/// Re-reads a backup and compares it with its record, and with the original
/// if that is on local storage.
pub fn check_backup(backup: &SaveBackup, guard: &Guard) -> Result<BackupCheck, CardError> {
    require_local(&backup.location, guard)?;
    let name = backup
        .source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let content = backup.location.join(CONTENT);
    let copy = content.join(safe_name(&name));
    // Reached through a link, what is read may be the original itself.
    let own = [&backup.location, &content]
        .iter()
        .all(|folder| fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir()));
    Ok(BackupCheck {
        intact: own && same_content(&copy, backup),
        original: if let Err(why) = compared(&backup.source, guard) {
            Original::NotRead(why)
        } else if fs::symlink_metadata(&backup.source).is_err() {
            Original::Missing
        } else if same_content(&backup.source, backup) {
            Original::Unchanged
        } else {
            Original::Changed
        },
    })
}

/// `<folder>/<stem><suffix>`, or with `-2`, `-3`… when that exists.
pub fn unused(folder: &Path, stem: &str, suffix: &str) -> PathBuf {
    let mut path = folder.join(format!("{stem}{suffix}"));
    let mut number = 2;
    while fs::symlink_metadata(&path).is_ok() {
        path = folder.join(format!("{stem}-{number}{suffix}"));
        number += 1;
    }
    path
}

/// Copies a whole card or state into `folder`, under a name not in use.
pub fn export_copy(
    source: &Path,
    folder: &Path,
    save_folders: &[PathBuf],
    guard: &Guard,
) -> Result<PathBuf, CardError> {
    require_local(source, guard)?;
    require_outside(folder, save_folders, guard)?;
    private_folder(folder)?;
    let name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "save".into());
    let (stem, suffix) = match name.find('.') {
        Some(0) | None => (name.as_str(), ""),
        Some(_) => name
            .rfind('.')
            .map_or((name.as_str(), ""), |at| (&name[..at], &name[at..])),
    };
    let target = unused(folder, stem, suffix);
    copy_verified(source, &target)?;
    Ok(target)
}

/// Exports one save from a card into `folder` as a single-save file, and
/// proves what was written: the new file is read back, and the card again.
pub fn export_card_save(
    card: &Path,
    save_name: &str,
    format: &str,
    folder: &Path,
    save_folders: &[PathBuf],
    guard: &Guard,
) -> Result<PathBuf, CardError> {
    require_local(card, guard)?;
    require_outside(folder, save_folders, guard)?;
    private_folder(folder)?;
    let target = unused(folder, &safe_name(save_name), &format!(".{format}"));
    let export = crate::memory_card_manager::export_save(card, save_name, &target)?;
    prove_export(&export)?;
    Ok(target)
}

/// Removes the new file if it, or the card, is not what was exported.
fn prove_export(export: &crate::memory_card_manager::SaveExport) -> Result<(), CardError> {
    let mut unfinished = Unfinished::new(&export.destination);
    let written = read_plain(&export.destination)?;
    if written.len() as u64 != export.bytes || sha256_hex(&written) != export.sha256 {
        return Err(CardError::VerificationFailed(
            "the exported file does not read back as it was written".into(),
        ));
    }
    if sha256_hex(&read_plain(&export.source_card)?) != export.source_card_sha256 {
        return Err(refused(
            "the card changed while the save was exported (is its emulator running?). Nothing \
             was kept; try again when the emulator is closed",
        ));
    }
    unfinished.0 = None;
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn a_file_put_in_place_of_an_unfinished_one_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        fs::write(&path, b"ours").unwrap();
        let ours = Unfinished::new(&path);
        fs::write(dir.path().join("b"), b"theirs").unwrap();
        fs::rename(dir.path().join("b"), &path).unwrap();
        drop(ours);
        assert_eq!(fs::read(&path).unwrap(), b"theirs");
        drop(Unfinished::new(&path));
        assert!(!path.exists());
    }

    #[test]
    fn an_export_that_does_not_read_back_or_whose_card_changed_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let card = dir.path().join("card.mcd");
        let target = dir.path().join("save.mcs");
        let export = crate::memory_card_manager::SaveExport {
            save_name: "S".into(),
            destination: target.clone(),
            format: "mcs",
            bytes: 4,
            sha256: sha256_hex(b"save"),
            source_card: card.clone(),
            source_card_sha256: sha256_hex(b"card"),
        };
        for (written, card_now, kept) in [
            (&b"save"[..], &b"card"[..], true),
            (b"sAve", b"card", false),
            (b"save and more", b"card", false),
            (b"save", b"card played on", false),
        ] {
            fs::write(&target, written).unwrap();
            fs::write(&card, card_now).unwrap();
            assert_eq!(prove_export(&export).is_ok(), kept);
            assert_eq!(target.exists(), kept);
            assert_eq!(fs::read(&card).unwrap(), card_now);
        }
        // A card that cannot be read again proves nothing.
        fs::write(&target, b"save").unwrap();
        fs::remove_file(&card).unwrap();
        assert!(prove_export(&export).is_err() && !target.exists());
    }
}
