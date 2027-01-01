//! PlayStation packages an earlier EmuWiz filed under another PlayStation go
//! back under the system of the folder they are in (owner 2027-01-01).
//!
//! Up to dev.10.8-r13 a scan gave a `.pkg` in a PS3 folder to the PSP or the
//! Vita when its header named one of them. The library records who set a
//! system, so exactly those are found: the current system came from
//! `header_identity`, the folder names another PlayStation, and the person
//! never chose a system for the game. Anything else stays as it is.
//!
//! The library record itself is not touched, only its system, so whatever is
//! kept for the record stays with it. What was replaced is written into the
//! new assignment row, so History can show it and Undo can take it back, and a
//! package is put back at most once. No game file is read, moved or changed.

use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use rusqlite::params;

use super::{Database, MANUAL_PLATFORM_SOURCE, db_error, now_utc_string};
use crate::folder_redetect::{FolderNameSays, system_from_folder_name};
use crate::package_kind::keeps_its_playstation;
use crate::{PlatformProvenance, Result};

/// In the `confidence` of the row that put a package back; the system it was
/// filed under follows.
const PUT_BACK: &str = "package-put-back:";
/// In the `confidence` of the row an Undo made.
const TAKEN_BACK: &str = "package-put-back-undone";

/// One package, and the two systems.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutBackPackage {
    pub archive_id: i64,
    pub path: PathBuf,
    /// The system of its folder.
    pub folder_system: String,
    /// What its header made of it.
    pub header_system: String,
}

/// What History shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackagesPutBack {
    pub at: String,
    /// Under the system of their folder now; Undo takes these.
    pub back: Vec<PutBackPackage>,
    /// Left under the other system: it may have been the person's choice.
    pub left: Vec<PutBackPackage>,
}

struct Filed {
    package: PutBackPackage,
    /// Who named the folder's system before the switch.
    source: String,
    chosen_once: bool,
    done_once: bool,
}

