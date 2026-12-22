//! The person's own system choices for games, read back as batches.
//!
//! A choice for a group of games is written in one transaction with one
//! `assigned_at`, so the games chosen together can be found again, listed and
//! undone together, after a restart too, without a second list to keep.

use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use rusqlite::params;

use super::{Database, MANUAL_PLATFORM_SOURCE, db_error};
use crate::Result;

/// One game whose current system is the person's own choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChoiceRow {
    pub archive_id: i64,
    pub path: PathBuf,
    pub platform: String,
    /// When it was chosen; games chosen together share it.
    pub assigned_at: String,
}

impl Database {
    /// Every present game whose current system is the person's own choice.
    pub fn manual_choice_rows(&self) -> Result<Vec<ChoiceRow>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT a.id, a.absolute_path_cached, p.platform, p.assigned_at \
                 FROM platform_assignments p JOIN archives a ON a.id = p.archive_id \
                 WHERE p.is_current = 1 AND p.source = ?1 \
                 AND a.last_verified_missing_at IS NULL \
                 ORDER BY p.assigned_at DESC, a.id",
            )
            .map_err(|error| db_error("failed to prepare the system choices lookup", error))?;
        let rows = statement
            .query_map(params![MANUAL_PLATFORM_SOURCE], |row| {
                let bytes: Vec<u8> = match row.get_ref(1)? {
                    rusqlite::types::ValueRef::Text(bytes)
                    | rusqlite::types::ValueRef::Blob(bytes) => bytes.to_vec(),
                    other => {
                        return Err(rusqlite::Error::InvalidColumnType(
                            1,
                            "path".into(),
                            other.data_type(),
                        ));
                    }
                };
                Ok(ChoiceRow {
                    archive_id: row.get(0)?,
                    path: PathBuf::from(std::ffi::OsString::from_vec(bytes)),
                    platform: row.get(2)?,
                    assigned_at: row.get(3)?,
                })
            })
            .map_err(|error| db_error("failed to look up system choices", error))?;
        rows.map(|row| row.map_err(|error| db_error("failed to read a system choice", error)))
            .collect()
    }

    /// Of `ids`, those whose current system is still the person's choice
    /// made at `assigned_at`: a game changed since is not taken back.
    pub fn archive_ids_still_chosen_at(&self, ids: &[i64], assigned_at: &str) -> Result<Vec<i64>> {
        let mut still = Vec::new();
        let mut statement = self
            .connection
            .prepare(
                "SELECT 1 FROM platform_assignments \
                 WHERE archive_id = ?1 AND is_current = 1 AND source = ?2 AND assigned_at = ?3",
            )
            .map_err(|error| db_error("failed to prepare the system choice check", error))?;
        for id in ids {
            if statement
                .exists(params![id, MANUAL_PLATFORM_SOURCE, assigned_at])
                .map_err(|error| db_error("failed to check a system choice", error))?
            {
                still.push(*id);
            }
        }
        Ok(still)
    }
}
