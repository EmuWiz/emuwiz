//! Read for Clean Up Library's "Review duplicate files" and "Potential
//! storage savings" ([`crate::library_cleanup::duplicates`]). Read-only.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;

use super::*;

/// One present game file in a game folder of the settings: its path, size
/// and file name, and the SHA-1 of its contents when a current, verified
/// check recorded one for this very file (same size as now).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentFile {
    pub id: i64,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub checked_sha1: Option<String>,
    /// The system the library has for it now, if any.
    pub platform: Option<String>,
}

/// A file that a rename kept under its name with a number, because another
/// file already had the name (`library_numbered_names`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NumberedName {
    pub archive_id: i64,
    /// The file that had the name, where it was at the rename.
    pub beside_path: PathBuf,
    /// Its library entry, which follows it when it is moved or renamed.
    pub beside_archive_id: Option<i64>,
}

impl Database {
    /// Every file kept with a number. None in a library from before EmuWiz
    /// recorded them.
    pub fn numbered_names(&self) -> Result<Vec<NumberedName>> {
        let recorded: bool = self
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='library_numbered_names')",
                [],
                |row| row.get(0),
            )
            .map_err(|error| db_error("look for numbered files", error))?;
        if !recorded {
            return Ok(Vec::new());
        }
        let mut statement = self
            .connection
            .prepare(
                "SELECT archive_id, beside_path, beside_archive_id FROM library_numbered_names \
                 ORDER BY archive_id",
            )
            .map_err(|error| db_error("list numbered files", error))?;
        statement
            .query_map([], |row| {
                let path: Vec<u8> = row.get(1)?;
                Ok(NumberedName {
                    archive_id: row.get(0)?,
                    beside_path: PathBuf::from(OsStr::from_bytes(&path)),
                    beside_archive_id: row.get(2)?,
                })
            })
            .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
            .map_err(|error| db_error("list numbered files", error))
    }

    /// Every present game file of the game folders in the settings, with its
    /// checked contents' SHA-1 where a current verified check has one.
    /// Installed games are not game files of a folder and are left out.
    pub fn present_files_for_duplicates(&self) -> Result<Vec<PresentFile>> {
        let mut statement = self
            .connection
            .prepare(&format!(
                "SELECT a.id, a.absolute_path_cached, a.size_bytes, \
                 (SELECT json_extract(d.facts_json, '$.audited_hashes.sha1') \
                    FROM library_dat_identities d \
                   WHERE d.archive_id = a.id \
                     AND d.verification_state = 'verified_single_match' \
                     AND d.revision_marked_stale = 0 \
                     AND json_extract(d.facts_json, '$.audit_file.size_bytes') = a.size_bytes \
                   LIMIT 1), \
                 (SELECT p.platform FROM platform_assignments p \
                   WHERE p.archive_id = a.id AND p.is_current = 1 LIMIT 1) \
                 FROM archives a JOIN source_folders s ON s.id = a.source_folder_id \
                 WHERE a.last_verified_missing_at IS NULL \
                   AND s.removed_from_config_at IS NULL \
                   AND a.archive_kind <> '{INSTALLED_GAME_ARCHIVE_KIND}' \
                   AND a.size_bytes > 0"
            ))
            .map_err(|error| db_error("list the present game files", error))?;
        statement
            .query_map([], |row| {
                let path: Vec<u8> = match row.get_ref(1)? {
                    rusqlite::types::ValueRef::Text(t) | rusqlite::types::ValueRef::Blob(t) => {
                        t.to_vec()
                    }
                    _ => Vec::new(),
                };
                Ok(PresentFile {
                    id: row.get(0)?,
                    path: PathBuf::from(OsStr::from_bytes(&path)),
                    size_bytes: row.get::<_, i64>(2)?.max(0) as u64,
                    checked_sha1: row.get(3)?,
                    platform: row.get(4)?,
                })
            })
            .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
            .map_err(|error| db_error("list the present game files", error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_files_are_read_and_an_older_library_simply_has_none() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open_or_create(dir.path().join("library.sqlite3")).unwrap();
        // As before the table existed, then with the agreed columns.
        db.connection
            .execute_batch("DROP TABLE IF EXISTS library_numbered_names")
            .unwrap();
        assert_eq!(db.numbered_names().unwrap(), []);
        db.connection
            .execute_batch(
                "CREATE TABLE library_numbered_names (archive_id INTEGER PRIMARY KEY, \
                 wanted_name BLOB NOT NULL, number INTEGER NOT NULL, beside_path BLOB NOT NULL, \
                 beside_archive_id INTEGER, transaction_id TEXT NOT NULL, created_at TEXT NOT NULL); \
                 INSERT INTO library_numbered_names VALUES \
                 (4, CAST('A.nes' AS BLOB), 1, CAST('/g/A.nes' AS BLOB), NULL, 't', 'now'), \
                 (5, CAST('B.nes' AS BLOB), 2, CAST('/g/B.nes' AS BLOB), 9, 't', 'now');",
            )
            .unwrap();
        let name = |archive_id, beside: &str, beside_archive_id| NumberedName {
            archive_id,
            beside_path: beside.into(),
            beside_archive_id,
        };
        assert_eq!(
            db.numbered_names().unwrap(),
            [name(4, "/g/A.nes", None), name(5, "/g/B.nes", Some(9))]
        );
    }

    /// Through the library, as the Duplicates page asks.
    #[test]
    fn one_game_packed_and_unpacked_is_listed_and_old_records_are_not() {
        use crate::library_cleanup::duplicates::{CopyEvidence, CopyKind, find_duplicate_files};
        let dir = tempfile::tempdir().unwrap();
        let mut db = Database::open_or_create(dir.path().join("library.sqlite3")).unwrap();
        let folders = ["now", "removed"].map(|name| dir.path().join(name));
        for folder in &folders {
            std::fs::create_dir(folder).unwrap();
        }
        db.register_source_folders(&folders).unwrap();
        let sources = db.list_source_folders().unwrap();
        for (folder, name) in [(0, "A.zip"), (0, "A.nes"), (0, "Gone.nes"), (1, "Old.nes")] {
            let path = folders[folder].join(name);
            std::fs::write(&path, name).unwrap();
            let archive = Archive::from_path_in_root(&path, &folders[folder]).unwrap();
            let source = sources.iter().find(|s| s.path == folders[folder]).unwrap();
            let id = db
                .upsert_archive(source.id, &folders[folder], &archive)
                .unwrap()
                .archive_id;
            // Each was matched to one game by the checksum of its contents.
            let facts = r#"{"hash_evidence":{"matched_algorithm":"SHA-1","matched_value":"AB"}}"#;
            db.connection
                .execute(
                    "INSERT INTO library_dat_identities (archive_id, dat_source_id, \
                     verification_state, completeness, audited_at, facts_json, created_at, \
                     updated_at) VALUES (?1, 't', 'verified_single_match', 'exhaustive', 'now', \
                     ?2, 'now', 'now')",
                    params![id, facts],
                )
                .unwrap();
        }
        db.connection
            .execute_batch(
                "UPDATE archives SET last_verified_missing_at = 'now' \
                 WHERE CAST(absolute_path_cached AS TEXT) LIKE '%Gone.nes'; \
                 UPDATE source_folders SET removed_from_config_at = 'now' \
                 WHERE id = (SELECT source_folder_id FROM archives \
                 WHERE CAST(absolute_path_cached AS TEXT) LIKE '%Old.nes');",
            )
            .unwrap();
        let found = find_duplicate_files(&db, &CopyEvidence::default()).unwrap();
        let [group] = &found.groups[..] else {
            panic!("one group: {found:?}")
        };
        assert_eq!(group.kind, CopyKind::Container);
        let names: Vec<_> = group.files.iter().map(|(path, _)| path.clone()).collect();
        assert_eq!(names, ["A.nes", "A.zip"].map(|name| folders[0].join(name)));
    }
}

/// Files whose verified game contents are the same although the files differ
/// (the same game in a .zip and unpacked, or packed differently). A listing
/// only: identical contents do not prove the same physical copy, nothing is
/// selected, merged, deleted or hidden. Byte-identical files keep their own
/// group ("identical files"); this one is never keyed on an archive's own
/// checksum, only on the game's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SameContentsGroup {
    /// "SHA-1" or "SHA-256": one algorithm per group, never mixed.
    pub algorithm: String,
    /// The verified game contents' checksum(s), lower case, sorted.
    pub values: Vec<String>,
    pub files: Vec<PresentFile>,
}

