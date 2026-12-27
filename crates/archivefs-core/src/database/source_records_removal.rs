//! Removing a source folder's library records, when the person chooses that
//! as well as removing the folder from the library.
//!
//! Three different things, never confused:
//! * removing the scan location (the configuration; done by the caller);
//! * removing that folder's library records (this module);
//! * deleting files: never done here or anywhere in this operation.
//!
//! A record whose game the library's own records place elsewhere (EmuWiz's
//! rename history, or a matching record in another folder, as
//! [`crate::catalogue_supersession::successors`] grades it) is kept, never
//! deleted: its identity and history may belong to a game that is still
//! reachable. Every removed record goes first into a Forget receipt, so the
//! existing Forget Undo restores it with all its associated rows.

use super::forget_missing::{RelatedRows, set_receipt_state, write_new_receipt};
use super::*;

/// A record kept because its game is in the library elsewhere.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptElsewhere {
    pub archive_id: i64,
    pub path: PathBuf,
    /// Plain-language reason: grade, then evidence.
    pub reason: String,
}

/// What removing a source folder's records would do. Read-only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceRecordsPreview {
    /// Records that would be removed.
    pub records: usize,
    /// Associated rows removed with them (identities, systems, history).
    pub associated: RelatedRows,
    /// Records kept because their games are in the library elsewhere.
    pub kept_elsewhere: Vec<KeptElsewhere>,
}

/// What a removal did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceRecordsRemoved {
    pub removed: usize,
    pub kept_elsewhere: usize,
    /// The Forget receipt holding every removed row; Undo restores from it.
    pub receipt_path: Option<PathBuf>,
}

