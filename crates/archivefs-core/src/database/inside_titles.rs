//! Titles read from inside a game's own file (a WHDLoad install in an Amiga
//! hard-disk image or `.lha` archive names its game, publisher and install version).
//!
//! Owner, 2027-01-01: "distinguish internally identified game titles from
//! exact catalogue-verified releases"; "Do not require whole-image DAT
//! verification simply to recognise a game whose internal metadata
//! establishes its title." Kept apart from verification: nothing here is read
//! by a check, and a row never makes a game verified, renames a file or
//! merges two files.
//!
//! Kept in a small file of its own beside the library
//! ([`inside_titles_path`]), never in the library: adding found games and
//! the Undo of that compare the library's whole schema with the reviewed one
//! and refuse anything they do not know, in this version and in every
//! earlier one (the same finding and the same method as the name decisions).
//! So an older EmuWiz uses the same library exactly as before and never sees
//! this file. The file is made by the first save; while it is not there
//! every reader says "no titles", never an error.
//!
//! A row is for a game by its number in the library and stands only while
//! that game's file has the size and modification time the title was read
//! at. So a title follows a game that another EmuWiz version renamed or
//! moved (same number, same file), and is never given for another file: a
//! number that now means a different file, or a file that changed, has no
//! title until it is read again.
//!
//! The files are read after a scan has saved the library, from the library's
//! own list, never while it is being written to: looking inside a few
//! thousand images on a slow drive takes many minutes
//! ([`read_inside_titles`]). "No title inside" and "could not be read" are
//! kept apart (table `inside_looks`); only the first is an answer.

use super::*;
use crate::ingestion::{InsideRead, InsideTitle, InsideTitleSource};

/// One saved title, with the game it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedInsideTitle {
    pub archive_id: i64,
    pub path: PathBuf,
    pub inside: InsideTitle,
    pub read_at: String,
}

impl SavedInsideTitle {
    /// Whether the title still stands: it was read from the file as it is
    /// now (same size and modification time). A changed file is read again
    /// by the next scan; until then its old title says nothing.
    pub fn stands_for(&self, size_bytes: Option<i64>, modified_unix: Option<i64>) -> bool {
        match (size_bytes, modified_unix) {
            (Some(size), Some(modified)) => self.inside.file_key == format!("{size}:{modified}"),
            _ => false,
        }
    }
}

/// Raised when the reader learns to take more files, so that files it found
/// no title in are looked at once more. Saved titles are kept.
const READER: i64 = 2;

/// A file's size and modification time as the library holds them.
type SizeAndTime = (Option<i64>, Option<i64>);

const CREATE: &str = "CREATE TABLE IF NOT EXISTS archive_inside_titles (
    archive_id      INTEGER PRIMARY KEY,
    archive_path    BLOB NOT NULL,
    file_key        TEXT NOT NULL,
    title           TEXT NOT NULL,
    publisher       TEXT,
    install_version TEXT,
    source          TEXT NOT NULL,
    cd32            INTEGER NOT NULL DEFAULT 0,
    slave_sha1      TEXT,
    read_at         TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS inside_looks (
    archive_id      INTEGER PRIMARY KEY,
    file_key        TEXT NOT NULL,
    looked_through  INTEGER NOT NULL,
    detail          TEXT NOT NULL,
    reader          INTEGER NOT NULL,
    looked_at       TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS belongs_to (
    id      INTEGER PRIMARY KEY CHECK (id = 1),
    library BLOB NOT NULL
)";

const COLUMNS: &str = "archive_id, archive_path, file_key, title, publisher, install_version, \
                       source, cd32, slave_sha1, read_at";

/// Where the titles read from inside the files of the library at `library`
/// are kept: a small file of its own beside it.
pub fn inside_titles_path(library: &Path) -> PathBuf {
    let mut name = library.as_os_str().to_os_string();
    name.push(".inside-titles");
    PathBuf::from(name)
}

/// The file of titles for reading; `None` while nothing was ever saved.
fn for_reading(library: &Path) -> rusqlite::Result<Option<Connection>> {
    let path = inside_titles_path(library);
    if !path.exists() {
        return Ok(None);
    }
    let connection = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_secs(5))?;
    let made: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema \
         WHERE type = 'table' AND name = 'inside_looks')",
        [],
        |row| row.get(0),
    )?;
    Ok(made.then_some(connection))
}

