//! The names a game's catalogues give it when they disagree, and what the
//! person decided (owner, 2027-01-01: "Persist all relevant candidate titles,
//! catalogue sources and matching evidence so decisions survive restarts.";
//! "Remember my decision and do not repeatedly ask about the same unchanged
//! game."). Kept apart from verification: nothing here is read by a check,
//! and a decision never makes a game verified.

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
        self.connection
            .query_row(
                &format!("SELECT {COLUMNS} FROM dat_name_candidates WHERE archive_id = ?1"),
                params![archive_id],
                from_row,
            )
            .optional()
            .map(Option::flatten)
            .map_err(|error| db_error("failed to read the names the catalogues give", error))
    }

    /// The names saved for every game, in one query.
    pub fn all_name_candidates(&self) -> Result<Vec<SavedNameCandidates>> {
        let failed = |error| db_error("failed to read the names the catalogues give", error);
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
        let changed = self
            .connection
            .execute(
                "UPDATE dat_name_candidates SET decision_json = NULL, decided_at = NULL \
                 WHERE archive_id = ?1 AND decision_json IS NOT NULL",
                params![archive_id],
            )
            .map_err(|error| db_error("failed to take the decision back", error))?;
        Ok(changed == 1)
    }
}
