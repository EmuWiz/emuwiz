//! Kept disks by library row, for the emulators EmuWiz starts directly
//! (Amiberry, Atari800, Caprice32, FS-UAE hard disks).
//!
//! The copy itself is [`super`]'s: `<data>/game-working/<first 24 hex of the
//! original's SHA-256>/<disk>`, made once by `keep_loose`, never overwritten,
//! backed up and restored by `save_snapshots::kept_copies`. One game has one
//! kept disk whichever emulator plays it.
//!
//! This adds what a library row needs on top (owner ruling and instructions
//! 8, 10 and 12, 2026-12-05):
//!
//! - a small row note inside the kept folder ([`ROW_NOTE`]): the library row,
//!   the original it was made from and the emulators that played it. It is a
//!   note like `emuwiz-played-from-*.json`, so it is never taken for a disk
//!   and travels with a backup;
//! - "the original changed": a changed original has other content, so it gets
//!   a folder of its own and one folder never holds two live copies. When the
//!   row's earlier folder holds progress the game is not started and the
//!   player chooses: [`keep_saved_for_row`] or [`start_again_for_row`].
//!   Neither moves or deletes anything;
//! - the emulator is handed the copy under a name EmuWiz makes
//!   (`disk.<type>`), so nothing a library file is called reaches a command
//!   line.
//!
//! The original is only ever read. A library image an emulator modified in
//! the past is simply the original as it is now; nothing here repairs,
//! replaces or re-downloads one.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{History, digest_of, is_note, keep_loose, named_link, note_played, refuse_unsettled};
use crate::launch::amiga_hdf_working_copy::small_working_copy_as;
use crate::launch::beebjit;

/// Name of the row note in a kept folder.
pub const ROW_NOTE: &str = "emuwiz-row.json";

/// Characters of the original's SHA-256 a kept folder is named by.
const KEY_LENGTH: usize = 24;

/// Most a row note may be to be read.
const MAX_NOTE_BYTES: u64 = 64 * 1024;

/// Which game a kept folder belongs to, and what was chosen for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowNote {
    /// The library row the copy was last played as.
    pub row: PathBuf,
    /// The real file the copy was made from (the row itself, or where its
    /// link led), as `stat` showed it then.
    pub original: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub modified_seconds: i64,
    pub modified_nanoseconds: i64,
    /// The original's SHA-256 when the copy was made. Empty for a copy made
    /// before row notes existed.
    pub sha256: String,
    /// The disk's file name in this folder.
    pub copy: String,
    /// Every emulator that has played this folder: what "is this copy open
    /// now" looks for.
    #[serde(default)]
    pub emulators: Vec<String>,
    /// SHA-256 of later originals the player chose to keep playing this copy
    /// for ("Keep my saved disk").
    #[serde(default)]
    pub confirmed_for: Vec<String>,
    /// Kept folders (by name) the player chose to start again instead of
    /// ("Start again from the original"). They stay kept folders.
    #[serde(default)]
    pub started_again_from: Vec<String>,
}

/// The row note of `folder`, when it has a readable one.
#[must_use]
pub fn read_row_note(folder: &Path) -> Option<RowNote> {
    let path = folder.join(ROW_NOTE);
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_NOTE_BYTES {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn write_row_note(folder: &Path, note: &RowNote) -> Result<(), String> {
    // A name that is not valid text cannot be written down; Play is not
    // refused for it (the played-from notes have the same rule).
    let Ok(text) = serde_json::to_vec_pretty(note) else {
        return Ok(());
    };
    super::replace(&folder.join(ROW_NOTE), &text)
        .map_err(|e| format!("cannot record which game the private copy is for: {e}"))
}

fn is_key(name: &str) -> bool {
    name.len() == KEY_LENGTH && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn key_of(folder: &Path) -> Option<&str> {
    folder
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| is_key(n))
}

/// Every kept folder under `root`, by name.
fn kept_folders(root: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| key_of(path).is_some())
        .collect();
    folders.sort();
    folders
}

/// The one disk a loose game's kept folder holds: its only regular file that
/// is neither a note nor a save or setting kept beside it. `None` when that
/// is not exactly one file (a set of disks is not handled here).
#[must_use]
pub fn single_disk(folder: &Path) -> Option<PathBuf> {
    if let Some(note) = read_row_note(folder) {
        let disk = folder.join(&note.copy);
        if Path::new(&note.copy).components().count() == 1
            && std::fs::symlink_metadata(&disk).is_ok_and(|m| m.is_file())
        {
            return Some(disk);
        }
    }
    let mut disks = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or(".");
            !is_note(path)
                && !name.starts_with('.')
                && !name.ends_with(".json")
                && !name.ends_with(".sav")
        });
    let only = disks.next()?;
    disks.next().is_none().then_some(only)
}

