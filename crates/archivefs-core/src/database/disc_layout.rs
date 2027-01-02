//! Files Xbox 360 discs that lie in an Xbox folder under the Xbox 360, from the
//! layout of the disc image inside their ZIP ([`crate::zipped_disc`]).

use super::{DISC_LAYOUT_PLATFORM_SOURCE, Database, db_error, now_utc_string};
use crate::Result;
use crate::zipped_disc::{XboxDisc, xbox_disc_in_zip};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

const XBOX_360: &str = "Xbox360";

/// The systems that come from a folder or a path, never from the game or from
/// the person's choice for it.
const FROM_A_FOLDER: &str = "('folder_alias', 'folder_name_auto', 'custom_folder_alias', \
     'source_assignment', 'confirmed_folder', 'heuristic-path-detector', 'registry_detector')";

/// Whether a game's recorded system (its `platform_assignments.source`) says
/// only where the game lies. Anything else (its disc, its header, what is in
/// its archive, a catalogue match, the person's own choice, a source this
/// build does not know) is not put in question by a folder's name.
///
/// `registry_detector` goes by the file (its header, or an ending only one
/// system has). It stands in [`FROM_A_FOLDER`] because the ending of a ZIP
/// says nothing about the disc inside it.
#[must_use]
pub fn system_is_only_from_a_folder(source: &str) -> bool {
    source != "registry_detector" && FROM_A_FOLDER.contains(&format!("'{source}'"))
}

impl Database {
    /// The ZIPs listed under the Xbox only because of where they are. Whether
    /// one is an Xbox 360 disc is for [`xbox_disc_in_zip`] to say.
    pub fn zips_filed_as_xbox_by_folder(&self) -> Result<Vec<(i64, PathBuf)>> {
        let failed = |error| db_error("failed to look for zipped Xbox discs", error);
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT a.id, CAST(s.path AS BLOB), CAST(a.relative_path AS BLOB) \
                 FROM platform_assignments p \
                 JOIN archives a ON a.id = p.archive_id \
                 JOIN source_folders s ON s.id = a.source_folder_id \
                 WHERE p.is_current = 1 AND p.platform = ?1 AND p.source IN {FROM_A_FOLDER} \
                 AND a.archive_kind = 'zip' \
                 AND a.last_verified_missing_at IS NULL AND s.removed_from_config_at IS NULL \
                 ORDER BY a.id"
            ))
            .map_err(failed)?;
        statement
            .query_map([crate::XBOX_PLATFORM], |row| {
                let (root, relative): (Vec<u8>, Vec<u8>) = (row.get(1)?, row.get(2)?);
                Ok((
                    row.get(0)?,
                    PathBuf::from(OsString::from_vec(root)).join(OsString::from_vec(relative)),
                ))
            })
            .map_err(failed)?
            .collect::<std::result::Result<_, _>>()
            .map_err(failed)
    }

    /// Files these games, seen to be Xbox 360 discs, under the Xbox 360: all
    /// or none, and the earlier record stays in each game's history. One that
    /// something else filed meanwhile is left alone. How many were filed.
    pub fn file_xbox_360_discs(&mut self, games: &[i64]) -> Result<usize> {
        let failed = |error| db_error("failed to file Xbox 360 discs", error);
        let now = now_utc_string();
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(failed)?;
        let mut filed = 0;
        for id in games {
            let current: Option<i64> = tx
                .query_row(
                    &format!(
                        "SELECT id FROM platform_assignments WHERE archive_id = ?1 \
                         AND is_current = 1 AND platform = ?2 AND source IN {FROM_A_FOLDER}"
                    ),
                    params![id, crate::XBOX_PLATFORM],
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
                 VALUES (?1, ?2, ?3, 1, ?4)",
                params![id, XBOX_360, DISC_LAYOUT_PLATFORM_SOURCE, now],
            )
            .map_err(failed)?;
            filed += 1;
        }
        tx.commit().map_err(failed)?;
        Ok(filed)
    }

    /// For a ZIP a scan has just read: files it by its disc image when its
    /// folder says Xbox (`from_folder`) and the image is an Xbox 360 one, and
    /// withdraws that when another file is there now. True when it is filed.
    pub(super) fn file_by_disc_layout(
        &mut self,
        archive_id: i64,
        path: &Path,
        from_folder: bool,
    ) -> Result<bool> {
        let failed = |error| db_error("failed to look up a disc layout", error);
        let filed_before: bool = self
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM platform_assignments \
                 WHERE archive_id = ?1 AND source = ?2)",
                params![archive_id, DISC_LAYOUT_PLATFORM_SOURCE],
                |row| row.get(0),
            )
            .map_err(failed)?;
        if !from_folder && !filed_before {
            return Ok(false);
        }
        match xbox_disc_in_zip(path) {
            Some(Some(XboxDisc::Xbox360)) => {
                self.assign_platform(archive_id, Some(XBOX_360), DISC_LAYOUT_PLATFORM_SOURCE)?;
                Ok(true)
            }
            // Not looked into: what was found before stays.
            None => Ok(filed_before),
            // Deleted, not only retired: clearing the person's own choice
            // restores the newest automatic row, retired or not.
            Some(_) => {
                self.connection
                    .execute(
                        "DELETE FROM platform_assignments WHERE archive_id = ?1 AND source = ?2",
                        params![archive_id, DISC_LAYOUT_PLATFORM_SOURCE],
                    )
                    .map_err(failed)?;
                Ok(false)
            }
        }
    }
}
