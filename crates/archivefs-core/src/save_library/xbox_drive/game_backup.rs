//! Backing up one Original Xbox game's saves out of an xemu drive.
//!
//! A copy for safekeeping: every save of one title (`UDATA/<title id>`) and,
//! when the person chooses, the game's own data (`TDATA/<title id>`, which
//! can hold downloaded content and be large). The drive is only read, and
//! only while [`DriveClosed`] proves xemu is closed and nothing has the
//! drive open; a drive opened or changed during the copy is refused, never
//! kept as a backup.
//!
//! Each backup is a folder of its own under `xbox-game-backups/<title id>/`,
//! beside (never inside) the save snapshots, with its own manifest file
//! name, so EmuWiz versions that only know whole-drive backups never list
//! it or offer to put it back. The manifest keeps each file's SHA-256 and
//! the drive's own 64-byte folder entry for every file and folder
//! (attributes and all three timestamps, byte for byte), so a later restore
//! can rebuild them exactly. Every file is read back and checked before the
//! folder is published. Nothing here deletes or replaces an earlier backup.
//!
//! EmuWiz cannot put such a backup back by itself yet.

use super::{
    DIR_ENTRY, Drive, DriveClosed, Entry, Fatx, MAX_META_BYTES, XboxDriveError, is_hex_id,
    meta_value,
};
use crate::save_snapshots::tree_restore::safety::QuiescenceProvider;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The folder, beside the save snapshots, that holds single-game backups.
pub const GAME_BACKUP_FOLDER: &str = "xbox-game-backups";
/// Each backup's manifest. Deliberately not `manifest.json`: the snapshot
/// history reads only that name.
pub const GAME_BACKUP_MANIFEST: &str = "xbox-game-backup.json";
const KIND: &str = "emuwiz-xbox-game-backup";
const FORMAT: u32 = 1;
/// Game data bigger than this is only included when the person says so.
pub const LARGE_TITLE_DATA_BYTES: u64 = 100 * 1024 * 1024;
/// The most one game backup copies in all.
const MAX_GAME_BACKUP_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_GAME_FILES: usize = 16_384;
const MAX_GAME_DEPTH: usize = 8;

/// Where single-game backups are kept, beside `snapshot_root`.
pub fn game_backup_root_beside(snapshot_root: &Path) -> PathBuf {
    snapshot_root.with_file_name(GAME_BACKUP_FOLDER)
}

/// The game's own data folder (`TDATA/<title id>`), measured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleDataSize {
    pub bytes: u64,
    pub files: usize,
    /// Why EmuWiz cannot copy it (more than it copies), if so.
    pub too_large: Option<String>,
    /// Why EmuWiz cannot read it (the folder is damaged), if so. The saves
    /// are still offered on their own.
    pub damaged: Option<String>,
}

impl TitleDataSize {
    /// Big enough that the person decides whether to include it.
    pub fn is_large(&self) -> bool {
        self.bytes > LARGE_TITLE_DATA_BYTES
    }
}

/// What backing up one game would copy, measured before anything is copied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameSizes {
    pub title_id: String,
    pub title_name: Option<String>,
    /// Every save of the game (`UDATA/<title id>`).
    pub saves_bytes: u64,
    pub saves_files: usize,
    /// `None` when the drive has no game data folder for it.
    pub title_data: Option<TitleDataSize>,
}

/// Whether the game's own data folder is in a backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleDataChoice {
    /// The person chose saves only.
    NotIncluded,
    Included,
    /// Asked for, but the drive has none for this game.
    NoneOnDrive,
}

/// One file or folder in a game backup.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameBackupItem {
    /// As on the drive: `UDATA/<title id>/<save id>/<file>`.
    pub path: String,
    pub folder: bool,
    pub size_bytes: u64,
    /// The file's SHA-256 (lower-case hex); `None` for a folder.
    pub sha256: Option<String>,
    /// The drive's own 64-byte folder entry, as hex.
    pub fatx_entry: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameBackupManifest {
    pub kind: String,
    pub format: u32,
    pub title_id: String,
    pub title_name: Option<String>,
    /// The drive file it was copied from, its SHA-256 and size then.
    pub drive: PathBuf,
    pub drive_sha256: String,
    pub drive_size_bytes: u64,
    pub created_unix_seconds: u64,
    pub title_data: TitleDataChoice,
    pub items: Vec<GameBackupItem>,
}

