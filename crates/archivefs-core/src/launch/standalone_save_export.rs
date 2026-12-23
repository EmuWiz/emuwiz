//! Copies a save EmuWiz keeps to where a standalone emulator can use it.
//!
//! Shared by every standalone emulator whose saves EmuWiz keeps (Snes9x
//! today). The rules:
//!
//! * the copy gets the exact file name the emulator looks for;
//! * an existing file there is never overwritten unless the person chose
//!   Replace, and then it is backed up first (CHRONOS's verified backup);
//! * nothing is written beside a game unless the person allowed it for this
//!   export; nothing is written into EmuWiz's own save folders;
//! * the copy is written whole and read back before it counts;
//! * a file is replaced only while the emulator is proved closed, and only
//!   if it still holds exactly what was backed up.
//!
//! The folder the person last chose is remembered per emulator.

use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The largest save copied (battery saves are KiB; this bounds a mistake).
const MAX_SAVE_BYTES: u64 = 16 * 1024 * 1024;

/// One export.
#[derive(Clone)]
pub struct SaveExport<'a> {
    /// EmuWiz's save; only read.
    pub source: &'a Path,
    pub folder: &'a Path,
    /// The name the emulator looks for, e.g. `Game (USA).srm`.
    pub file_name: &'a OsStr,
    /// The game's own folder, written only with `allow_game_folder`.
    pub game_folder: Option<&'a Path>,
    pub allow_game_folder: bool,
    /// Folders never written into (EmuWiz's own save folders).
    pub protected: &'a [PathBuf],
    /// The person chose Replace for an existing file.
    pub replace: bool,
    /// Where a replaced file is backed up.
    pub backup_root: &'a Path,
    /// For the backup record, e.g. "Snes9x".
    pub emulator: &'a str,
    /// Proves the emulator is closed for a file about to be replaced, and
    /// keeps that proof held until the replacement is done.
    pub closed: &'a dyn ReplaceGuard,
}

/// Proof that the emulator is closed for one file, held while it is replaced.
pub trait ReplaceGuard {
    /// Proves it now (`Err` says why not) and holds it until the window drops.
    fn hold<'t>(&'t self, target: &'t Path) -> Result<Box<dyn HeldWindow + 't>, String>;
}

/// A held proof of closure.
pub trait HeldWindow {
    /// Still proved now, under what was taken when held.
    fn still_closed(&self) -> bool;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportDone {
    Written(PathBuf),
    /// The earlier file was backed up to `backup` first.
    Replaced {
        path: PathBuf,
        backup: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportStopped {
    /// A file of that name is there: ask Replace, elsewhere or cancel.
    Exists(PathBuf),
    /// The folder is the game's own: ask before writing beside the game.
    GameFolder(PathBuf),
    Refused(String),
}

impl std::fmt::Display for ExportStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exists(path) => {
                write!(f, "{} already exists. Nothing was changed.", path.display())
            }
            Self::GameFolder(path) => write!(
                f,
                "{} is the game's own folder, which EmuWiz leaves alone unless you allow it. Nothing was changed.",
                path.display()
            ),
            Self::Refused(why) => f.write_str(why),
        }
    }
}

fn refused(why: impl Into<String>) -> ExportStopped {
    ExportStopped::Refused(why.into())
}

/// The same folder, compared after resolving links where it exists.
fn same_folder(a: &Path, b: &Path) -> bool {
    let resolve = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    resolve(a) == resolve(b)
}

fn inside(folder: &Path, root: &Path) -> bool {
    let resolve = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    resolve(folder).starts_with(resolve(root))
}

/// A save read while it may be being written (an export beside a running
/// game): the file's size and time are compared before and after the read,
/// and a read that was disturbed is made once more. A save that will not hold
/// still is refused rather than copied half-written.
fn read_steady(path: &Path) -> Result<Vec<u8>, ExportStopped> {
    let stamp = |path: &Path| {
        fs::symlink_metadata(path)
            .ok()
            .map(|meta| (meta.len(), meta.modified().ok()))
    };
    for _ in 0..2 {
        let before = stamp(path);
        let bytes = read_bounded(path)?;
        if bytes.is_empty() {
            // An emulator that has emptied its file and not yet written it.
            return Err(refused(format!(
                "{} is empty right now (the game may be writing it). It was not exported; close the game and try again.",
                path.display()
            )));
        }
        if stamp(path) == before && bytes.len() as u64 == before.map_or(u64::MAX, |(len, _)| len) {
            return Ok(bytes);
        }
    }
    Err(refused(format!(
        "{} was still being written while EmuWiz read it (is the game running?). It was not exported; close the game and try again.",
        path.display()
    )))
}