/// The disk in `folder` the game file `real` plays: the one of its own name
/// (two games with the same bytes share a folder, each with its own disk),
/// else the folder's only disk.
fn disk_for(folder: &Path, real: &Path) -> Option<PathBuf> {
    real.file_name()
        .map(|name| folder.join(name))
        .filter(|disk| std::fs::symlink_metadata(disk).is_ok_and(|m| m.is_file()))
        .or_else(|| single_disk(folder))
}

/// Whether the disk kept in `folder` is no longer the original it was made
/// from: the game has saved onto it. Reads the kept disk (local).
fn holds_progress(folder: &Path) -> bool {
    let (Some(key), Some(disk)) = (key_of(folder), single_disk(folder)) else {
        return false;
    };
    digest_of(&disk).is_ok_and(|digest| !digest.starts_with(key))
}

/// The kept folders that belong to the library row `row` (or to a name
/// EmuWiz's own Rename History proves it had): by row note, or by the
/// played-from notes every kept folder has.
fn folders_of_row(root: &Path, row: &Path, real: &Path, history: History) -> Vec<PathBuf> {
    let mut names = vec![row.to_path_buf(), real.to_path_buf()];
    names.extend(history(row).unwrap_or_default());
    kept_folders(root)
        .into_iter()
        .filter(|folder| {
            read_row_note(folder).is_some_and(|note| names.contains(&note.row))
                || super::played_from(folder)
                    .iter()
                    .any(|played| names.contains(played))
        })
        .collect()
}

/// The other library games that play the kept folder `folder`, for the page
/// of the game at `row` (whose file is `real`): every path the folder's
/// notes name except this row and its file. A kept disk belongs to the
/// content of the file it was made from, so two library games that lead to
/// the same file (two links, or a link and the file itself) share one, and
/// each game's page says so. Reads the folder's small notes only.
#[must_use]
pub fn shared_with_rows(folder: &Path, row: &Path, real: &Path) -> Vec<PathBuf> {
    let mut others: Vec<PathBuf> = super::played_from(folder)
        .into_iter()
        .filter(|played| played != row && played != real)
        .collect();
    others.sort();
    others.dedup();
    others
}

/// The BBC Micro disc `real` holds, when it is a ZIP of exactly one: a game
/// saves onto the disc, so the disc is what is kept, not the ZIP.
fn zipped_disc(real: &Path) -> Option<beebjit::Disc> {
    beebjit::is_zipped_disc(real, beebjit::PLATFORM_ID)
        .then(|| beebjit::read_disc(real).ok())
        .flatten()
}

/// The SHA-256 a game's kept folder is named by: of the file, or of the disc
/// inside a ZIP of one. The same disc, zipped or not, has one folder.
fn original_digest(real: &Path) -> Result<String, String> {
    match zipped_disc(real) {
        Some(disc) => Ok(disc.sha256),
        None => digest_of(real),
    }
}

