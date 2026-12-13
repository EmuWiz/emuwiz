//! Which files the arcade folders hold: names and sizes of loose files, and
//! the directories of ZIPs (with CRC32). No file content is read.
//!
//! A disposable file in the cache. Each set folder or ZIP is listed again
//! only when its own size or times changed, and a folder that could not be
//! read keeps what was known about it. An entry is a hint: whoever uses it
//! looks at the file itself.
//!
//! Only disks of this computer are listed. A mount or link inside an arcade
//! folder that leads anywhere else is not touched, only noted.

use std::collections::{HashMap, HashSet};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::{Connection, params};

use super::places::LocalDisks;
use super::search::{is_zip, zip_members};
use crate::repair::duplicate_storage::StorageMap;

/// Roots brought up to date since EmuWiz was started.
static FRESH: Mutex<Vec<(PathBuf, PathBuf)>> = Mutex::new(Vec::new());
const CANDIDATES: i64 = 200;

pub(super) fn file(folder: &Path) -> PathBuf {
    folder.join("rom-index.sqlite3")
}

fn open(file: &Path) -> Option<Connection> {
    let connection = Connection::open(file).ok()?;
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .ok()?;
    connection
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS containers (
                 id INTEGER PRIMARY KEY, root BLOB NOT NULL, path BLOB NOT NULL UNIQUE,
                 stamp TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS files (
                 container INTEGER NOT NULL, name TEXT NOT NULL, size INTEGER NOT NULL, crc32 TEXT);
             CREATE TABLE IF NOT EXISTS unsearched (
                 path BLOB PRIMARY KEY, root BLOB NOT NULL);
             CREATE INDEX IF NOT EXISTS files_crc ON files(crc32, size);
             CREATE INDEX IF NOT EXISTS files_size ON files(size, name);
             CREATE INDEX IF NOT EXISTS files_container ON files(container);",
        )
        .ok()?;
    Some(connection)
}

pub(super) fn is_fresh(index: &Path, roots: &[PathBuf]) -> bool {
    let fresh = FRESH.lock().unwrap_or_else(|held| held.into_inner());
    roots
        .iter()
        .all(|root| fresh.iter().any(|(i, r)| i == index && r == root))
}

/// Files that may hold this content: ZIPs with a member of this CRC32 and
/// size, then loose files of this name and size, then of this size.
pub(super) fn candidates(index: &Path, name: &str, size: u64, crc32: Option<&str>) -> Vec<PathBuf> {
    let Ok(size) = i64::try_from(size) else {
        return Vec::new();
    };
    let mut asked: Vec<(&str, Vec<&dyn rusqlite::ToSql>, bool)> = Vec::new();
    if let Some(crc32) = &crc32 {
        asked.push((
            "SELECT c.path, f.name FROM files f JOIN containers c ON c.id = f.container
             WHERE f.crc32 = ?1 AND f.size = ?2 LIMIT ?3",
            vec![crc32, &size, &CANDIDATES],
            false,
        ));
    }
    for same_name in [&true, &false] {
        asked.push((
            "SELECT c.path, f.name FROM files f JOIN containers c ON c.id = f.container
             WHERE f.crc32 IS NULL AND f.size = ?1 AND (f.name = ?2) = ?3 LIMIT ?4",
            vec![&size, &name, same_name, &CANDIDATES],
            true,
        ));
    }
    ask(index, &asked)
}

/// Disk images, the one of this name first. MAME gives no size for them; the
/// header of each says which one it is.
pub(super) fn disk_candidates(index: &Path, name: &str) -> Vec<PathBuf> {
    let file = format!("{name}.chd");
    ask(
        index,
        &[(
            "SELECT c.path, f.name FROM files f JOIN containers c ON c.id = f.container
             WHERE f.crc32 IS NULL AND f.name LIKE '%.chd'
             ORDER BY f.name = ?1 COLLATE NOCASE DESC, c.path LIMIT ?2",
            vec![&file, &CANDIDATES],
            true,
        )],
    )
}

/// Folders the last listing left alone because they are not on a local disk.
pub(super) fn not_searched(index: &Path) -> Vec<PathBuf> {
    ask(
        index,
        &[(
            "SELECT path, '' FROM unsearched ORDER BY path",
            Vec::new(),
            false,
        )],
    )
}

