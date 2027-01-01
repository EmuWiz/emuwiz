//! The names a game's catalogues give it when they disagree, and what the
//! person decided (owner, 2027-01-01: "Persist all relevant candidate titles,
//! catalogue sources and matching evidence so decisions survive restarts.";
//! "Remember my decision and do not repeatedly ask about the same unchanged
//! game."). Kept apart from verification: nothing here is read by a check,
//! and a decision never makes a game verified.
//!
//! Kept in a small file of its own beside the library
//! ([`name_decisions_path`]), not in the library (owner, 2027-01-01: "Avoid
//! a mandatory schema 34 upgrade if the new name-decision table can be added
//! safely and independently." "Ensure r14 can continue opening the database
//! and preserving existing records."). A table added to the library itself
//! without a schema number is not safe: adding found games to the library,
//! and the Undo of that, compare the library's whole schema with the
//! reviewed one and refuse when anything is in it that they do not know, in
//! this version and in every earlier one. So the library is not touched at
//! all: nothing is migrated, an older EmuWiz uses the same library exactly
//! as before and never sees this file, and the decisions are there again
//! when the newer one returns. The file is made by the first save; while it
//! is not there every reader says "nothing saved", never an error. A row
//! counts only while the library still has that game at that path, so a
//! library restored from a backup never shows another game's names.

use super::*;
use crate::dat::name_preference::{NameCandidate, OwnerChoice, OwnerDecision};

/// What is saved for one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedNameCandidates {
    pub archive_id: i64,
    pub path: PathBuf,
    /// The file the names were found for: [`crate::dat::name_candidates::file_key`].
    pub file: String,
    pub candidates: Vec<NameCandidate>,
    pub noted_at: String,
    /// As the person made it. Whether it still holds is
    /// [`SavedNameCandidates::standing_decision`].
    pub decision: Option<OwnerDecision>,
    pub decided_at: Option<String>,
}

impl SavedNameCandidates {
    /// The person's decision, while it is about this file as it was noted and
    /// these very names. A changed file or a name the person never saw gives
    /// `None`: the game is asked about once more.
    pub fn standing_decision(&self) -> Option<&OwnerDecision> {
        self.decision
            .as_ref()
            .filter(|decision| decision.still_applies(&self.file, &self.candidates))
    }

    /// The name the person chose to use, while that decision stands: what a
    /// rename preview proposes for the game, also after a restart. `None`
    /// for "keep the current name", "later" and no decision.
    pub fn chosen(&self) -> Option<&NameCandidate> {
        match &self.standing_decision()?.choice {
            OwnerChoice::Use(key) => self.candidates.iter().find(|one| one.key() == *key),
            OwnerChoice::KeepCurrent | OwnerChoice::Deferred => None,
        }
    }
}

fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<SavedNameCandidates>> {
    let path: Vec<u8> = row.get(1)?;
    let candidates: Vec<u8> = row.get(3)?;
    let decision: Option<Vec<u8>> = row.get(5)?;
    // A row this build cannot read is no row: the page keeps its plain text.
    let Ok(candidates) = serde_json::from_slice(&candidates) else {
        return Ok(None);
    };
    Ok(Some(SavedNameCandidates {
        archive_id: row.get(0)?,
        path: PathBuf::from(OsString::from_vec(path)),
        file: row.get(2)?,
        candidates,
        noted_at: row.get(4)?,
        decision: decision.and_then(|bytes| serde_json::from_slice(&bytes).ok()),
        decided_at: row.get(6)?,
    }))
}

/// One row per game. `file_key` is the file the names were found for (size,
/// times, device, inode); `decision_json` the person's decision with what it
/// was made on.
const TABLE: &str = "CREATE TABLE IF NOT EXISTS dat_name_candidates (
    archive_id      INTEGER PRIMARY KEY,
    archive_path    BLOB NOT NULL,
    file_key        TEXT NOT NULL,
    candidates_json BLOB NOT NULL,
    noted_at        TEXT NOT NULL,
    decision_json   BLOB,
    decided_at      TEXT
) WITHOUT ROWID";

const COLUMNS: &str = "archive_id, archive_path, file_key, candidates_json, noted_at, \
                       decision_json, decided_at";

