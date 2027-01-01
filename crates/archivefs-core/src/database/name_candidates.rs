//! The names a game's catalogues give it when they disagree, and what the
//! person decided (owner, 2027-01-01: "Persist all relevant candidate titles,
//! catalogue sources and matching evidence so decisions survive restarts.";
//! "Remember my decision and do not repeatedly ask about the same unchanged
//! game."). Kept apart from verification: nothing here is read by a check,
//! and a decision never makes a game verified.
//!
//! The table has no schema number (owner, 2027-01-01: "Avoid a mandatory
//! schema 34 upgrade if the new name-decision table can be added safely and
//! independently."): it is made the first time something is saved in it, and
//! the library stays at the schema it has. So nothing is migrated when a
//! version with this arrives, an older EmuWiz opens the same library and
//! leaves the table alone, and the decisions are there again when the newer
//! one returns. Every reader therefore takes "no table" (an older library, a
//! restored backup) as "nothing saved", never as an error, and the table is
//! only ever made on the write path.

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

fn table_exists(connection: &Connection) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema \
         WHERE type = 'table' AND name = 'dat_name_candidates')",
        [],
        |row| row.get(0),
    )
}

const COLUMNS: &str = "archive_id, archive_path, file_key, candidates_json, noted_at, \
                       decision_json, decided_at";

impl Database {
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
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(failed)?;
        // Made here, on the write path, and nowhere else.
        tx.execute(TABLE, []).map_err(failed)?;
        let mut written = 0;
        for (archive_id, path, file, candidates) in found {
            let json = serde_json::to_vec(candidates).map_err(|error| {
                ArchiveFsError::Database(format!("failed to write the names: {error}"))
            })?;
            written += tx
                .execute(
                    "INSERT INTO dat_name_candidates \
                     (archive_id, archive_path, file_key, candidates_json, noted_at) \
                     SELECT ?1, ?2, ?3, ?4, ?5 \
                     WHERE EXISTS (SELECT 1 FROM archives a \
                                   WHERE a.id = ?1 AND a.absolute_path_cached = ?2) \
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
        if !table_exists(&self.connection).map_err(failed)? {
            return Ok(None);
        }
        self.connection
            .query_row(
                &format!("SELECT {COLUMNS} FROM dat_name_candidates WHERE archive_id = ?1"),
                params![archive_id],
                from_row,
            )
            .optional()
            .map(Option::flatten)
            .map_err(failed)
    }

    /// The names saved for every game, in one query.
    pub fn all_name_candidates(&self) -> Result<Vec<SavedNameCandidates>> {
        let failed = |error| db_error("failed to read the names the catalogues give", error);
        if !table_exists(&self.connection).map_err(failed)? {
            return Ok(Vec::new());
        }
        let mut statement = self
            .connection
            .prepare(&format!("SELECT {COLUMNS} FROM dat_name_candidates"))
            .map_err(failed)?;
        let rows = statement.query_map([], from_row).map_err(failed)?;
        let mut all = Vec::new();
        for row in rows {
            all.extend(row.map_err(failed)?);
        }
        Ok(all)
    }

    /// Saves the person's decision for a game, made on the names and the file
    /// that are saved for it now. `false` when nothing is saved for the game.
    pub fn set_name_decision(&mut self, archive_id: i64, choice: OwnerChoice) -> Result<bool> {
        let Some(saved) = self.name_candidates(archive_id)? else {
            return Ok(false);
        };
        let decision = OwnerDecision::new(choice, &saved.file, &saved.candidates);
        let json = serde_json::to_vec(&decision).map_err(|error| {
            ArchiveFsError::Database(format!("failed to write the decision: {error}"))
        })?;
        let changed = self
            .connection
            .execute(
                "UPDATE dat_name_candidates SET decision_json = ?2, decided_at = ?3 \
                 WHERE archive_id = ?1 AND file_key = ?4",
                params![archive_id, json, now_utc_string(), saved.file],
            )
            .map_err(|error| db_error("failed to save the decision", error))?;
        Ok(changed == 1)
    }

    /// Takes the person's decision back: the game is asked about again.
    pub fn clear_name_decision(&mut self, archive_id: i64) -> Result<bool> {
        let failed = |error| db_error("failed to take the decision back", error);
        if !table_exists(&self.connection).map_err(failed)? {
            return Ok(false);
        }
        let changed = self
            .connection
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

    /// A library this code never saved in (an older one, a restored backup,
    /// one an older EmuWiz was using meanwhile) has no table: every reader
    /// says "nothing saved", none fails, and none makes the table. Only a
    /// save does, and the library's schema number stays what it was.
    #[test]
    fn a_library_without_the_table_reads_as_nothing_saved_and_only_a_save_makes_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.sqlite3");
        let mut db = Database::open_or_create(&path).unwrap();
        let schema = db.schema_version().unwrap();
        assert!(!table_exists(&db.connection).unwrap());
        assert_eq!(db.all_name_candidates().unwrap(), Vec::new());
        assert_eq!(db.name_candidates(1).unwrap(), None);
        assert!(!db.set_name_decision(1, OwnerChoice::Deferred).unwrap());
        assert!(!db.clear_name_decision(1).unwrap());
        assert!(!table_exists(&db.connection).unwrap(), "a read made it");
        drop(db);
        let read_only = Database::open_read_only(&path).unwrap();
        assert_eq!(read_only.all_name_candidates().unwrap(), Vec::new());
        assert_eq!(read_only.name_candidates(1).unwrap(), None);
        drop(read_only);

        // A save makes it (here for a game that is not in the library, so
        // no row is written), and nothing else about the library changes.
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
        assert!(table_exists(&db.connection).unwrap());
        assert_eq!(db.schema_version().unwrap(), schema);
        assert_eq!(db.all_name_candidates().unwrap(), Vec::new());
        drop(db);
        // It opens again as any library does.
        assert_eq!(
            Database::open_or_create(&path)
                .unwrap()
                .schema_version()
                .unwrap(),
            schema
        );
    }
}
