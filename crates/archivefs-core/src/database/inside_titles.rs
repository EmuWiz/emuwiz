//! Titles read from inside a game's own file (a WHDLoad install in an Amiga
//! hard-disk image names its game, publisher and install version).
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
//! title until a scan reads it again.

use super::*;
use crate::ingestion::{InsideTitle, InsideTitleSource};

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
         WHERE type = 'table' AND name = 'archive_inside_titles')",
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

/// Saves the titles a scan read. `library` is the scan's own connection
/// (inside its transaction), used only to find each game's number; the
/// titles go into the file beside the library at `library_path`. A title is
/// saved only for a game the library has at exactly that path; a game read
/// again replaces its row. Returns how many rows were written.
pub(crate) fn save_on(
    library: &Connection,
    library_path: &Path,
    found: &[(PathBuf, InsideTitle)],
) -> Result<usize> {
    if found.is_empty() {
        return Ok(0);
    }
    let failed = |error| {
        db_error(
            "failed to save the titles read from inside the files",
            error,
        )
    };
    let mut rows = Vec::new();
    for (path, inside) in found {
        let id: Option<i64> = library
            .query_row(
                "SELECT id FROM archives WHERE absolute_path_cached = ?1",
                params![path.as_os_str().as_bytes()],
                |row| row.get(0),
            )
            .optional()
            .map_err(failed)?;
        if let Some(id) = id {
            rows.push((id, path, inside));
        }
    }
    if rows.is_empty() {
        return Ok(0);
    }
    let mut titles = for_writing(library_path).map_err(failed)?;
    let tx = titles.transaction().map_err(failed)?;
    let now = now_utc_string();
    let mut written = 0;
    for (id, path, inside) in rows {
        written += tx
            .execute(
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
    tx.commit().map_err(failed)?;
    Ok(written)
}

impl Database {
    /// Saves titles read from inside files (see [`save_on`]).
    pub fn save_inside_titles(&mut self, found: &[(PathBuf, InsideTitle)]) -> Result<usize> {
        save_on(&self.connection, self.path(), found)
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