/// Where the names and decisions of the library at `library` are kept: a
/// small file of its own beside it.
pub fn name_decisions_path(library: &Path) -> PathBuf {
    let mut name = library.as_os_str().to_os_string();
    name.push(".name-decisions");
    PathBuf::from(name)
}

/// The file of names for reading; `None` while nothing was ever saved.
fn for_reading(library: &Path) -> rusqlite::Result<Option<Connection>> {
    let path = name_decisions_path(library);
    if !path.exists() {
        return Ok(None);
    }
    let connection = Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    let made: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema \
         WHERE type = 'table' AND name = 'dat_name_candidates')",
        [],
        |row| row.get(0),
    )?;
    Ok(made.then_some(connection))
}

/// The file of names for writing, made when it is not there: only a save
/// or a decision comes here.
fn for_writing(library: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open(name_decisions_path(library))?;
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    connection.execute(TABLE, [])?;
    Ok(connection)
}

impl Database {
    /// Whether the library has the game `archive_id` at `path` now. A row
    /// of names for anything else (a library restored from a backup, a
    /// number given to another game since) is about another game.
    fn is_the_game_at(&self, archive_id: i64, path: &Path) -> rusqlite::Result<bool> {
        self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM archives a \
             WHERE a.id = ?1 AND a.absolute_path_cached = ?2)",
            params![archive_id, path.as_os_str().as_bytes()],
            |row| row.get(0),
        )
    }

    /// Saves the names found for each game (id, path, file, names). The
    /// person's decision stays in the row: it says itself what it was made
    /// on. Nothing is written for a row no longer in the library at that path.
    pub fn save_name_candidates(
        &mut self,
        found: &[(i64, PathBuf, String, Vec<NameCandidate>)],
    ) -> Result<usize> {
        if found.is_empty() {
            return Ok(0);
        }
        let failed = |error| db_error("failed to save the names the catalogues give", error);
        let now = now_utc_string();
        let mut names = for_writing(&self.path).map_err(failed)?;
        let tx = names
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(failed)?;
        let mut written = 0;
        for (archive_id, path, file, candidates) in found {
            if !self.is_the_game_at(*archive_id, path).map_err(failed)? {
                continue;
            }
            let json = serde_json::to_vec(candidates).map_err(|error| {
                ArchiveFsError::Database(format!("failed to write the names: {error}"))
            })?;
            written += tx
                .execute(
                    "INSERT INTO dat_name_candidates \
                     (archive_id, archive_path, file_key, candidates_json, noted_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5) \
                     ON CONFLICT(archive_id) DO UPDATE SET \
                      archive_path = excluded.archive_path, file_key = excluded.file_key, \
                      candidates_json = excluded.candidates_json, noted_at = excluded.noted_at",
                    params![archive_id, path.as_os_str().as_bytes(), file, json, now],
                )
                .map_err(failed)?;
        }
        tx.commit().map_err(failed)?;
        Ok(written)
    }

    /// The names saved for one game.
    pub fn name_candidates(&self, archive_id: i64) -> Result<Option<SavedNameCandidates>> {
        let failed = |error| db_error("failed to read the names the catalogues give", error);
        let Some(names) = for_reading(&self.path).map_err(failed)? else {
            return Ok(None);
        };
        let saved = names
            .query_row(
                &format!("SELECT {COLUMNS} FROM dat_name_candidates WHERE archive_id = ?1"),
                params![archive_id],
                from_row,
            )
            .optional()
            .map(Option::flatten)
            .map_err(failed)?;
        match saved {
            Some(saved)
                if self
                    .is_the_game_at(saved.archive_id, &saved.path)
                    .map_err(failed)? =>
            {
                Ok(Some(saved))
            }
            _ => Ok(None),
        }
    }

    /// The names saved for every game of the library.
    pub fn all_name_candidates(&self) -> Result<Vec<SavedNameCandidates>> {
        let failed = |error| db_error("failed to read the names the catalogues give", error);
        let Some(names) = for_reading(&self.path).map_err(failed)? else {
            return Ok(Vec::new());
        };
        let mut statement = names
            .prepare(&format!("SELECT {COLUMNS} FROM dat_name_candidates"))
            .map_err(failed)?;
        let rows = statement.query_map([], from_row).map_err(failed)?;
        let mut all = Vec::new();
        for row in rows {
            if let Some(saved) = row.map_err(failed)?
                && self
                    .is_the_game_at(saved.archive_id, &saved.path)
                    .map_err(failed)?
            {
                all.push(saved);
            }
        }
        Ok(all)
    }

    /// Saves the person's decision for a game, made on the names and the file
    /// that are saved for it now. `false` when nothing is saved for the game.
    pub fn set_name_decision(&mut self, archive_id: i64, choice: OwnerChoice) -> Result<bool> {
        let Some(saved) = self.name_candidates(archive_id)? else {
            return Ok(false);
        };
        let failed = |error| db_error("failed to save the decision", error);
        let decision = OwnerDecision::new(choice, &saved.file, &saved.candidates);
        let json = serde_json::to_vec(&decision).map_err(|error| {
            ArchiveFsError::Database(format!("failed to write the decision: {error}"))
        })?;
        let changed = for_writing(&self.path)
            .map_err(failed)?
            .execute(
                "UPDATE dat_name_candidates SET decision_json = ?2, decided_at = ?3 \
                 WHERE archive_id = ?1 AND file_key = ?4",
                params![archive_id, json, now_utc_string(), saved.file],
            )
            .map_err(failed)?;
        Ok(changed == 1)
    }

    /// Takes the person's decision back: the game is asked about again.
    pub fn clear_name_decision(&mut self, archive_id: i64) -> Result<bool> {
        if self.name_candidates(archive_id)?.is_none() {
            return Ok(false);
        }
        let failed = |error| db_error("failed to take the decision back", error);
        let changed = for_writing(&self.path)
            .map_err(failed)?
            .execute(
                "UPDATE dat_name_candidates SET decision_json = NULL, decided_at = NULL \
                 WHERE archive_id = ?1 AND decision_json IS NOT NULL",
                params![archive_id],
            )
            .map_err(failed)?;
        Ok(changed == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A library nothing was saved for (an older one, a restored backup, one
    /// an older EmuWiz was using meanwhile) has no file of names: every
    /// reader says "nothing saved", none fails, and none makes the file.
    /// Only a save does, and the library itself is never changed by any of
    /// it: same schema number, same tables.
    #[test]
    fn the_names_are_kept_beside_the_library_which_is_never_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        let names = name_decisions_path(&path);
        let mut db = Database::open_or_create(&path).unwrap();
        let schema = db.schema_version().unwrap();
        let tables = |db: &Database| -> Vec<String> {
            db.connection
                .prepare("SELECT type || ' ' || name FROM sqlite_schema ORDER BY 1")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let before = tables(&db);
        assert_eq!(db.all_name_candidates().unwrap(), Vec::new());
        assert_eq!(db.name_candidates(1).unwrap(), None);
        assert!(!db.set_name_decision(1, OwnerChoice::Deferred).unwrap());
        assert!(!db.clear_name_decision(1).unwrap());
        assert!(!names.exists(), "a read made the file");
        drop(db);
        let read_only = Database::open_read_only(&path).unwrap();
        assert_eq!(read_only.all_name_candidates().unwrap(), Vec::new());
        assert_eq!(read_only.name_candidates(1).unwrap(), None);
        drop(read_only);
        assert!(!names.exists(), "a read made the file");

        // A save makes the file (here for a game that is not in the
        // library, so no row is written).
        let mut db = Database::open_or_create(&path).unwrap();
        let none = db
            .save_name_candidates(&[(
                1,
                PathBuf::from("/nowhere/game.bin"),
                "k".into(),
                Vec::new(),
            )])
            .unwrap();
        assert_eq!(none, 0);
        assert!(names.exists());
        assert_eq!(db.all_name_candidates().unwrap(), Vec::new());
        // The library is as it was: what adding found games and its Undo
        // compare with the reviewed schema.
        assert_eq!(db.schema_version().unwrap(), schema);
        assert_eq!(tables(&db), before);
        assert!(
            !before
                .iter()
                .any(|name| name.contains("dat_name_candidates"))
        );
        db.require_discovery_import_schema().unwrap();
    }
}