/// One associated table, and where its count goes in [`RelatedRows`].
type Associated = (&'static str, fn(&mut RelatedRows) -> &mut usize);

const ASSOCIATED: [Associated; 5] = [
    ("screenscraper_enrichments", |r| {
        &mut r.screenscraper_enrichments
    }),
    ("library_dat_identities", |r| &mut r.dat_identities),
    ("verified_identity_facts", |r| {
        &mut r.verified_identity_facts
    }),
    ("platform_assignments", |r| &mut r.platform_assignments),
    ("archive_scan_observations", |r| &mut r.scan_observations),
];

impl Database {
    fn source_record_split(&self, source_folder_id: i64) -> Result<(Vec<i64>, Vec<KeptElsewhere>)> {
        let all: Vec<i64> = {
            let mut statement = self
                .connection
                .prepare("SELECT id FROM archives WHERE source_folder_id = ?1 ORDER BY id")
                .map_err(|error| db_error("list a source folder's records", error))?;
            statement
                .query_map(params![source_folder_id], |row| row.get(0))
                .and_then(|rows| rows.collect::<rusqlite::Result<_>>())
                .map_err(|error| db_error("list a source folder's records", error))?
        };
        // The folder counts as already gone: every other folder still in the
        // library is where its games could be now.
        let configured: HashSet<i64> = self
            .list_source_folders()?
            .into_iter()
            .map(|source| source.id)
            .filter(|id| *id != source_folder_id)
            .collect();
        let archives = self.load_archives_without_reports()?;
        let successors = crate::catalogue_supersession::successors(
            &archives,
            &crate::catalogue_supersession::rename_history(&self.path),
            Some(&configured),
            &self.reconciliation_row_hashes()?,
        );
        let paths: HashMap<i64, &PathBuf> = archives
            .iter()
            .map(|archive| (archive.id, &archive.absolute_path))
            .collect();
        let mut removed = Vec::new();
        let mut kept = Vec::new();
        for id in all {
            match successors.get(&id).filter(|found| found.grade.protects()) {
                Some(found) => kept.push(KeptElsewhere {
                    archive_id: id,
                    path: paths.get(&id).map(|p| (*p).clone()).unwrap_or_default(),
                    reason: found.reason(),
                }),
                None => removed.push(id),
            }
        }
        Ok((removed, kept))
    }

    /// What [`Self::remove_source_folder_catalogue`] would remove and keep.
    pub fn preview_source_records_removal(
        &self,
        source_folder_id: i64,
    ) -> Result<SourceRecordsPreview> {
        let (removed, kept_elsewhere) = self.source_record_split(source_folder_id)?;
        let mut associated = RelatedRows::default();
        let list = removed
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        if !removed.is_empty() {
            for (table, field) in ASSOCIATED {
                let n: i64 = self
                    .connection
                    .query_row(
                        &format!("SELECT COUNT(*) FROM {table} WHERE archive_id IN ({list})"),
                        [],
                        |row| row.get(0),
                    )
                    .map_err(|error| db_error("count associated rows", error))?;
                *field(&mut associated) = n as usize;
            }
        }
        Ok(SourceRecordsPreview {
            records: removed.len(),
            associated,
            kept_elsewhere,
        })
    }

    /// Removes the library records of `source_folder_id` - present or
    /// missing alike - except those whose games are in the library
    /// elsewhere, which are kept. Every removed row and its associated rows
    /// go into a Forget receipt first; Forget's Undo restores them. One
    /// transaction: a failure removes nothing. No file is touched.
    pub fn remove_source_folder_catalogue(
        &mut self,
        source_folder_id: i64,
    ) -> Result<SourceRecordsRemoved> {
        let (ids, kept) = self.source_record_split(source_folder_id)?;
        if ids.is_empty() {
            return Ok(SourceRecordsRemoved {
                removed: 0,
                kept_elsewhere: kept.len(),
                receipt_path: None,
            });
        }
        let snapshot = self.snapshot_rows(&ids)?;
        let token = format!("{:0>12}", format!("source{source_folder_id}"));
        let receipt_path = write_new_receipt(&self.path, &token, &snapshot)?;
        let outcome = (|| -> Result<()> {
            let tx = self
                .connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|error| db_error("begin removing a source folder's records", error))?;
            for id in &ids {
                for (table, _) in ASSOCIATED {
                    tx.execute(&format!("DELETE FROM {table} WHERE archive_id = ?1"), [id])
                        .map_err(|error| db_error("remove associated rows", error))?;
                }
                let removed = tx
                    .execute(
                        "DELETE FROM archives WHERE id = ?1 AND source_folder_id = ?2",
                        params![id, source_folder_id],
                    )
                    .map_err(|error| db_error("remove a source folder's record", error))?;
                if removed != 1 {
                    return Err(ArchiveFsError::Database(
                        "the library changed while removing; nothing was removed".into(),
                    ));
                }
            }
            tx.commit()
                .map_err(|error| db_error("commit removing a source folder's records", error))
        })();
        match outcome {
            Ok(()) => {
                let _ =
                    set_receipt_state(&receipt_path, super::forget_missing::ReceiptState::Applied);
                Ok(SourceRecordsRemoved {
                    removed: ids.len(),
                    kept_elsewhere: kept.len(),
                    receipt_path: Some(receipt_path),
                })
            }
            Err(error) => {
                // Rolled back: nothing was removed, so the receipt is void.
                let _ = fs::remove_file(&receipt_path);
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, scan_and_persist};

    #[test]
    fn removing_a_folders_records_keeps_games_found_elsewhere_and_undo_restores_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (a, b) = (root.join("a"), root.join("b"));
        for folder in [&a, &b] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(a.join("one.zip"), "game one").unwrap();
        fs::write(a.join("two.zip"), "game two").unwrap();
        fs::write(b.join("one.zip"), "game one").unwrap();
        let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        let config = Config {
            configured_source_roots: None,
            source_folders: vec![a.clone(), b.clone()],
            mount_root: root.join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        scan_and_persist(&mut db, &config, "first").unwrap();
        db.connection
            .execute(
                "INSERT INTO platform_assignments (archive_id,platform,source,confidence,is_current,assigned_at) \
                 SELECT id,'gb','folder_alias','high',1,'t' FROM archives",
                [],
            )
            .unwrap();
        let source = db
            .list_source_folders()
            .unwrap()
            .into_iter()
            .find(|s| s.path == a)
            .unwrap()
            .id;
        let rows = |db: &Database, table: &str| -> i64 {
            db.connection
                .query_row(
                    &format!(
                        "SELECT COUNT(*) FROM {table} WHERE {} IN (SELECT id FROM archives WHERE source_folder_id=?1)",
                        if table == "archives" { "id" } else { "archive_id" }
                    ),
                    [source],
                    |r| r.get(0),
                )
                .unwrap()
        };
        let platforms_before: i64 = db
            .connection
            .query_row("SELECT COUNT(*) FROM platform_assignments", [], |r| {
                r.get(0)
            })
            .unwrap();

        let preview = db.preview_source_records_removal(source).unwrap();
        assert_eq!(preview.records, 1, "{preview:?}");
        assert_eq!(preview.associated.platform_assignments, 1);
        assert_eq!(preview.kept_elsewhere.len(), 1);
        assert!(preview.kept_elsewhere[0].path.ends_with("a/one.zip"));

        let removed = db.remove_source_folder_catalogue(source).unwrap();
        assert_eq!((removed.removed, removed.kept_elsewhere), (1, 1));
        assert_eq!(
            rows(&db, "archives"),
            1,
            "the record found elsewhere is kept"
        );
        assert!(a.join("two.zip").exists(), "no file is touched");

        let receipt = removed.receipt_path.unwrap();
        assert_eq!(db.undo_forget_missing(&receipt).unwrap(), 1);
        assert_eq!(rows(&db, "archives"), 2);
        let platforms_after: i64 = db
            .connection
            .query_row("SELECT COUNT(*) FROM platform_assignments", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(
            platforms_after, platforms_before,
            "associated rows come back"
        );
    }
}