/// The file of titles for writing, made when it is not there, and marked
/// with the library it belongs to.
fn for_writing(library: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open(inside_titles_path(library))?;
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.execute_batch(CREATE)?;
    connection.execute(
        "INSERT INTO belongs_to (id, library) VALUES (1, ?1) \
         ON CONFLICT(id) DO UPDATE SET library = excluded.library",
        params![library.as_os_str().as_bytes()],
    )?;
    Ok(connection)
}

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<SavedInsideTitle>> {
    let path: Vec<u8> = row.get(1)?;
    let source: String = row.get(6)?;
    // A source this build does not know is no row.
    let Some(source) = InsideTitleSource::parse(&source) else {
        return Ok(None);
    };
    Ok(Some(SavedInsideTitle {
        archive_id: row.get(0)?,
        path: PathBuf::from(OsString::from_vec(path)),
        inside: InsideTitle {
            file_key: row.get(2)?,
            title: row.get(3)?,
            publisher: row.get(4)?,
            install_version: row.get(5)?,
            source,
            cd32: row.get::<_, i64>(7)? != 0,
            slave_sha1: row.get(8)?,
        },
        read_at: row.get(9)?,
    }))
}

/// One file of the library still to look inside.
struct ToLookInside {
    archive_id: i64,
    path: PathBuf,
    /// Its size and time as the library has them.
    file_key: String,
}

/// What one run of [`read_inside_titles`] did. What it did not reach is read
/// by the next run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InsideTitlesRun {
    /// Files that gave a title.
    pub titles: u64,
    /// Files looked through that name no one game.
    pub without_title: u64,
    /// Files that could not be read, or not far enough: no answer, tried
    /// again by the next run, after the files never looked at.
    pub unreadable: u64,
    /// Files still without an answer that this run did not get to.
    pub left: u64,
}

/// The Amiga hard-disk images of the library, and its `.lha` archives no
/// catalogue names, whose inside is not known yet: the ones
/// never looked at first, then the ones an earlier run could not read, the
/// longest ago first. A saved answer is used while the file has the size and
/// time it was read at, a title for good and "no title" until a newer
/// [`READER`].
fn files_to_look_inside(library: &Path) -> rusqlite::Result<Vec<ToLookInside>> {
    let mut answered: HashMap<i64, String> = HashMap::new();
    let mut failed: HashMap<i64, (String, String)> = HashMap::new();
    if let Some(saved) = for_reading(library)? {
        let mut statement =
            saved.prepare("SELECT archive_id, file_key FROM archive_inside_titles")?;
        for row in statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))? {
            let (id, key) = row?;
            answered.insert(id, key);
        }
        let mut statement = saved.prepare(
            "SELECT archive_id, file_key, looked_through, reader, looked_at FROM inside_looks",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, bool>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;
        for row in rows {
            let (id, key, looked_through, reader, at) = row?;
            if !looked_through {
                failed.insert(id, (key, at));
            } else if reader >= READER {
                answered.insert(id, key);
            }
        }
    }
    let connection = Connection::open_with_flags(
        library,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_secs(5))?;
    // A catalogue names these already: nothing is read for them.
    let verified: HashSet<i64> = connection
        .prepare(
            "SELECT DISTINCT archive_id FROM library_dat_identities \
             WHERE verification_state = 'verified_single_match' AND revision_marked_stale = 0",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut statement = connection.prepare(
        "SELECT id, absolute_path_cached, size_bytes, modified_time_unix_seconds FROM archives \
         WHERE last_verified_missing_at IS NULL AND size_bytes IS NOT NULL \
         AND modified_time_unix_seconds IS NOT NULL ORDER BY id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, Vec<u8>>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, i64>(3)?,
        ))
    })?;
    let mut never = Vec::new();
    let mut again = Vec::new();
    for row in rows {
        let (archive_id, path, size, modified) = row?;
        let path = PathBuf::from(OsString::from_vec(path));
        let file_key = format!("{size}:{modified}");
        if !crate::ingestion::may_hold_an_install(&path)
            || (crate::ingestion::is_install_archive(&path) && verified.contains(&archive_id))
            || answered.get(&archive_id) == Some(&file_key)
        {
            continue;
        }
        let tried = failed
            .remove(&archive_id)
            .filter(|(key, _)| *key == file_key);
        let file = ToLookInside {
            archive_id,
            path,
            file_key,
        };
        match tried {
            None => never.push(file),
            Some((_, at)) => again.push((at, file)),
        }
    }
    again.sort_by(|a, b| a.0.cmp(&b.0));
    never.extend(again.into_iter().map(|(_, file)| file));
    Ok(never)
}