/// A published single-game backup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameBackup {
    pub folder: PathBuf,
    pub manifest: GameBackupManifest,
}

impl GameBackup {
    /// The bytes of every file in it.
    pub fn size_bytes(&self) -> u64 {
        self.manifest.items.iter().map(|i| i.size_bytes).sum()
    }

    /// How many saves (save folders) it holds.
    pub fn save_count(&self) -> usize {
        self.manifest
            .items
            .iter()
            .filter(|i| {
                i.folder && i.path.starts_with("UDATA/") && i.path.matches('/').count() == 2
            })
            .count()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct Item {
    path: String,
    entry: Entry,
}

/// The one entry named `name` in `folder`. Two entries with that name
/// (letter case aside) are damage: EmuWiz never picks one of them.
fn find_one(
    drive: &mut Drive,
    fatx: &Fatx,
    folder: u32,
    name: &str,
    shown: &str,
) -> Result<Option<Entry>, XboxDriveError> {
    let mut found = fatx
        .list(drive, folder)?
        .into_iter()
        .filter(|e| e.name.eq_ignore_ascii_case(name));
    let first = found.next();
    if found.next().is_some() {
        return Err(XboxDriveError::Damaged(format!(
            "the drive lists {shown} twice"
        )));
    }
    Ok(first)
}

/// `UDATA` or `TDATA`'s folder for `title_id`, or `None` when there is none.
fn title_folder(
    drive: &mut Drive,
    fatx: &Fatx,
    area: &str,
    title_id: &str,
) -> Result<Option<Entry>, XboxDriveError> {
    let Some(top) = find_one(drive, fatx, fatx.root_cluster, area, area)? else {
        return Ok(None);
    };
    if !top.directory {
        return Err(XboxDriveError::Damaged(format!("{area} is not a folder")));
    }
    let shown = format!("{area}/{}", title_id.to_ascii_uppercase());
    Ok(find_one(drive, fatx, top.first_cluster, title_id, &shown)?.filter(|e| e.directory))
}

/// Every folder and file under `folder` (itself first), as paths starting
/// with `prefix`. Refused, never cut short, past the limits; `total` counts
/// file bytes across calls.
fn tree(
    drive: &mut Drive,
    fatx: &Fatx,
    folder: &Entry,
    prefix: &str,
    out: &mut Vec<Item>,
    total: &mut u64,
) -> Result<(), XboxDriveError> {
    fn walk(
        drive: &mut Drive,
        fatx: &Fatx,
        cluster: u32,
        prefix: &str,
        depth: usize,
        out: &mut Vec<Item>,
        total: &mut u64,
    ) -> Result<(), XboxDriveError> {
        if depth > MAX_GAME_DEPTH {
            return Err(XboxDriveError::TooLarge(format!(
                "folders nested more than {MAX_GAME_DEPTH} deep"
            )));
        }
        for entry in fatx.list(drive, cluster)? {
            if entry.name.is_empty()
                || entry.name.contains(['/', '\\', '\0'])
                || entry.name == "."
                || entry.name == ".."
            {
                return Err(XboxDriveError::Damaged(
                    "a file name in the game's folder".into(),
                ));
            }
            if out.len() >= MAX_GAME_FILES {
                return Err(XboxDriveError::TooLarge(format!(
                    "more than {MAX_GAME_FILES} files"
                )));
            }
            let path = format!("{prefix}/{}", entry.name);
            if entry.directory {
                let first = entry.first_cluster;
                out.push(Item {
                    path: path.clone(),
                    entry,
                });
                walk(drive, fatx, first, &path, depth + 1, out, total)?;
                continue;
            }
            *total = total.saturating_add(u64::from(entry.size));
            if *total > MAX_GAME_BACKUP_BYTES {
                return Err(XboxDriveError::TooLarge(format!(
                    "more than {} GB",
                    MAX_GAME_BACKUP_BYTES / (1024 * 1024 * 1024)
                )));
            }
            out.push(Item { path, entry });
        }
        Ok(())
    }
    out.push(Item {
        path: prefix.to_string(),
        entry: folder.clone(),
    });
    walk(drive, fatx, folder.first_cluster, prefix, 0, out, total)
}

fn bytes_and_files(items: &[Item]) -> (u64, usize) {
    items
        .iter()
        .filter(|i| !i.entry.directory)
        .fold((0, 0), |(b, n), i| (b + u64::from(i.entry.size), n + 1))
}

fn title_name(
    drive: &mut Drive,
    fatx: &Fatx,
    udata: &Entry,
) -> Result<Option<String>, XboxDriveError> {
    Ok(fatx
        .find(drive, udata.first_cluster, "TitleMeta.xbx")?
        .filter(|e| !e.directory)
        .and_then(|meta| fatx.read_file(drive, &meta, MAX_META_BYTES).ok())
        .and_then(|b| meta_value(&b, "TitleName")))
}

/// What backing up `title_id`'s saves (and, separately, its game data)
/// would copy. Reads only.
pub fn measure_game(image: &Path, title_id: &str) -> Result<GameSizes, XboxDriveError> {
    if !is_hex_id(title_id, 8) {
        return Err(XboxDriveError::NotFound);
    }
    let mut drive = Drive::open(image)?;
    let fatx = Fatx::open(&mut drive)?;
    let udata =
        title_folder(&mut drive, &fatx, "UDATA", title_id)?.ok_or(XboxDriveError::NotFound)?;
    let mut items = Vec::new();
    tree(&mut drive, &fatx, &udata, "UDATA", &mut items, &mut 0)?;
    let (saves_bytes, saves_files) = bytes_and_files(&items);
    // The game's own data never stops its saves from being backed up: too
    // large or damaged, it is left out and the reason is shown.
    let damaged = |error: XboxDriveError| TitleDataSize {
        bytes: 0,
        files: 0,
        too_large: None,
        damaged: Some(error.to_string()),
    };
    let title_data = match title_folder(&mut drive, &fatx, "TDATA", title_id) {
        Ok(None) => None,
        Err(error) => Some(damaged(error)),
        Ok(Some(tdata)) => {
            let mut items = Vec::new();
            Some(
                match tree(&mut drive, &fatx, &tdata, "TDATA", &mut items, &mut 0) {
                    Ok(()) => {
                        let (bytes, files) = bytes_and_files(&items);
                        TitleDataSize {
                            bytes,
                            files,
                            too_large: None,
                            damaged: None,
                        }
                    }
                    Err(XboxDriveError::TooLarge(what)) => {
                        let (bytes, files) = bytes_and_files(&items);
                        TitleDataSize {
                            bytes,
                            files,
                            too_large: Some(what),
                            damaged: None,
                        }
                    }
                    Err(error) => damaged(error),
                },
            )
        }
    };
    Ok(GameSizes {
        title_id: title_id.to_ascii_uppercase(),
        title_name: title_name(&mut drive, &fatx, &udata)?,
        saves_bytes,
        saves_files,
        title_data,
    })
}

/// Fixes the prefix of the paths `tree` made ("UDATA" → "UDATA/<name>").
fn under(items: &mut [Item], area: &str, title: &Entry) {
    for item in items {
        item.path = if item.path == area {
            format!("{area}/{}", title.name)
        } else {
            format!("{area}/{}{}", title.name, &item.path[area.len()..])
        };
    }
}

/// Backs up every save of `title_id` on `drive` (and its game data when
/// `include_title_data`) into a new folder under `root`, only while xemu is
/// closed and nothing has the drive open. The drive is only read.
pub fn backup_game(
    drive: &Path,
    title_id: &str,
    include_title_data: bool,
    root: &Path,
    now_unix_seconds: u64,
    observer: &dyn QuiescenceProvider,
) -> Result<GameBackup, String> {
    backup_game_cancellable(
        drive,
        title_id,
        include_title_data,
        root,
        now_unix_seconds,
        observer,
        &AtomicBool::new(false),
    )
}

/// What a cancelled backup says. Nothing was kept and the drive was only
/// read.
pub const GAME_BACKUP_CANCELLED: &str =
    "Cancelled. No backup was kept, and the drive was not changed.";

/// [`backup_game`], stopped when `cancel` is set: checked between files,
/// within each file's copy and while the drive and the copies are hashed.
/// A cancelled backup keeps nothing.
pub fn backup_game_cancellable(
    drive: &Path,
    title_id: &str,
    include_title_data: bool,
    root: &Path,
    now_unix_seconds: u64,
    observer: &dyn QuiescenceProvider,
    cancel: &AtomicBool,
) -> Result<GameBackup, String> {
    if !is_hex_id(title_id, 8) {
        return Err("That is not an Xbox title ID.".into());
    }
    let held = DriveClosed::prove(observer, drive)?;
    held.guard(|| {
        backup_held(
            drive,
            title_id,
            include_title_data,
            root,
            now_unix_seconds,
            &held,
            cancel,
        )
    })
}

fn cancelled(cancel: &AtomicBool) -> bool {
    cancel.load(Ordering::Relaxed)
}

/// A file's SHA-256 (lower-case hex) and size, read in pieces so `cancel`
/// stops a long read (a raw drive can be many gigabytes).
fn hash_cancellable(path: &Path, cancel: &AtomicBool) -> Result<(String, u64), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut size = 0u64;
    loop {
        if cancelled(cancel) {
            return Err(GAME_BACKUP_CANCELLED.into());
        }
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        size += n as u64;
    }
    Ok((hex(&hash.finalize()), size))
}

/// Writes through to `out`, refusing once `cancel` is set, so a large
/// file's copy stops part way.
struct Cancellable<'a, W> {
    out: W,
    cancel: &'a AtomicBool,
}