/// [`keep_loose`], taking the disc out of a ZIP of one first.
fn keep_original(root: &Path, real: &Path, history: History) -> Result<PathBuf, String> {
    let Some(disc) = zipped_disc(real) else {
        return keep_loose(root, real, history);
    };
    let folder = root.join(&disc.sha256[..KEY_LENGTH]);
    refuse_unsettled(&folder)?;
    let copy = match single_disk(&folder) {
        Some(disk) => disk,
        None => {
            let taken_out = tempfile::NamedTempFile::new()
                .and_then(|file| std::fs::write(file.path(), &disc.bytes).map(|()| file))
                .map_err(|e| format!("cannot take the disc out of its ZIP: {e}"))?;
            let name = Path::new(real.file_stem().ok_or("the game has no name")?).to_path_buf();
            let mut name = name.into_os_string();
            name.push(format!(".{}", disc.kind.extension()));
            small_working_copy_as(taken_out.path(), &name, root)?
        }
    };
    if copy.parent() != Some(folder.as_path()) {
        return Err("the game changed while it was being read".into());
    }
    note_played(&folder, real)?;
    Ok(copy)
}

/// Which kept folder the row plays now.
enum Resolved {
    /// The folder named by the original as it is now (it may not exist yet).
    Current { digest: String },
    /// An earlier folder the player chose to keep playing.
    Saved { folder: PathBuf },
    /// An earlier folder holds progress and nothing has been chosen.
    Changed { folder: PathBuf, digest: String },
}

fn resolve(root: &Path, row: &Path, real: &Path, history: History) -> Result<Resolved, String> {
    resolve_known(root, row, real, history, original_digest(real)?)
}

fn resolve_known(
    root: &Path,
    row: &Path,
    real: &Path,
    history: History,
    digest: String,
) -> Result<Resolved, String> {
    let key = &digest[..KEY_LENGTH];
    let earlier: Vec<PathBuf> = folders_of_row(root, row, real, history)
        .into_iter()
        .filter(|folder| key_of(folder) != Some(key))
        .collect();
    if let Some(folder) = earlier.iter().find(|folder| {
        read_row_note(folder).is_some_and(|note| note.confirmed_for.contains(&digest))
    }) {
        return Ok(Resolved::Saved {
            folder: folder.clone(),
        });
    }
    let started_again_from = read_row_note(&root.join(key))
        .map(|note| note.started_again_from)
        .unwrap_or_default();
    for folder in earlier {
        let name = key_of(&folder).unwrap_or_default().to_owned();
        if !started_again_from.contains(&name) && holds_progress(&folder) {
            return Ok(Resolved::Changed { folder, digest });
        }
    }
    Ok(Resolved::Current { digest })
}

/// What a page shows about the kept disk of the game at a library row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKeptStatus {
    /// Never played this way: a copy is made at the first start.
    NoCopyYet,
    /// The kept disk the next start uses.
    Kept { folder: PathBuf, disk: PathBuf },
    /// The original is no longer what the saved disk was made from, and the
    /// saved disk holds progress: the player chooses.
    OriginalChanged { folder: PathBuf, disk: PathBuf },
    /// The game file or the kept folders cannot be read, as a sentence.
    Unavailable(String),
}

/// Read-only. Reads the original (to name its folder), so never call it on an
/// interface thread. `real` is the file the row leads to, already resolved by
/// the shared link gate (the row itself when no link is involved).
#[must_use]
pub fn kept_status_for_row(
    root: &Path,
    row: &Path,
    real: &Path,
    history: History,
) -> RowKeptStatus {
    match original_digest(real) {
        Ok(digest) => kept_status_for_row_known(root, row, real, history, digest),
        Err(reason) => RowKeptStatus::Unavailable(reason),
    }
}

/// [`kept_status_for_row`] for a page refreshing what it shows: the
/// original's digest is held for the unchanged file (same device, inode,
/// size, modification and change times) instead of being read again on
/// every refresh (review F3 of #776). For showing only: every action reads
/// the original again with [`kept_status_for_row`].
#[must_use]
pub fn kept_status_for_row_held(
    root: &Path,
    row: &Path,
    real: &Path,
    history: History,
) -> RowKeptStatus {
    match held_digest(real) {
        Ok(digest) => kept_status_for_row_known(root, row, real, history, digest),
        Err(reason) => RowKeptStatus::Unavailable(reason),
    }
}