/// One verified catalogue match of a game file: the game contents' checksum
/// the catalogue matched (`hash_evidence`), not the file's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedContents {
    pub archive_id: i64,
    pub algorithm: String,
    pub value: String,
    /// The match covers several members (disks of a set): such a file is
    /// grouped only by its whole member set, which these rows cannot prove,
    /// so it is left out.
    pub several_members: bool,
}

/// The groups of [`SameContentsGroup`] among `files`, from `verified`.
/// Only full-content SHA-1 or SHA-256 matches count (a header-stripped,
/// DIM-header or CRC match does not); a file is keyed on SHA-1 when it has
/// one, else on SHA-256, and only files keyed alike are grouped; a group
/// whose files are all byte-identical is left to the "identical files" group.
pub fn group_same_game_contents(
    files: &[PresentFile],
    verified: &[VerifiedContents],
) -> Vec<SameContentsGroup> {
    use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
    let present: HashMap<i64, &PresentFile> = files.iter().map(|f| (f.id, f)).collect();
    let several: HashSet<i64> = verified
        .iter()
        .filter(|row| row.several_members)
        .map(|row| row.archive_id)
        .collect();
    let mut by_file: BTreeMap<i64, BTreeMap<&str, BTreeSet<String>>> = BTreeMap::new();
    for row in verified {
        if !["SHA-1", "SHA-256"].contains(&row.algorithm.as_str())
            || row.value.is_empty()
            || several.contains(&row.archive_id)
            || !present.contains_key(&row.archive_id)
        {
            continue;
        }
        by_file
            .entry(row.archive_id)
            .or_default()
            .entry(if row.algorithm == "SHA-1" {
                "SHA-1"
            } else {
                "SHA-256"
            })
            .or_default()
            .insert(row.value.to_ascii_lowercase());
    }
    let mut groups: BTreeMap<(&str, Vec<String>), Vec<i64>> = BTreeMap::new();
    for (id, by_algorithm) in &by_file {
        let (algorithm, values) = by_algorithm
            .get_key_value("SHA-1")
            .or_else(|| by_algorithm.get_key_value("SHA-256"))
            .expect("only files with a match are kept");
        groups
            .entry((algorithm, values.iter().cloned().collect()))
            .or_default()
            .push(*id);
    }
    groups
        .into_iter()
        .filter(|(_, ids)| ids.len() > 1)
        .filter(|(_, ids)| {
            let own: HashSet<Option<&str>> = ids
                .iter()
                .map(|id| present[id].checked_sha1.as_deref())
                .collect();
            own.len() > 1 || own.contains(&None)
        })
        .map(|((algorithm, values), ids)| SameContentsGroup {
            algorithm: algorithm.to_string(),
            values,
            files: ids.iter().map(|id| present[id].clone()).collect(),
        })
        .collect()
}

