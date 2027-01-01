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
//! The table is made when the first title is saved, not by a schema step: a
//! library an older EmuWiz opens stays one it can open, and a library that
//! never had a title read has no table. Every reader treats a missing table
//! as "no titles".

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
)";

const COLUMNS: &str = "archive_id, archive_path, file_key, title, publisher, install_version, \
                       source, cd32, slave_sha1, read_at";

/// A missing table is no titles, never an error.
fn no_table(error: &rusqlite::Error) -> bool {
    error.to_string().contains("no such table")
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

/// Saves the titles a scan read, on the scan's own connection (inside its
/// transaction). A title is saved only for a game that is in the library at
/// exactly that path; a game read again replaces its row. Returns how many
/// rows were written.
pub(crate) fn save_on(
    connection: &rusqlite::Connection,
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
    connection.execute_batch(CREATE).map_err(failed)?;
    let now = now_utc_string();
    let mut written = 0;
    for (path, inside) in found {
        written += connection
            .execute(
                "INSERT INTO archive_inside_titles \
                 (archive_id, archive_path, file_key, title, publisher, install_version, \
                  source, cd32, slave_sha1, read_at) \
                 SELECT a.id, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9 FROM archives a \
                 WHERE a.absolute_path_cached = ?1 \
                 ON CONFLICT(archive_id) DO UPDATE SET \
                  archive_path = excluded.archive_path, file_key = excluded.file_key, \
                  title = excluded.title, publisher = excluded.publisher, \
                  install_version = excluded.install_version, source = excluded.source, \
                  cd32 = excluded.cd32, slave_sha1 = excluded.slave_sha1, \
                  read_at = excluded.read_at",
                params![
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
    Ok(written)
}

impl Database {
    /// Saves titles read from inside files (see [`save_on`]).
    pub fn save_inside_titles(&mut self, found: &[(PathBuf, InsideTitle)]) -> Result<usize> {
        save_on(&self.connection, found)
    }

    /// The title read from inside one game's file, while the row is for the
    /// path the game has now. Whether it still stands for the file is
    /// [`SavedInsideTitle::stands_for`].
    pub fn inside_title(&self, archive_id: i64) -> Result<Option<SavedInsideTitle>> {
        let read = self
            .connection
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM archive_inside_titles t \
                     WHERE t.archive_id = ?1 AND EXISTS (SELECT 1 FROM archives a \
                       WHERE a.id = t.archive_id AND a.absolute_path_cached = t.archive_path)"
                ),
                params![archive_id],
                from_row,
            )
            .optional();
        match read {
            Ok(row) => Ok(row.flatten()),
            Err(error) if no_table(&error) => Ok(None),
            Err(error) => Err(db_error(
                "failed to read the title read from inside the file",
                error,
            )),
        }
    }

    /// Every saved title whose game is still at the path it was read at, in
    /// one query. A game renamed or moved since (also by another EmuWiz
    /// version) has no title here until a scan reads its file again: a title
    /// is never shown for another file.
    pub fn all_inside_titles(&self) -> Result<Vec<SavedInsideTitle>> {
        let failed = |error| {
            db_error(
                "failed to read the titles read from inside the files",
                error,
            )
        };
        let mut statement = match self.connection.prepare(&format!(
            "SELECT {COLUMNS} FROM archive_inside_titles t \
             WHERE EXISTS (SELECT 1 FROM archives a \
               WHERE a.id = t.archive_id AND a.absolute_path_cached = t.archive_path)"
        )) {
            Ok(statement) => statement,
            Err(error) if no_table(&error) => return Ok(Vec::new()),
            Err(error) => return Err(failed(error)),
        };
        let rows = statement.query_map([], from_row).map_err(failed)?;
        let mut all = Vec::new();
        for row in rows {
            all.extend(row.map_err(failed)?);
        }
        Ok(all)
    }
}