/// Looks inside the library's Amiga hard-disk images whose inside is not
/// known yet and saves what they say, for at most `time`, until `cancel` is
/// set or `pause` says so. The images are only read and the library is only
/// read; the answers go into the file beside it, a few at a time, so a run
/// that ends early keeps what it has and the next one carries on.
///
/// A file that is not there, is no longer as the library has it, or is on
/// network or mounted storage is passed over without an answer.
pub fn read_inside_titles(
    library: &Path,
    cancel: &AtomicBool,
    pause: &dyn Fn() -> bool,
    time: Duration,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<InsideTitlesRun> {
    const SAVE_EVERY: usize = 20;
    let started = std::time::Instant::now();
    let files = files_to_look_inside(library).map_err(|error| {
        db_error(
            "failed to list the files whose titles are not read yet",
            error,
        )
    })?;
    let total = files.len() as u64;
    let mut run = InsideTitlesRun::default();
    let mut unsaved = Vec::new();
    for (done, file) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) || pause() || started.elapsed() >= time {
            break;
        }
        progress(done as u64, total);
        let as_listed = std::fs::metadata(&file.path)
            .is_ok_and(|now| crate::ingestion::inside_title_file_key(&now) == file.file_key);
        if !as_listed || crate::identity_source::hashing::on_network_or_fuse(&file.path) {
            continue;
        }
        let read = crate::ingestion::read_inside_title(&file.path, cancel);
        // Stopped in the middle of this file: it was not looked at.
        if cancel.load(Ordering::Relaxed) && matches!(read, InsideRead::Unreadable(_)) {
            break;
        }
        match &read {
            InsideRead::Title(_) => run.titles += 1,
            InsideRead::NoTitle(_) => run.without_title += 1,
            InsideRead::Unreadable(_) => run.unreadable += 1,
        }
        unsaved.push((file, read));
        if unsaved.len() >= SAVE_EVERY {
            save(library, &unsaved)?;
            unsaved.clear();
        }
    }
    save(library, &unsaved)?;
    run.left = total - run.titles - run.without_title - run.unreadable;
    Ok(run)
}