impl Database {
    /// The verified game contents' checksums of every present game file
    /// ([`VerifiedContents`]); current, not stale, verified matches only.
    pub fn verified_game_contents(&self) -> Result<Vec<VerifiedContents>> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT d.archive_id, \
                 COALESCE(json_extract(d.facts_json, '$.hash_evidence.matched_algorithm'), ''), \
                 LOWER(COALESCE(json_extract(d.facts_json, '$.hash_evidence.matched_value'), '')), \
                 COALESCE(json_array_length(json_extract(d.facts_json, '$.disc_members')), 0) > 1 \
                 FROM library_dat_identities d \
                 WHERE d.verification_state = 'verified_single_match' \
                   AND d.revision_marked_stale = 0",
            )
            .map_err(|error| db_error("read verified game contents", error))?;
        statement
            .query_map([], |row| {
                Ok(VerifiedContents {
                    archive_id: row.get(0)?,
                    algorithm: row.get(1)?,
                    value: row.get(2)?,
                    several_members: row.get(3)?,
                })
            })
            .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
            .map_err(|error| db_error("read verified game contents", error))
    }

    /// [`group_same_game_contents`] over the library's present game files.
    pub fn same_game_contents_groups(&self) -> Result<Vec<SameContentsGroup>> {
        Ok(group_same_game_contents(
            &self.present_files_for_duplicates()?,
            &self.verified_game_contents()?,
        ))
    }
}