/// The paths these queries give, each once; `true` adds the file's name.
fn ask(index: &Path, asked: &[(&str, Vec<&dyn rusqlite::ToSql>, bool)]) -> Vec<PathBuf> {
    if !index.is_file() {
        return Vec::new();
    }
    let Some(connection) = open(index) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for (sql, values, loose) in asked {
        let Ok(mut statement) = connection.prepare(sql) else {
            continue;
        };
        let rows = statement.query_map(values.as_slice(), |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
        });
        for (container, file) in rows.into_iter().flatten().flatten() {
            let mut path = PathBuf::from(std::ffi::OsString::from_vec(container));
            if *loose {
                path.push(file);
            }
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
}

/// One file the index knows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Held {
    pub(super) name: String,
    pub(super) size: u64,
    pub(super) crc32: Option<String>,
    pub(super) zipped: bool,
}

/// Everything known about these folders, by set folder or ZIP.
pub(super) fn held(
    folder: &Path,
    roots: &[PathBuf],
) -> std::collections::HashMap<PathBuf, (String, Vec<Held>)> {
    let mut held = std::collections::HashMap::<PathBuf, (String, Vec<Held>)>::new();
    let Some(connection) = open(&file(folder)) else {
        return held;
    };
    for root in roots {
        let Ok(mut statement) = connection.prepare(
            "SELECT c.path, f.name, f.size, f.crc32, c.stamp FROM files f
             JOIN containers c ON c.id = f.container WHERE c.root = ?1",
        ) else {
            continue;
        };
        let rows = statement.query_map([root.as_os_str().as_bytes()], |row| {
            Ok((
                row.get::<_, Vec<u8>>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
            ))
        });
        for (path, name, size, crc32, stamp) in rows.into_iter().flatten().flatten() {
            held.entry(PathBuf::from(std::ffi::OsString::from_vec(path)))
                .or_insert_with(|| (stamp, Vec::new()))
                .1
                .push(Held {
                    name,
                    size: size.unsigned_abs(),
                    zipped: crc32.is_some(),
                    crc32,
                });
        }
    }
    held
}

fn stamp(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!(
        "{}:{}.{}:{}.{}",
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec()
    )
}

/// Brings the index up to date for the folders MAME searches. Slow the first
/// time (one listing per set); afterwards one look per set. `true` when it
/// finished.
pub fn refresh(folder: &Path, roots: &[PathBuf], stop: &AtomicBool) -> bool {
    let storage = StorageMap::load();
    refresh_on(&storage, folder, roots, stop, Look::Once, &mut |_, _| ())
}

/// How thoroughly folders that were listed before are looked at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Look {
    /// Not again in this session; afterwards only what changed by its date.
    Once,
    /// Now, and every loose file too: one overwritten in place leaves the
    /// date of its folder as it was.
    Again,
}

pub(super) fn refresh_on(
    storage: &StorageMap,
    folder: &Path,
    roots: &[PathBuf],
    stop: &AtomicBool,
    how: Look,
    tell: &mut dyn FnMut(usize, usize),
) -> bool {
    let index = file(folder);
    let Some(mut connection) = open(&index) else {
        return false;
    };
    let disks = LocalDisks::of(storage);
    for root in roots {
        let fresh = is_fresh(&index, std::slice::from_ref(root));
        if fresh && how == Look::Once {
            continue;
        }
        if refresh_root(&mut connection, &disks, root, (stop, how), tell).is_none() {
            return false;
        }
        if fresh {
            continue;
        }
        FRESH
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .push((index.clone(), root.clone()));
    }
    true
}

/// Every folder the library keeps arcade sets in, on whatever drive.
pub fn arcade_folders(library: &Path) -> Vec<PathBuf> {
    let rows = crate::Database::open_read_only(library)
        .and_then(|database| database.collection_record_rows())
        .unwrap_or_default();
    let folders: std::collections::BTreeSet<PathBuf> = rows
        .into_iter()
        .filter(|row| row.last_verified_missing_at.is_none())
        .filter(|row| {
            row.platform
                .as_deref()
                .is_some_and(|platform| platform.eq_ignore_ascii_case("arcade"))
        })
        .filter_map(|row| Some(row.absolute_path.parent()?.to_path_buf()))
        .collect();
    folders.into_iter().collect()
}