/// Saves what looking inside gave, all of it or none. A failed read never
/// touches a saved title.
fn save(library_path: &Path, found: &[(&ToLookInside, InsideRead)]) -> Result<()> {
    if found.is_empty() {
        return Ok(());
    }
    let failed = |error| {
        db_error(
            "failed to save the titles read from inside the files",
            error,
        )
    };
    let mut titles = for_writing(library_path).map_err(failed)?;
    let tx = titles.transaction().map_err(failed)?;
    let now = now_utc_string();
    for (file, read) in found {
        let (id, path) = (file.archive_id, &file.path);
        let (looked_through, detail) = match read {
            InsideRead::Title(_) => (true, None),
            InsideRead::NoTitle(why) => (true, Some(*why)),
            InsideRead::Unreadable(why) => (false, Some(why.as_str())),
        };
        if let Some(detail) = detail {
            tx.execute(
                "INSERT OR REPLACE INTO inside_looks \
                 (archive_id, file_key, looked_through, detail, reader, looked_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, file.file_key, looked_through, detail, READER, now],
            )
            .map_err(failed)?;
        } else {
            tx.execute("DELETE FROM inside_looks WHERE archive_id = ?1", [id])
                .map_err(failed)?;
        }
        let InsideRead::Title(inside) = read else {
            continue;
        };
        tx.execute(
            "INSERT INTO archive_inside_titles \
                 (archive_id, archive_path, file_key, title, publisher, install_version, \
                  source, cd32, slave_sha1, read_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) \
                 ON CONFLICT(archive_id) DO UPDATE SET \
                  archive_path = excluded.archive_path, file_key = excluded.file_key, \
                  title = excluded.title, publisher = excluded.publisher, \
                  install_version = excluded.install_version, source = excluded.source, \
                  cd32 = excluded.cd32, slave_sha1 = excluded.slave_sha1, \
                  read_at = excluded.read_at",
            params![
                id,
                path.as_os_str().as_bytes(),
                inside.file_key,
                inside.title,
                inside.publisher,
                inside.install_version,
                inside.source.as_str(),
                i64::from(inside.cd32),
                inside.slave_sha1,
                now
            ],
        )
        .map_err(failed)?;
    }
    tx.commit().map_err(failed)
}

impl Database {
    /// The games whose file was looked through and names no one game, with
    /// the reason in plain words. A file that could not be read is not among
    /// them: nothing is known about it.
    pub fn without_inside_title(&self) -> Result<HashMap<i64, String>> {
        let failed = |error| db_error("failed to read which files have no title inside", error);
        let Some(saved) = for_reading(self.path()).map_err(failed)? else {
            return Ok(HashMap::new());
        };
        let files = self.files_now().map_err(failed)?;
        let mut statement = saved
            .prepare("SELECT archive_id, file_key, detail FROM inside_looks WHERE looked_through")
            .map_err(failed)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(failed)?;
        let mut all = HashMap::new();
        for row in rows {
            let (id, key, why) = row.map_err(failed)?;
            if let Some((Some(size), Some(modified))) = files.get(&id)
                && key == format!("{size}:{modified}")
            {
                all.insert(id, why);
            }
        }
        Ok(all)
    }

    /// Size and modification time the library holds for each game now.
    fn files_now(&self) -> rusqlite::Result<HashMap<i64, SizeAndTime>> {
        let mut statement = self
            .connection
            .prepare("SELECT id, size_bytes, modified_time_unix_seconds FROM archives")?;
        statement
            .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
            .collect()
    }

    /// The title read from inside one game's file, while it stands for the
    /// file the library has for that game now.
    pub fn inside_title(&self, archive_id: i64) -> Result<Option<SavedInsideTitle>> {
        Ok(self
            .all_inside_titles()?
            .into_iter()
            .find(|saved| saved.archive_id == archive_id))
    }

    /// Every saved title that stands for the file the library has for its
    /// game now (see the module text), in one read of each file.
    pub fn all_inside_titles(&self) -> Result<Vec<SavedInsideTitle>> {
        let failed = |error| {
            db_error(
                "failed to read the titles read from inside the files",
                error,
            )
        };
        let Some(titles) = for_reading(self.path()).map_err(failed)? else {
            return Ok(Vec::new());
        };
        let files = self.files_now().map_err(failed)?;
        let mut statement = titles
            .prepare(&format!("SELECT {COLUMNS} FROM archive_inside_titles"))
            .map_err(failed)?;
        let rows = statement.query_map([], from_row).map_err(failed)?;
        let mut all = Vec::new();
        for row in rows {
            if let Some(saved) = row.map_err(failed)?
                && files
                    .get(&saved.archive_id)
                    .is_some_and(|(size, modified)| saved.stands_for(*size, *modified))
            {
                all.push(saved);
            }
        }
        Ok(all)
    }
}