impl<W: std::io::Write> std::io::Write for Cancellable<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if cancelled(self.cancel) {
            return Err(std::io::Error::other(GAME_BACKUP_CANCELLED));
        }
        self.out.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Room the backup leaves free on its disk beyond its own files.
const FREE_SPACE_MARGIN_BYTES: u64 = 64 * 1024 * 1024;

/// Refuses a backup of `bytes` into `folder` that the disk cannot hold, or
/// whose free space cannot be read.
fn room_for(folder: &Path, bytes: u64) -> Result<(), String> {
    let needed = bytes.saturating_add(FREE_SPACE_MARGIN_BYTES);
    match super::whole_drive::free_bytes(folder) {
        Some(free) if free >= needed => Ok(()),
        Some(free) => Err(format!(
            "Not enough free space for this backup: it needs {} MB and {} MB is free where EmuWiz keeps backups. Nothing was copied, and the drive was not changed.",
            needed.div_ceil(1024 * 1024),
            free / (1024 * 1024)
        )),
        None => Err("EmuWiz could not read how much free space there is where it keeps backups, so nothing was copied. The drive was not changed.".into()),
    }
}

/// Everything a game backup copies, as listed from the drive: the items,
/// their file bytes, which areas they are in, and the game's name.
struct Listing {
    items: Vec<Item>,
    total: u64,
    areas: Vec<&'static str>,
    title_data: TitleDataChoice,
    name: Option<String>,
}