fn read_bounded(path: &Path) -> Result<Vec<u8>, ExportStopped> {
    let meta = fs::symlink_metadata(path)
        .map_err(|_| refused("EmuWiz has no save for this game yet. Nothing was changed."))?;
    if !meta.is_file() || meta.len() > MAX_SAVE_BYTES {
        return Err(refused(format!(
            "{} is not a save EmuWiz can export. Nothing was changed.",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_SAVE_BYTES).read_to_end(&mut bytes))
        .map_err(|error| refused(format!("Could not read {}: {error}", path.display())))?;
    Ok(bytes)
}

/// Moves `from` to `to` only if `to` is free (`RENAME_NOREPLACE`, which
/// FAT32 and exFAT support too). A filesystem that cannot promise that is
/// refused rather than risking an overwrite.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |path: &Path| {
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    };
    let (from, to) = (c(from)?, c(to)?);
    // SAFETY: both are valid NUL-terminated paths; RENAME_NOREPLACE makes
    // the kernel refuse an existing destination.
    let done = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if done == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// A new file of EmuWiz's own beside `target`, under a name nobody else
/// has: created exclusively (never a link), so nothing existing is opened.
fn own_temporary(target: &Path) -> Result<(PathBuf, fs::File), ExportStopped> {
    use std::os::unix::fs::OpenOptionsExt;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos());
    for attempt in 0..100u32 {
        let mut name = target.as_os_str().to_os_string();
        name.push(format!(
            ".emuwiz-export-{}-{nanos}-{attempt}",
            std::process::id()
        ));
        let path = PathBuf::from(name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(refused(format!(
                    "Could not write beside {}: {error}",
                    target.display()
                )));
            }
        }
    }
    Err(refused(format!(
        "Could not find a free temporary name beside {}.",
        target.display()
    )))
}