impl Database {
    /// The packages whose header switched them away from their folder.
    fn switched_packages(&self) -> Result<Vec<Filed>> {
        let failed = |error| db_error("failed to look for switched packages", error);
        let mut statement = self
            .connection
            .prepare(
                "SELECT a.id, CAST(a.absolute_path_cached AS BLOB), CAST(s.path AS BLOB), \
                 p.platform \
                 FROM platform_assignments p JOIN archives a ON a.id = p.archive_id \
                 JOIN source_folders s ON s.id = a.source_folder_id \
                 WHERE p.is_current = 1 AND p.source = ?1 \
                   AND p.platform IN ('PSP', ?2) AND a.last_verified_missing_at IS NULL \
                 ORDER BY a.id",
            )
            .map_err(failed)?;
        let rows: Vec<(i64, Vec<u8>, Vec<u8>, String)> = statement
            .query_map(
                params![
                    PlatformProvenance::HeaderIdentity.as_source_str(),
                    crate::package_kind::VITA
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .and_then(Iterator::collect)
            .map_err(failed)?;
        let mut earlier = self
            .connection
            .prepare(
                "SELECT platform, source, confidence FROM platform_assignments \
                 WHERE archive_id = ?1 ORDER BY id DESC",
            )
            .map_err(failed)?;
        let mut found = Vec::new();
        for (archive_id, path, root, header_system) in rows {
            let path = PathBuf::from(std::ffi::OsString::from_vec(path));
            let root = PathBuf::from(std::ffi::OsString::from_vec(root));
            let past: Vec<(String, String, Option<String>)> = earlier
                .query_map([archive_id], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .and_then(Iterator::collect)
                .map_err(failed)?;
            let Some((folder_system, source)) = folder_system(&path, &root, &past) else {
                continue;
            };
            if !keeps_its_playstation(&path, &folder_system, &header_system) {
                continue;
            }
            found.push(Filed {
                package: PutBackPackage {
                    archive_id,
                    path,
                    folder_system,
                    header_system,
                },
                source,
                chosen_once: past
                    .iter()
                    .any(|(_, source, _)| source == MANUAL_PLATFORM_SOURCE),
                done_once: past
                    .iter()
                    .any(|(_, _, note)| note.as_deref().is_some_and(|note| note == TAKEN_BACK)),
            });
        }
        Ok(found)
    }

    /// Puts the switched packages back, all in one transaction. Returns how
    /// many; nothing is written when there is none.
    pub fn put_back_switched_packages(&mut self) -> Result<usize> {
        self.write_batch(|db| {
            let stamp = now_utc_string();
            let mut done = 0;
            for filed in db.switched_packages()? {
                if filed.chosen_once || filed.done_once {
                    continue;
                }
                let package = &filed.package;
                db.file_package_under(
                    package.archive_id,
                    (&package.folder_system, &filed.source),
                    &format!("{PUT_BACK}{}", package.header_system),
                    &stamp,
                )?;
                done += 1;
            }
            Ok(done)
        })
    }

    /// What was put back and what was left, `None` when neither.
    pub fn packages_put_back(&self) -> Result<Option<PackagesPutBack>> {
        let back = self.put_back_rows()?;
        let left: Vec<PutBackPackage> = self
            .switched_packages()?
            .into_iter()
            .filter(|filed| filed.chosen_once && !filed.done_once)
            .map(|filed| filed.package)
            .collect();
        if back.is_empty() && left.is_empty() {
            return Ok(None);
        }
        Ok(Some(PackagesPutBack {
            at: back.first().map(|(_, at)| at.clone()).unwrap_or_default(),
            back: back.into_iter().map(|(package, _)| package).collect(),
            left,
        }))
    }

    /// The packages that are still under the system they were put back to. A
    /// folder confirmed later names the same system in a newer row; a choice
    /// of the person or a verified match is no longer this one's to undo.
    fn put_back_rows(&self) -> Result<Vec<(PutBackPackage, String)>> {
        let failed = |error| db_error("failed to read the packages put back", error);
        let mut statement = self
            .connection
            .prepare(
                "SELECT a.id, CAST(a.absolute_path_cached AS BLOB), p.platform, p.confidence, \
                 p.assigned_at \
                 FROM platform_assignments p JOIN archives a ON a.id = p.archive_id \
                 JOIN platform_assignments now ON now.archive_id = a.id AND now.is_current = 1 \
                 WHERE substr(p.confidence, 1, ?1) = ?2 AND now.platform = p.platform \
                   AND now.source IN ('folder_alias', 'folder_name_auto', 'confirmed_folder', \
                       'custom_folder_alias', 'source_assignment') \
                   AND NOT EXISTS (SELECT 1 FROM platform_assignments u \
                       WHERE u.archive_id = a.id AND u.confidence = ?3) \
                 ORDER BY a.id",
            )
            .map_err(failed)?;
        statement
            .query_map(
                params![PUT_BACK.len() as i64, PUT_BACK, TAKEN_BACK],
                |row| {
                    let note: String = row.get(3)?;
                    Ok((
                        PutBackPackage {
                            archive_id: row.get(0)?,
                            path: PathBuf::from(std::ffi::OsString::from_vec(row.get(1)?)),
                            folder_system: row.get(2)?,
                            header_system: note[PUT_BACK.len()..].to_owned(),
                        },
                        row.get(4)?,
                    ))
                },
            )
            .and_then(Iterator::collect)
            .map_err(failed)
    }

    /// Undo: the packages still as they were put back go under the system
    /// their header named again, and are never put back by themselves again.
    pub fn undo_packages_put_back(&mut self) -> Result<usize> {
        self.write_batch(|db| {
            let stamp = now_utc_string();
            let rows = db.put_back_rows()?;
            for (package, _) in &rows {
                db.file_package_under(
                    package.archive_id,
                    (
                        &package.header_system,
                        PlatformProvenance::HeaderIdentity.as_source_str(),
                    ),
                    TAKEN_BACK,
                    &stamp,
                )?;
            }
            Ok(rows.len())
        })
    }

    /// A new current system for the same record, and the same in what the
    /// scanner remembers of the file, so a scan that reuses it agrees.
    fn file_package_under(
        &self,
        archive_id: i64,
        (platform, source): (&str, &str),
        note: &str,
        stamp: &str,
    ) -> Result<()> {
        let failed = |error| db_error("failed to put a package back", error);
        self.connection
            .execute(
                "UPDATE platform_assignments SET is_current = 0 \
                 WHERE archive_id = ?1 AND is_current = 1",
                params![archive_id],
            )
            .map_err(failed)?;
        self.connection
            .execute(
                "INSERT INTO platform_assignments \
                 (archive_id, platform, source, confidence, is_current, assigned_at) \
                 VALUES (?1, ?2, ?3, ?4, 1, ?5)",
                params![archive_id, platform, source, note, stamp],
            )
            .map_err(failed)?;
        let provenance = if source == PlatformProvenance::HeaderIdentity.as_source_str() {
            PlatformProvenance::HeaderIdentity
        } else {
            PlatformProvenance::FolderAlias
        };
        self.connection
            .execute(
                "UPDATE scan_fingerprints SET platform = ?2, platform_provenance = ?3 \
                 WHERE (source_folder_id, relative_path) = \
                     (SELECT source_folder_id, relative_path FROM archives WHERE id = ?1)",
                params![archive_id, platform, provenance.as_source_str()],
            )
            .map_err(failed)?;
        Ok(())
    }
}

/// The system of the folder a package is in, and who says so: the folder's
/// name, or what the folder gave the package before its header did.
fn folder_system(
    path: &Path,
    root: &Path,
    past: &[(String, String, Option<String>)],
) -> Option<(String, String)> {
    let given = past.iter().find(|(_, source, _)| {
        super::is_folder_confirmation(source)
            || [
                PlatformProvenance::FolderAlias.as_source_str(),
                super::CUSTOM_FOLDER_ALIAS_SOURCE,
                super::SOURCE_PLATFORM_ASSIGNMENT_SOURCE,
            ]
            .contains(&source.as_str())
    });
    match (system_from_folder_name(path, root), given) {
        (FolderNameSays::System(named), Some((platform, source, _))) if *platform == named => {
            Some((named, source.clone()))
        }
        (FolderNameSays::System(named), _) => Some((
            named,
            PlatformProvenance::FolderAlias.as_source_str().into(),
        )),
        (FolderNameSays::Ask { .. }, Some((platform, source, _))) => {
            Some((platform.clone(), source.clone()))
        }
        (FolderNameSays::Ask { .. }, None) => None,
    }
}

#[cfg(test)]
#[path = "package_put_back_tests.rs"]
mod tests;