type Files = Vec<(String, u64, Option<String>)>;

/// One set folder or ZIP as it was listed.
struct Listed {
    path: Vec<u8>,
    stamp: String,
    files: Files,
}

/// What one entry of an arcade folder turned out to be.
enum Seen {
    /// A mount or link that leads off this computer's disks.
    Elsewhere,
    /// Nothing new: unchanged, or not readable now.
    Kept,
    New(String, Files),
}

/// How many sets are listed at the same time, and before they are written.
const READERS: usize = 8;
const STEP: usize = 400;

/// Entries in the order they lie on the disk. A hard disk answers many times
/// faster this way than in the order a folder gives its names.
fn in_disk_order(entries: &mut [std::fs::DirEntry]) {
    use std::os::unix::fs::DirEntryExt;
    entries.sort_unstable_by_key(DirEntryExt::ino);
}

fn look(
    disks: &LocalDisks<'_>,
    (root, real_root): (&Path, &Path),
    entry: &std::fs::DirEntry,
    known: &HashMap<Vec<u8>, (i64, String)>,
    how: Look,
) -> Option<(Vec<u8>, Seen)> {
    let path = root.join(entry.file_name());
    let bytes = path.as_os_str().as_bytes().to_vec();
    let Some(place) = disks.entry(real_root, &entry.file_name(), || entry.file_type()) else {
        return disks.leads_away(&path).then_some((bytes, Seen::Elsewhere));
    };
    let meta = std::fs::metadata(&place).ok()?;
    if !meta.is_dir() && !(meta.is_file() && is_zip(&path)) {
        return None;
    }
    let mut stamp = stamp(&meta);
    let same = known
        .get(&bytes)
        .is_some_and(|(_, then)| then.split('|').next() == Some(&stamp));
    if same && !(meta.is_dir() && how == Look::Again) {
        return Some((bytes, Seen::Kept));
    }
    let files = if meta.is_dir() {
        let Some((files, newest)) = loose_files(disks, &place) else {
            return Some((bytes, Seen::Kept));
        };
        stamp = format!("{stamp}|{}.{}", newest.0, newest.1);
        files
    } else {
        // A damaged ZIP is remembered as empty until it changes.
        zip_members(&place)
            .unwrap_or_default()
            .into_iter()
            .map(|(name, size, crc)| (name, size, Some(crc)))
            .collect()
    };
    Some((bytes, Seen::New(stamp, files)))
}

/// Lists first and writes in short steps: a disk that is slow to answer does
/// not keep others from the index.
fn refresh_root(
    connection: &mut Connection,
    disks: &LocalDisks<'_>,
    root: &Path,
    (stop, how): (&AtomicBool, Look),
    tell: &mut dyn FnMut(usize, usize),
) -> Option<()> {
    let root_bytes = root.as_os_str().as_bytes();
    let Some(real_root) = disks.place(root) else {
        // Elsewhere, or away: what was known about it is kept.
        let elsewhere = disks.leads_away(root);
        return note_unsearched(connection, root_bytes, elsewhere.then_some(root_bytes));
    };
    let Ok(found) = std::fs::read_dir(&real_root) else {
        return Some(());
    };
    let known = known(connection, root_bytes)?;
    let mut whole = true;
    let mut entries: Vec<_> = found
        .filter_map(|entry| entry.inspect_err(|_| whole = false).ok())
        .collect();
    in_disk_order(&mut entries);
    let mut present: HashSet<Vec<u8>> = HashSet::new();
    let mut unsearched: Vec<Vec<u8>> = Vec::new();
    let places = (root, real_root.as_path());
    for (step, part) in entries.chunks(STEP).enumerate() {
        tell(step * STEP, entries.len());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let read = || {
            let mut seen = Vec::new();
            while !stop.load(Ordering::Relaxed)
                && let Some(entry) = part.get(next.fetch_add(1, Ordering::Relaxed))
            {
                seen.extend(look(disks, places, entry, &known, how));
            }
            seen
        };
        let seen: Vec<_> = std::thread::scope(|scope| {
            let readers: Vec<_> = (0..READERS).map(|_| scope.spawn(read)).collect();
            readers
                .into_iter()
                .map(std::thread::ScopedJoinHandle::join)
                .collect::<Result<Vec<_>, _>>()
        })
        .ok()?;
        let mut listed = Vec::new();
        for (path, seen) in seen.into_iter().flatten() {
            match seen {
                Seen::Elsewhere => unsearched.push(path.clone()),
                Seen::Kept => {}
                Seen::New(stamp, files) => listed.push(Listed {
                    path: path.clone(),
                    stamp,
                    files,
                }),
            }
            present.insert(path);
        }
        store(connection, root_bytes, &listed, &[])?;
        if stop.load(Ordering::Relaxed) {
            return None;
        }
    }
    let gone: Vec<i64> = known
        .iter()
        .filter(|(path, _)| whole && !present.contains(*path))
        .map(|(_, (id, _))| *id)
        .collect();
    store(connection, root_bytes, &[], &gone)?;
    note_unsearched(connection, root_bytes, unsearched.iter().map(Vec::as_slice))
}