#[cfg(test)]
mod same_contents_tests {
    use super::*;

    fn file(id: i64, path: &str, own_sha1: Option<&str>) -> PresentFile {
        PresentFile {
            id,
            path: path.into(),
            size_bytes: 10,
            checked_sha1: own_sha1.map(str::to_owned),
            platform: Some("SNES".into()),
        }
    }

    fn verified(id: i64, algorithm: &str, value: &str) -> VerifiedContents {
        VerifiedContents {
            archive_id: id,
            algorithm: algorithm.into(),
            value: value.into(),
            several_members: false,
        }
    }

    #[test]
    fn a_zip_and_the_bare_file_of_one_game_are_one_group() {
        let files = [
            file(1, "/g/Game.zip", Some("zipsha")),
            file(2, "/g/Game.sfc", Some("gamesha")),
        ];
        let rows = [
            verified(1, "SHA-1", "GAMESHA"),
            verified(2, "SHA-1", "gamesha"),
        ];
        let groups = group_same_game_contents(&files, &rows);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].algorithm, "SHA-1");
        assert_eq!(groups[0].values, vec!["gamesha".to_string()]);
        assert_eq!(groups[0].files.len(), 2);
    }

    /// Two identical zips and the bare file: all three are listed here.
    #[test]
    fn identical_archives_beside_the_bare_file_are_all_listed() {
        let files = [
            file(1, "/g/Game.zip", Some("zipsha")),
            file(2, "/g/Game (1).zip", Some("zipsha")),
            file(3, "/g/Game.sfc", Some("gamesha")),
        ];
        let rows = [
            verified(1, "SHA-1", "gamesha"),
            verified(2, "SHA-1", "gamesha"),
            verified(3, "SHA-1", "gamesha"),
        ];
        let groups = group_same_game_contents(&files, &rows);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 3);
    }

    #[test]
    fn two_different_games_are_not_grouped() {
        let files = [
            file(1, "/g/A.zip", Some("a")),
            file(2, "/g/B.zip", Some("b")),
        ];
        let rows = [verified(1, "SHA-1", "one"), verified(2, "SHA-1", "two")];
        assert!(group_same_game_contents(&files, &rows).is_empty());
    }

    #[test]
    fn partial_header_only_mixed_or_byte_identical_matches_never_group() {
        let files = [
            file(1, "/g/A.zip", Some("a")),
            file(2, "/g/A.nes", Some("b")),
            file(3, "/g/C.zip", Some("c")),
            file(4, "/g/C (copy).zip", Some("c")),
            file(5, "/g/D.zip", Some("d")),
            file(6, "/g/D.sfc", Some("e")),
        ];
        let mut several = verified(5, "SHA-1", "set");
        several.several_members = true;
        let rows = [
            // Header-stripped against full: different kinds of checksum.
            verified(1, "SHA-1 after header removal", "x"),
            verified(2, "SHA-1", "x"),
            // Byte-identical: the "identical files" group, not this one.
            verified(3, "SHA-1", "same"),
            verified(4, "SHA-1", "same"),
            // A multi-disk set this row cannot prove whole.
            several,
            verified(6, "SHA-1", "set"),
        ];
        assert!(group_same_game_contents(&files, &rows).is_empty());
        // Algorithms are never mixed.
        let mixed = [verified(1, "SHA-1", "v"), verified(2, "SHA-256", "v")];
        assert!(group_same_game_contents(&files[..2], &mixed).is_empty());
    }
}