/// Writes `bytes` to a new file of EmuWiz's own beside `target`, reads it
/// back, then renames it into place (`replace`) or only if `target` is still
/// free. Only that file is ever removed, and only while it was not moved.
fn place(target: &Path, bytes: &[u8], replace: bool) -> Result<(), ExportStopped> {
    let (temporary, mut file) = own_temporary(target)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let mut moved = false;
    let result = written
        .map_err(|error| refused(format!("Could not write {}: {error}", temporary.display())))
        .and_then(|()| match fs::read(&temporary) {
            Ok(back) if back == bytes => Ok(()),
            _ => Err(refused(
                "The copy did not read back the same. Nothing was changed.",
            )),
        })
        .and_then(|()| {
            if replace {
                fs::rename(&temporary, target)
            } else {
                // Fails if the name was taken meanwhile.
                rename_no_replace(&temporary, target)
            }
            .inspect(|()| moved = true)
            .map_err(|error| match error.raw_os_error() {
                _ if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    ExportStopped::Exists(target.to_path_buf())
                }
                Some(libc::EINVAL | libc::ENOSYS) => refused(format!(
                    "The folder holding {} cannot add a file without the risk of \
                     overwriting one, so nothing was written. Choose another folder.",
                    target.display()
                )),
                _ => refused(format!("Could not write {}: {error}", target.display())),
            })
        });
    if !moved {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub fn export_save_to(export: &SaveExport<'_>) -> Result<ExportDone, ExportStopped> {
    let name = Path::new(export.file_name);
    if name.components().count() != 1 || name.file_name() != Some(export.file_name) {
        return Err(refused("The save's file name is not a plain name."));
    }
    if export
        .protected
        .iter()
        .any(|root| inside(export.folder, root))
    {
        return Err(refused(
            "That folder is where EmuWiz keeps its own saves. Choose another folder.",
        ));
    }
    if let Some(game_folder) = export.game_folder
        && same_folder(export.folder, game_folder)
        && !export.allow_game_folder
    {
        return Err(ExportStopped::GameFolder(export.folder.to_path_buf()));
    }
    let bytes = read_steady(export.source)?;
    fs::create_dir_all(export.folder).map_err(|error| {
        refused(format!(
            "Could not create {}: {error}",
            export.folder.display()
        ))
    })?;
    let target = export.folder.join(export.file_name);
    match fs::symlink_metadata(&target) {
        Err(_) => {
            place(&target, &bytes, false)?;
            Ok(ExportDone::Written(target))
        }
        Ok(meta) if !meta.is_file() => Err(refused(format!(
            "{} is not a plain file, so it is left alone. Nothing was changed.",
            target.display()
        ))),
        Ok(_) if !export.replace => Err(ExportStopped::Exists(target)),
        Ok(_) => {
            let not_closed = |why: String| {
                refused(format!(
                    "{why} {} was not replaced. Nothing was changed.",
                    target.display()
                ))
            };
            // Held from here until the replacement is done.
            let window = export.closed.hold(&target).map_err(not_closed)?;
            let before = read_bounded(&target)?;
            let backup = keep_a_copy(&target, export)?;
            // Right before it is replaced: still closed, still what was kept.
            if !window.still_closed() {
                return Err(not_closed(
                    "The emulator opened the save while it was being backed up.".into(),
                ));
            }
            if read_bounded(&target)? != before {
                return Err(refused(format!(
                    "{} changed while it was being backed up, so it was not replaced. \
                     The earlier version is kept at {}.",
                    target.display(),
                    backup.display()
                )));
            }
            place(&target, &bytes, true)?;
            drop(window);
            Ok(ExportDone::Replaced {
                path: target,
                backup,
            })
        }
    }
}

/// The file about to be replaced, kept with CHRONOS's verified backup.
fn keep_a_copy(target: &Path, export: &SaveExport<'_>) -> Result<PathBuf, ExportStopped> {
    let mut folders = export.protected.to_vec();
    folders.push(export.folder.to_path_buf());
    let describe = crate::save_library::preserve::Describe {
        what: "Save replaced by an export".into(),
        emulator: export.emulator.into(),
        product_code: None,
        title: target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
    };
    crate::save_library::preserve::back_up(
        target,
        &describe,
        export.backup_root,
        &folders,
        &crate::save_library::storage::Guard::default(),
    )
    .map(|backup| backup.location)
    .map_err(|error| {
        refused(format!(
            "The existing save could not be backed up, so it was not replaced: {error:?}"
        ))
    })
}

const REMEMBERED: &str = "standalone-save-export-folders.json";

fn remembered_file(config_dir: &Path) -> PathBuf {
    config_dir.join(REMEMBERED)
}

/// The folder last chosen for `emulator`, if any.
pub fn remembered_folder(config_dir: &Path, emulator: &str) -> Option<PathBuf> {
    let bytes = fs::read(remembered_file(config_dir)).ok()?;
    let folders: std::collections::BTreeMap<String, PathBuf> =
        serde_json::from_slice(&bytes).ok()?;
    folders.get(emulator).cloned()
}

/// Remembers `folder` for `emulator`.
pub fn remember_folder(config_dir: &Path, emulator: &str, folder: &Path) -> Result<(), String> {
    let file = remembered_file(config_dir);
    let mut folders: std::collections::BTreeMap<String, PathBuf> = fs::read(&file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    folders.insert(emulator.to_string(), folder.to_path_buf());
    let text = serde_json::to_vec_pretty(&folders).map_err(|error| error.to_string())?;
    fs::create_dir_all(config_dir).map_err(|error| error.to_string())?;
    let temporary = file.with_extension("json.new");
    fs::write(&temporary, text)
        .and_then(|()| fs::rename(&temporary, &file))
        .map_err(|error| format!("Could not remember the folder: {error}"))
}

#[cfg(test)]
#[path = "standalone_save_export/tests.rs"]
mod tests;