impl Listing {
    /// Whether two listings name the same files and folders with the same
    /// folder entries (sizes, clusters, attributes and times).
    fn same_as(&self, other: &Listing) -> bool {
        self.title_data == other.title_data
            && self.name == other.name
            && self.items.len() == other.items.len()
            && self
                .items
                .iter()
                .zip(&other.items)
                .all(|(a, b)| a.path == b.path && a.entry.raw == b.entry.raw)
    }
}

fn list_game(
    drive: &mut Drive,
    fatx: &Fatx,
    title_id: &str,
    include_title_data: bool,
) -> Result<Listing, String> {
    let text = |e: XboxDriveError| e.to_string();
    let udata = title_folder(drive, fatx, "UDATA", title_id)
        .map_err(text)?
        .ok_or("This game has no saves on this drive.")?;
    let mut total = 0;
    let mut items = Vec::new();
    tree(drive, fatx, &udata, "UDATA", &mut items, &mut total).map_err(text)?;
    under(&mut items, "UDATA", &udata);
    // A title folder with settings only holds no save to keep.
    if !items.iter().any(|i| {
        i.entry.directory && is_hex_id(&i.entry.name, 12) && i.path.matches('/').count() == 2
    }) {
        return Err("This game has no saves on this drive.".into());
    }
    let mut areas = vec!["UDATA"];
    let title_data = if include_title_data {
        match title_folder(drive, fatx, "TDATA", title_id).map_err(text)? {
            None => TitleDataChoice::NoneOnDrive,
            Some(tdata) => {
                let mut more = Vec::new();
                tree(drive, fatx, &tdata, "TDATA", &mut more, &mut total).map_err(text)?;
                under(&mut more, "TDATA", &tdata);
                items.extend(more);
                areas.push("TDATA");
                TitleDataChoice::Included
            }
        }
    } else {
        TitleDataChoice::NotIncluded
    };
    let name = title_name(drive, fatx, &udata).map_err(text)?;
    Ok(Listing {
        items,
        total,
        areas,
        title_data,
        name,
    })
}

