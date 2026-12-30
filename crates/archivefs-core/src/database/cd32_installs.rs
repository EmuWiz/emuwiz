//! Files CD32 games installed on a hard-disk image under the CD32, from what
//! the library already recorded, without a search and without opening a file.
//!
//! An earlier version filed every such image as an ordinary Amiga game. That
//! record says the image was read and is an Amiga disk; the rest of the rule
//! (the name and the folder, [`crate::is_cd32_install`]) needs only the path.

use super::{Database, db_error, now_utc_string};
use crate::Result;
use crate::amiga_cd_evidence::{AMIGA_CD32_PLATFORM_ID, AMIGA_PLATFORM_ID};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

impl Database {
    /// The games recorded as an Amiga disk by their own content, whose name
    /// and folder both say CD32. A system the person chose is never among them.
    pub fn cd32_installs_filed_as_amiga(&self) -> Result<Vec<i64>> {
        let failed = |error| db_error("failed to look for CD32 hard-disk games", error);
        let mut statement = self
            .connection
            .prepare(
                "SELECT a.id, CAST(s.path AS BLOB), CAST(a.relative_path AS BLOB) \
                 FROM platform_assignments p \
                 JOIN archives a ON a.id = p.archive_id \
                 JOIN source_folders s ON s.id = a.source_folder_id \
                 WHERE p.is_current = 1 AND p.platform = ?1 AND p.source = 'header_identity' \
                 AND a.last_verified_missing_at IS NULL AND s.removed_from_config_at IS NULL",
            )
            .map_err(failed)?;
        let rows = statement
            .query_map([AMIGA_PLATFORM_ID], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })
            .map_err(failed)?;
        let mut found = Vec::new();
        for row in rows {
            let (id, root, relative) = row.map_err(failed)?;
            let root = PathBuf::from(OsString::from_vec(root));
            let path = root.join(OsString::from_vec(relative));
            if crate::is_cd32_install(&path, &root) {
                found.push(id);
            }
        }
        Ok(found)
    }

    /// Files them under the CD32, all or none; the earlier record stays in
    /// the game's history. How many were filed.
    pub fn file_cd32_installs(&mut self) -> Result<usize> {
        let found = self.cd32_installs_filed_as_amiga()?;
        if found.is_empty() {
            return Ok(0);
        }
        let failed = |error| db_error("failed to file CD32 hard-disk games", error);
        let now = now_utc_string();
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed)?;
        let mut filed = 0;
        for id in found {
            // Looked at again: something else may have filed it meanwhile.
            let current: Option<i64> = tx
                .query_row(
                    "SELECT id FROM platform_assignments WHERE archive_id = ?1 \
                     AND is_current = 1 AND platform = ?2 AND source = 'header_identity'",
                    params![id, AMIGA_PLATFORM_ID],
                    |row| row.get(0),
                )
                .optional()
                .map_err(failed)?;
            let Some(current) = current else { continue };
            tx.execute(
                "UPDATE platform_assignments SET is_current = 0 WHERE id = ?1",
                [current],
            )
            .map_err(failed)?;
            tx.execute(
                "INSERT INTO platform_assignments \
                 (archive_id, platform, source, is_current, assigned_at) \
                 VALUES (?1, ?2, 'header_identity', 1, ?3)",
                params![id, AMIGA_CD32_PLATFORM_ID, now],
            )
            .map_err(failed)?;
            filed += 1;
        }
        tx.commit().map_err(failed)?;
        Ok(filed)
    }
}
