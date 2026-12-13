//! Which files the arcade folders hold: names and sizes of loose files, and
//! the directories of ZIPs (with CRC32). No file content is read.
//!
//! A disposable file in the cache. Each set folder or ZIP is listed again
//! only when its own size or times changed, and a folder that could not be
//! read keeps what was known about it. An entry is a hint: whoever uses it
//! looks at the file itself.

use std::collections::HashSet;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use rusqlite::{Connection, params};

use super::search::{is_zip, zip_members};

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
    if !index.is_file() {
        return Vec::new();
    }
    let Some(connection) = open(index) else {
        return Vec::new();
    };
    let Ok(size) = i64::try_from(size) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut ask = |sql: &str, values: &[&dyn rusqlite::ToSql], loose: bool| {
        let Ok(mut statement) = connection.prepare(sql) else {
            return;
        };
        let rows = statement.query_map(values, |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, String>(1)?))
        });
        for (container, file) in rows.into_iter().flatten().flatten() {
            let mut path = PathBuf::from(std::ffi::OsString::from_vec(container));
            if loose {
                path.push(file);
            }
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    };
    if let Some(crc32) = crc32 {
        ask(
            "SELECT c.path, f.name FROM files f JOIN containers c ON c.id = f.container
             WHERE f.crc32 = ?1 AND f.size = ?2 LIMIT ?3",
            &[&crc32, &size, &CANDIDATES],
            false,
        );
    }
    for same_name in [true, false] {
        ask(
            "SELECT c.path, f.name FROM files f JOIN containers c ON c.id = f.container
             WHERE f.crc32 IS NULL AND f.size = ?1 AND (f.name = ?2) = ?3 LIMIT ?4",
            &[&size, &name, &same_name, &CANDIDATES],
            true,
        );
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
/// time (one listing per set); afterwards one look per set. Folders on
/// network or archive-mounted storage are left out. `true` when it finished.
pub fn refresh(folder: &Path, roots: &[PathBuf], stop: &AtomicBool) -> bool {
    let index = file(folder);
    let Some(mut connection) = open(&index) else {
        return false;
    };
    let storage = crate::repair::duplicate_storage::StorageMap::load();
    for root in roots {
        if is_fresh(&index, std::slice::from_ref(root)) {
            continue;
        }
        // The mount table first: a drive that hangs is not touched.
        if !super::search::may_hang(&storage, root)
            && !crate::identity_source::hashing::is_remote(root)
            && refresh_root(&mut connection, root, stop).is_none()
        {
            return false;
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

fn refresh_root(connection: &mut Connection, root: &Path, stop: &AtomicBool) -> Option<()> {
    // A folder that is away keeps what was known about it.
    let Ok(entries) = std::fs::read_dir(root) else {
        return Some(());
    };
    let root_bytes = root.as_os_str().as_bytes();
    let mut present: HashSet<Vec<u8>> = HashSet::new();
    let mut whole = true;
    let mut transaction = connection.transaction().ok()?;
    let mut changed = 0usize;
    for entry in entries {
        if stop.load(Ordering::Relaxed) {
            let _ = transaction.commit();
            return None;
        }
        let Ok(entry) = entry else {
            whole = false;
            continue;
        };
        let path = entry.path();
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_dir() && !(meta.is_file() && is_zip(&path)) {
            continue;
        }
        let bytes = path.as_os_str().as_bytes().to_vec();
        let stamp = stamp(&meta);
        let known: Option<(i64, String)> = transaction
            .query_row(
                "SELECT id, stamp FROM containers WHERE path = ?1",
                [&bytes],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .ok();
        present.insert(bytes.clone());
        if known.as_ref().is_some_and(|(_, then)| *then == stamp) {
            continue;
        }
        let listed = if meta.is_dir() {
            loose_files(&path)
        } else {
            // A damaged ZIP is remembered as empty until it changes.
            Some(
                zip_members(&path)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(name, size, crc)| (name, size, Some(crc)))
                    .collect(),
            )
        };
        let Some(files) = listed else { continue };
        let id = match known {
            Some((id, _)) => {
                transaction
                    .execute("DELETE FROM files WHERE container = ?1", [id])
                    .ok()?;
                transaction
                    .execute(
                        "UPDATE containers SET stamp = ?2, root = ?3 WHERE id = ?1",
                        params![id, stamp, root_bytes],
                    )
                    .ok()?;
                id
            }
            None => {
                transaction
                    .execute(
                        "INSERT INTO containers (root, path, stamp) VALUES (?1, ?2, ?3)",
                        params![root_bytes, bytes, stamp],
                    )
                    .ok()?;
                transaction.last_insert_rowid()
            }
        };
        for (name, size, crc) in files {
            transaction
                .execute(
                    "INSERT INTO files (container, name, size, crc32) VALUES (?1, ?2, ?3, ?4)",
                    params![id, name, i64::try_from(size).ok()?, crc],
                )
                .ok()?;
        }
        changed += 1;
        if changed.is_multiple_of(500) {
            transaction.commit().ok()?;
            transaction = connection.transaction().ok()?;
        }
    }
    if whole {
        let gone: Vec<i64> = {
            let mut statement = transaction
                .prepare("SELECT id, path FROM containers WHERE root = ?1")
                .ok()?;
            statement
                .query_map([root_bytes], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
                })
                .ok()?
                .flatten()
                .filter(|(_, path)| !present.contains(path))
                .map(|(id, _)| id)
                .collect()
        };
        for id in gone {
            transaction
                .execute("DELETE FROM files WHERE container = ?1", [id])
                .ok()?;
            transaction
                .execute("DELETE FROM containers WHERE id = ?1", [id])
                .ok()?;
        }
    }
    transaction.commit().ok()
}

fn loose_files(folder: &Path) -> Option<Vec<(String, u64, Option<String>)>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(folder).ok()? {
        let entry = entry.ok()?;
        let Ok(meta) = std::fs::metadata(entry.path()) else {
            continue;
        };
        if let Ok(name) = entry.file_name().into_string()
            && meta.is_file()
        {
            files.push((name, meta.len(), None));
        }
    }
    Some(files)
}

#[cfg(test)]
pub(super) fn forget_fresh(index: &Path) {
    FRESH.lock().unwrap().retain(|(i, _)| i != index);
}