#[cfg(test)]
thread_local! {
    /// Test only: runs on the drive between the first listing and the
    /// first hash, as a program changing the drive then would.
    pub(super) static AFTER_FIRST_LISTING: std::cell::Cell<Option<fn(&Path)>> =
        const { std::cell::Cell::new(None) };
}

fn backup_held(
    image: &Path,
    title_id: &str,
    include_title_data: bool,
    root: &Path,
    now: u64,
    held: &DriveClosed<'_>,
    cancel: &AtomicBool,
) -> Result<GameBackup, String> {
    let text = |e: XboxDriveError| e.to_string();
    // A first look, only to refuse early (no room, nothing to back up)
    // before the drive is read in full.
    let first = {
        let mut drive = Drive::open(image).map_err(text)?;
        let fatx = Fatx::open(&mut drive).map_err(text)?;
        list_game(&mut drive, &fatx, title_id, include_title_data)?
    };
    let title_upper = title_id.to_ascii_uppercase();
    let game_root = root.join(&title_upper);
    std::fs::create_dir_all(&game_root).map_err(|e| e.to_string())?;
    // Before anything is copied: the files, plus their manifest.
    room_for(&game_root, first.total.saturating_add(1024 * 1024))?;
    if cancelled(cancel) {
        return Err(GAME_BACKUP_CANCELLED.into());
    }
    #[cfg(test)]
    if let Some(change) = AFTER_FIRST_LISTING.with(std::cell::Cell::get) {
        change(image);
    }
    let (before_sha, before_size) = hash_cancellable(image, cancel)?;
    // What is copied is listed again after that hash, so the hash after the
    // copy covers the listing too (without a kernel lease, as on a network
    // drive, the hashes are the only protection). A listing that changed
    // meanwhile means the drive changed: refused.
    let mut drive = Drive::open(image).map_err(text)?;
    let fatx = Fatx::open(&mut drive).map_err(text)?;
    let Listing {
        items,
        total,
        areas,
        title_data,
        name,
    } = {
        let again = list_game(&mut drive, &fatx, title_id, include_title_data)?;
        if !again.same_as(&first) {
            return Err("The drive changed while the game's saves were being read (another program may be using it), so nothing was kept. EmuWiz only read the drive. Close xemu and back up again.".into());
        }
        again
    };
    room_for(&game_root, total.saturating_add(1024 * 1024))?;
    let id = format!("{now}-{:09}", nanos());
    let partial = game_root.join(format!(".partial-{id}"));
    let published = game_root.join(&id);
    std::fs::create_dir(&partial).map_err(|e| e.to_string())?;
    let result = (|| -> Result<GameBackupManifest, String> {
        for area in &areas {
            std::fs::create_dir(partial.join(area)).map_err(|e| e.to_string())?;
        }
        let mut recorded = Vec::with_capacity(items.len());
        for item in &items {
            if cancelled(cancel) {
                return Err(GAME_BACKUP_CANCELLED.into());
            }
            let target = partial.join(&item.path);
            if item.entry.directory {
                // Never merged into a folder already made: two entries
                // that name the same folder are damage, not one folder.
                std::fs::create_dir(&target).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        format!(
                            "The drive lists {} twice, so it looks damaged; the copy was not kept. The drive was not changed.",
                            item.path
                        )
                    } else {
                        e.to_string()
                    }
                })?;
                recorded.push(GameBackupItem {
                    path: item.path.clone(),
                    folder: true,
                    size_bytes: 0,
                    sha256: None,
                    fatx_entry: hex(&item.entry.raw),
                });
                continue;
            }
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        format!(
                            "The drive lists {} twice, so it looks damaged; the copy was not kept. The drive was not changed.",
                            item.path
                        )
                    } else {
                        e.to_string()
                    }
                })?;
            let mut out = Cancellable { out: file, cancel };
            let sha = fatx
                .copy_file(&mut drive, &item.entry, &mut out)
                .map_err(|e| {
                    if cancelled(cancel) {
                        GAME_BACKUP_CANCELLED.to_string()
                    } else {
                        text(e)
                    }
                })?;
            out.out.sync_all().map_err(|e| e.to_string())?;
            recorded.push(GameBackupItem {
                path: item.path.clone(),
                folder: false,
                size_bytes: u64::from(item.entry.size),
                sha256: Some(hex(&sha)),
                fatx_entry: hex(&item.entry.raw),
            });
        }
        // The copy is only a backup if nothing touched the drive meanwhile.
        if !held.still_closed() {
            return Err("xemu or another program opened the drive while the game's saves were being copied, so the copy was not kept. Close it and back up again.".to_string());
        }
        let (after_sha, after_size) = hash_cancellable(image, cancel)?;
        if (after_sha.as_str(), after_size) != (before_sha.as_str(), before_size) {
            return Err("The drive changed while the game's saves were being copied, so the copy was not kept. Close xemu and back up again.".to_string());
        }
        // Read every file back before the backup counts.
        for item in recorded.iter().filter(|i| !i.folder) {
            let file = partial.join(&item.path);
            let (back, size) = hash_cancellable(&file, cancel)?;
            if Some(back) != item.sha256 || size != item.size_bytes {
                return Err(format!(
                    "{} did not read back as it was copied, so the copy was not kept.",
                    item.path
                ));
            }
        }
        if cancelled(cancel) {
            return Err(GAME_BACKUP_CANCELLED.into());
        }
        let manifest = GameBackupManifest {
            kind: KIND.into(),
            format: FORMAT,
            title_id: title_upper.clone(),
            title_name: name.clone(),
            drive: image.to_path_buf(),
            drive_sha256: before_sha.clone(),
            drive_size_bytes: before_size,
            created_unix_seconds: now,
            title_data,
            items: recorded,
        };
        let bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(partial.join(GAME_BACKUP_MANIFEST))
            .map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut file, &bytes).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        if std::fs::symlink_metadata(&published).is_ok() {
            return Err(
                "A backup with the same name is already there; it was left as it is.".into(),
            );
        }
        std::fs::rename(&partial, &published).map_err(|e| e.to_string())?;
        if let Ok(dir) = std::fs::File::open(&game_root) {
            let _ = dir.sync_all();
        }
        Ok(manifest)
    })();
    match result {
        Ok(manifest) => Ok(GameBackup {
            folder: published,
            manifest,
        }),
        Err(why) => {
            // Only the unfinished folder this call made, never a backup.
            let _ = std::fs::remove_dir_all(&partial);
            Err(why)
        }
    }
}