/// The sets listed under this root before, with their stamps.
fn known(connection: &Connection, root: &[u8]) -> Option<HashMap<Vec<u8>, (i64, String)>> {
    let mut statement = connection
        .prepare("SELECT path, id, stamp FROM containers WHERE root = ?1")
        .ok()?;
    let rows = statement
        .query_map([root], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))
        .ok()?;
    rows.collect::<Result<_, _>>().ok()
}

fn store(connection: &mut Connection, root: &[u8], listed: &[Listed], gone: &[i64]) -> Option<()> {
    let transaction = connection.transaction().ok()?;
    for set in listed {
        let id: i64 = transaction
            .query_row(
                "INSERT INTO containers (root, path, stamp) VALUES (?1, ?2, ?3)
                 ON CONFLICT(path) DO UPDATE SET root = ?1, stamp = ?3 RETURNING id",
                params![root, set.path, set.stamp],
                |row| row.get(0),
            )
            .ok()?;
        transaction
            .execute("DELETE FROM files WHERE container = ?1", [id])
            .ok()?;
        for (name, size, crc) in &set.files {
            transaction
                .execute(
                    "INSERT INTO files (container, name, size, crc32) VALUES (?1, ?2, ?3, ?4)",
                    params![id, name, i64::try_from(*size).ok()?, crc],
                )
                .ok()?;
        }
    }
    for id in gone {
        transaction
            .execute("DELETE FROM files WHERE container = ?1", [id])
            .ok()?;
        transaction
            .execute("DELETE FROM containers WHERE id = ?1", [id])
            .ok()?;
    }
    transaction.commit().ok()
}

fn note_unsearched<'a>(
    connection: &mut Connection,
    root: &[u8],
    paths: impl IntoIterator<Item = &'a [u8]>,
) -> Option<()> {
    let transaction = connection.transaction().ok()?;
    transaction
        .execute("DELETE FROM unsearched WHERE root = ?1", [root])
        .ok()?;
    for path in paths {
        transaction
            .execute(
                "INSERT OR REPLACE INTO unsearched (path, root) VALUES (?1, ?2)",
                params![path, root],
            )
            .ok()?;
    }
    transaction.commit().ok()
}

/// The files of a set's folder on a local disk. Those a link or mount takes
/// elsewhere are left out.
/// The files of a set folder, and when the last of them changed.
fn loose_files(disks: &LocalDisks<'_>, folder: &Path) -> Option<(Files, (i64, i64))> {
    use std::os::unix::fs::MetadataExt;
    let mut files = Vec::new();
    let mut newest = (0, 0);
    let mut entries = std::fs::read_dir(folder)
        .ok()?
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    in_disk_order(&mut entries);
    for entry in entries {
        let name = entry.file_name();
        let Some(place) = disks.entry(folder, &name, || entry.file_type()) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(place) else {
            continue;
        };
        if let Ok(name) = name.into_string()
            && meta.is_file()
        {
            files.push((name, meta.len(), None));
            newest = newest.max((meta.ctime(), meta.ctime_nsec()));
        }
    }
    Some((files, newest))
}

#[cfg(test)]
pub(super) fn forget_fresh(index: &Path) {
    FRESH.lock().unwrap().retain(|(i, _)| i != index);
}