type Stamp = (u64, u64, u64, i64, i64, i64, i64);

fn stamp_of(path: &Path) -> Option<Stamp> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.file_type().is_file().then(|| {
        (
            meta.dev(),
            meta.ino(),
            meta.size(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        )
    })
}

static HELD_DIGESTS: std::sync::Mutex<Vec<(PathBuf, Stamp, String)>> =
    std::sync::Mutex::new(Vec::new());
const HELD_AT_MOST: usize = 32;

fn held_digest(real: &Path) -> Result<String, String> {
    let held = |stamp: &Stamp| {
        HELD_DIGESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(path, at, _)| path == real && at == stamp)
            .map(|(_, _, digest)| digest.clone())
    };
    let before = stamp_of(real);
    if let Some(digest) = before.as_ref().and_then(held) {
        return Ok(digest);
    }
    let digest = original_digest(real)?;
    // Held only when the file did not change while it was read.
    if let Some(stamp) = before.filter(|stamp| stamp_of(real).as_ref() == Some(stamp)) {
        let mut digests = HELD_DIGESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        digests.retain(|(path, _, _)| path != real);
        if digests.len() >= HELD_AT_MOST {
            digests.remove(0);
        }
        digests.push((real.to_path_buf(), stamp, digest.clone()));
    }
    Ok(digest)
}

/// [`kept_status_for_row`] with the original's digest already known.
#[must_use]
pub fn kept_status_for_row_known(
    root: &Path,
    row: &Path,
    real: &Path,
    history: History,
    digest: String,
) -> RowKeptStatus {
    let with_disk = |folder: PathBuf, changed: bool| match disk_for(&folder, real) {
        Some(disk) if changed => RowKeptStatus::OriginalChanged { folder, disk },
        Some(disk) => RowKeptStatus::Kept { folder, disk },
        None => RowKeptStatus::NoCopyYet,
    };
    match resolve_known(root, row, real, history, digest) {
        Err(reason) => RowKeptStatus::Unavailable(reason),
        Ok(Resolved::Changed { folder, .. }) => with_disk(folder, true),
        Ok(Resolved::Saved { folder }) => with_disk(folder, false),
        Ok(Resolved::Current { digest }) => with_disk(root.join(&digest[..KEY_LENGTH]), false),
    }
}

/// A game's kept disk, ready for an emulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptDisk {
    pub folder: PathBuf,
    /// The kept disk itself.
    pub disk: PathBuf,
    /// What the emulator is given: a private link to `disk` under a name
    /// EmuWiz made (`disk.<type>`).
    pub handed: PathBuf,
}

/// Why no kept disk can be handed to the emulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeptRefusal {
    /// The original's content is not what this game's saved disk was made
    /// from. Nothing was changed; the player chooses.
    OriginalChanged { folder: PathBuf, reason: String },
    /// Anything else, as a plain sentence. Nothing was started.
    Other(String),
}

impl KeptRefusal {
    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Self::OriginalChanged { reason, .. } | Self::Other(reason) => reason,
        }
    }
}

impl From<String> for KeptRefusal {
    fn from(reason: String) -> Self {
        Self::Other(reason)
    }
}

/// `disk.<type>`. `kind` is the media type the launcher verified from the
/// file's contents (the extension its emulator must see); without one, the
/// row's own extension when it is short and plain, else `img`. A library file
/// may carry any extension: the emulator picks its loader by the name it is
/// given, so a verified type always wins over the file's own name.
fn handed_name(real: &Path, kind: Option<&str>) -> String {
    let plain = |extension: &&str| {
        (1..=8).contains(&extension.len())
            && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
    };
    let kind = kind
        .filter(plain)
        .or_else(|| {
            real.extension()
                .and_then(|extension| extension.to_str())
                .filter(plain)
        })
        .map_or_else(|| "img".to_owned(), str::to_ascii_lowercase);
    format!("disk.{kind}")
}