fn nanos() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos())
}

/// The single-game backups of `title_id` under `root`, newest first.
/// Unfinished folders, links and anything without a valid manifest for this
/// title are skipped.
pub fn game_backups(root: &Path, title_id: &str) -> Vec<GameBackup> {
    if !is_hex_id(title_id, 8) {
        return Vec::new();
    }
    let title_upper = title_id.to_ascii_uppercase();
    let Ok(entries) = std::fs::read_dir(root.join(&title_upper)) else {
        return Vec::new();
    };
    let mut found: Vec<GameBackup> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| !n.to_string_lossy().starts_with('.'))
                && std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
        })
        .filter_map(|folder| {
            let bytes = std::fs::read(folder.join(GAME_BACKUP_MANIFEST)).ok()?;
            let manifest: GameBackupManifest = serde_json::from_slice(&bytes).ok()?;
            (manifest.kind == KIND
                && manifest.format == FORMAT
                && manifest.title_id == title_upper
                && manifest
                    .items
                    .iter()
                    .all(|i| i.fatx_entry.len() == DIR_ENTRY * 2))
            .then_some(GameBackup { folder, manifest })
        })
        .collect();
    found.sort_by(|a, b| {
        b.manifest
            .created_unix_seconds
            .cmp(&a.manifest.created_unix_seconds)
            .then_with(|| b.folder.cmp(&a.folder))
    });
    found
}