/// Writes or brings up to date the row note of `folder`.
fn note_row(
    folder: &Path,
    row: &Path,
    real: &Path,
    digest: Option<&str>,
    disk: &Path,
    emulator: &str,
) -> Result<(), String> {
    let metadata =
        std::fs::metadata(real).map_err(|e| format!("{} cannot be read: {e}", real.display()))?;
    let copy = disk
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("the private copy's name is not valid text")?
        .to_owned();
    let mut note = read_row_note(folder).unwrap_or(RowNote {
        row: row.to_path_buf(),
        original: real.to_path_buf(),
        device: metadata.dev(),
        inode: metadata.ino(),
        size: metadata.size(),
        modified_seconds: metadata.mtime(),
        modified_nanoseconds: metadata.mtime_nsec(),
        sha256: digest.unwrap_or_default().to_owned(),
        copy: copy.clone(),
        emulators: Vec::new(),
        confirmed_for: Vec::new(),
        started_again_from: Vec::new(),
    });
    let before = note.clone();
    note.row = row.to_path_buf();
    note.copy = copy;
    if let Some(digest) = digest {
        // This folder is the one the original names now.
        note.original = real.to_path_buf();
        note.device = metadata.dev();
        note.inode = metadata.ino();
        note.size = metadata.size();
        note.modified_seconds = metadata.mtime();
        note.modified_nanoseconds = metadata.mtime_nsec();
        note.sha256 = digest.to_owned();
    }
    if !emulator.is_empty() && !note.emulators.iter().any(|known| known == emulator) {
        note.emulators.push(emulator.to_owned());
    }
    if note != before || !folder.join(ROW_NOTE).exists() {
        write_row_note(folder, &note)?;
    }
    // So the game's Saves page and its backups find this folder by the row.
    note_played(folder, row)
}

/// The copy `keep_loose` returned, as the file itself: under another name it
/// returns a private link to it.
fn copy_itself(started: PathBuf) -> PathBuf {
    match std::fs::read_link(&started) {
        Ok(target) if target.is_absolute() => target,
        _ => started,
    }
}

/// The kept disk for the game at the library row `row`, whose real file is
/// `real`. Makes the copy when there is none (the original is only read),
/// records the row, and returns what the emulator `emulator` is given.
///
/// Refuses, changing nothing, when the original is no longer what the row's
/// saved disk was made from and that disk holds progress.
pub fn keep_disk_for_row(
    root: &Path,
    row: &Path,
    real: &Path,
    emulator: &str,
    history: History,
) -> Result<KeptDisk, KeptRefusal> {
    keep_disk_for_row_as(root, row, real, emulator, history, None)
}

/// [`keep_disk_for_row`], handing the disk over as the media type `kind`
/// (an extension without its dot) that the launcher verified, whatever the
/// library file is called.
pub fn keep_disk_for_row_as(
    root: &Path,
    row: &Path,
    real: &Path,
    emulator: &str,
    history: History,
    kind: Option<&str>,
) -> Result<KeptDisk, KeptRefusal> {
    let (folder, disk) = match resolve(root, row, real, history)? {
        Resolved::Changed { folder, .. } => {
            return Err(KeptRefusal::OriginalChanged {
                reason: format!(
                    "the original of this game is no longer the one your saved disk was made \
                     from. Your saved disk has not been touched ({}). Choose whether to keep \
                     playing your saved disk or to start again from the new original",
                    folder.display()
                ),
                folder,
            });
        }
        Resolved::Saved { folder } => {
            refuse_unsettled(&folder)?;
            let disk = single_disk(&folder)
                .ok_or_else(|| format!("{} no longer holds one disk", folder.display()))?;
            note_row(&folder, row, real, None, &disk, emulator)?;
            (folder, disk)
        }
        Resolved::Current { digest } => {
            let folder = root.join(&digest[..KEY_LENGTH]);
            let disk = copy_itself(keep_original(root, real, history)?);
            if disk.parent() != Some(folder.as_path()) {
                return Err(KeptRefusal::Other(
                    "the game changed while it was being read".into(),
                ));
            }
            note_row(&folder, row, real, Some(&digest), &disk, emulator)?;
            (folder, disk)
        }
    };
    let handed = named_link(root, &disk, std::ffi::OsStr::new(&handed_name(real, kind)))?;
    Ok(KeptDisk {
        folder,
        disk,
        handed,
    })
}

/// "Keep my saved disk": the row keeps playing its saved disk although the
/// original is now something else. Only the row note is written.
pub fn keep_saved_for_row(
    root: &Path,
    row: &Path,
    real: &Path,
    history: History,
) -> Result<String, String> {
    let Resolved::Changed { folder, digest } = resolve(root, row, real, history)? else {
        return Err("there is nothing to choose for this game".into());
    };
    let disk = single_disk(&folder)
        .ok_or_else(|| format!("{} no longer holds one disk", folder.display()))?;
    note_row(&folder, row, real, None, &disk, "")?;
    let mut note = read_row_note(&folder).ok_or("the choice could not be recorded")?;
    if !note.confirmed_for.contains(&digest) {
        note.confirmed_for.push(digest);
    }
    write_row_note(&folder, &note)?;
    Ok("Your saved disk is kept and will be used from now on.".into())
}

/// "Start again from the original": the row plays a new copy of the original
/// as it is now. The earlier saved disk stays where it is, a kept folder
/// like any other: nothing is moved or deleted.
pub fn start_again_for_row(
    root: &Path,
    row: &Path,
    real: &Path,
    history: History,
) -> Result<String, String> {
    let Resolved::Changed {
        folder: earlier,
        digest,
    } = resolve(root, row, real, history)?
    else {
        return Err("there is nothing to choose for this game".into());
    };
    let folder = root.join(&digest[..KEY_LENGTH]);
    let disk = copy_itself(keep_original(root, real, history)?);
    if disk.parent() != Some(folder.as_path()) {
        return Err("the game changed while it was being read".into());
    }
    note_row(&folder, row, real, Some(&digest), &disk, "")?;
    let mut note = read_row_note(&folder).ok_or("the choice could not be recorded")?;
    let name = key_of(&earlier).unwrap_or_default().to_owned();
    if !note.started_again_from.contains(&name) {
        note.started_again_from.push(name);
    }
    write_row_note(&folder, &note)?;
    Ok(format!(
        "Started again from the original. Your earlier saved disk was not changed and is kept: {}",
        earlier.display()
    ))
}

/// After the player brought an earlier saved disk back into `folder`
/// (`game_working_earlier::use_again`): the row plays that folder, also when
/// the original now names another one. Only row notes are written.
pub fn play_folder_for_row(
    root: &Path,
    folder: &Path,
    row: &Path,
    real: &Path,
    history: History,
) -> Result<(), String> {
    let digest = original_digest(real)?;
    for other in folders_of_row(root, row, real, history) {
        if other != folder
            && let Some(mut note) = read_row_note(&other)
            && note.confirmed_for.contains(&digest)
        {
            note.confirmed_for.retain(|confirmed| *confirmed != digest);
            write_row_note(&other, &note)?;
        }
    }
    if key_of(folder) == Some(&digest[..KEY_LENGTH]) {
        return Ok(());
    }
    let disk = single_disk(folder)
        .ok_or_else(|| format!("{} no longer holds one disk", folder.display()))?;
    note_row(folder, row, real, None, &disk, "")?;
    let mut note = read_row_note(folder).ok_or("the choice could not be recorded")?;
    if !note.confirmed_for.contains(&digest) {
        note.confirmed_for.push(digest);
        write_row_note(folder, &note)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "game_working_copy_rows_tests.rs"]
mod tests;
