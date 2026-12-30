//! Disposable filesystem + SQLite journeys, including restart and failure gaps.
use super::*;
use crate::dat::rename_apply::{EntryState, RenameTransaction, TransactionState};
use rusqlite::{Connection, params};

struct Fixture {
    temp: tempfile::TempDir,
    db: crate::Database,
    plan: OrganisationPlan,
    tx: RenameTransaction,
    approved: BTreeSet<String>,
    source: PathBuf,
    destination: PathBuf,
    id: i64,
    unrelated: i64,
}
impl Fixture {
    fn new(mode: OrganisationMode) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        let incoming = root.join("incoming");
        std::fs::create_dir_all(&incoming).unwrap();
        let cand = candidate_with_name(
            &incoming,
            "Old.zip",
            "New.zip",
            resolved("PSP", PlatformIdentitySource::Manual),
        );
        let mut db = crate::Database::open_or_create(temp.path().join("fixture.sqlite3")).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let archive = crate::Archive::from_path_in_root(&cand.source_path, &root).unwrap();
        let id = db
            .upsert_archive(folder, &root, &archive)
            .unwrap()
            .archive_id;
        let other = candidate(
            &root,
            "Unrelated.zip",
            resolved("PSP", PlatformIdentitySource::Manual),
        );
        let archive = crate::Archive::from_path_in_root(&other.source_path, &root).unwrap();
        let unrelated = db
            .upsert_archive(folder, &root, &archive)
            .unwrap()
            .archive_id;
        let mut plan = plan_for(&root, mode, std::slice::from_ref(&cand), 1);
        prepare_organisation_catalogue(&mut plan, &db).unwrap();
        let approved = approved_of(&[&cand.source_path]);
        let tx = build_organisation_transaction(&plan, &approved, 1).unwrap();
        let source = cand.source_path;
        let destination = tx.entries[0].destination_path.clone();
        Self {
            temp,
            db,
            plan,
            tx,
            approved,
            source,
            destination,
            id,
            unrelated,
        }
    }
    fn sql(&self) -> Connection {
        Connection::open(self.db.path()).unwrap()
    }
    fn journal(&self) -> PathBuf {
        self.temp.path().join("journal")
    }
    fn apply(
        &mut self,
    ) -> Result<crate::dat::rename_apply::ApplyOutcome, crate::dat::rename_apply::ApplyError> {
        let journal = self.journal();
        super::super::transaction::apply_organisation_transaction(
            &mut self.tx,
            &self.approved,
            1,
            TrustedRoots::from_paths([self.plan.master_root.clone()]),
            &journal,
            &no_cancel(),
            self.plan.mode,
            &self.plan.master_root,
            &self.db,
        )
    }
    fn undo(&mut self) -> Result<OrganisationRollbackOutcome, String> {
        let journal = self.journal();
        rollback_organisation_transaction(
            &mut self.tx,
            &journal,
            &no_cancel(),
            &self.plan.master_root,
        )
    }
    fn path_id(&self, p: &Path) -> Option<i64> {
        self.db.find_archive_id_by_absolute_path(p).unwrap()
    }
    fn reload(&mut self) {
        let path = crate::dat::rename_apply::journal_path(&self.journal(), &self.tx.transaction_id)
            .unwrap();
        self.tx = crate::dat::rename_apply::read_journal(&path).unwrap();
    }
    fn reconcile(&mut self) -> Vec<crate::dat::rename_apply::reconcile::RecoveryIssue> {
        let journal = self.journal();
        crate::dat::rename_apply::reconcile::reconcile_recovery(&mut self.tx, &journal).unwrap()
    }
    fn fault(&self) {
        self.sql().execute_batch("CREATE TRIGGER fail_move BEFORE UPDATE OF absolute_path_cached ON archives BEGIN SELECT RAISE(ABORT,'fixture database failure'); END;").unwrap();
    }
    fn clear_fault(&self) {
        self.sql().execute_batch("DROP TRIGGER fail_move;").unwrap();
    }
    // All columns except the four path associations and the two title
    // columns must survive byte for byte. The title follows the file name
    // while it was the one derived from the old name (and Undo restores it).
    fn metadata(&self, id: i64) -> Vec<String> {
        let c = self.sql();
        let mut stmt = c.prepare("SELECT * FROM archives WHERE id=?1").unwrap();
        let columns: Vec<_> = stmt.column_names().map(|n| n.to_string()).collect();
        stmt.query_row([id], |r| {
            Ok(columns
                .iter()
                .enumerate()
                .filter(|(_, n)| {
                    ![
                        "source_folder_id",
                        "relative_path",
                        "absolute_path_cached",
                        "file_name_cached",
                        "display_name",
                        "normalized_name",
                    ]
                    .contains(&n.as_str())
                })
                .map(|(i, _)| format!("{:?}", r.get_ref(i).unwrap()))
                .collect())
        })
        .unwrap()
    }
}

#[test]
fn apply_and_undo_rebind_same_game_and_preserve_metadata() {
    for mode in [
        OrganisationMode::RenameInPlace,
        OrganisationMode::MoveRealFile,
    ] {
        let mut f = Fixture::new(mode);
        let before = f.metadata(f.id);
        let unrelated = f.metadata(f.unrelated);
        let result = f.apply().unwrap();
        assert_eq!(result.transaction.state, TransactionState::Applied);
        assert!(f.destination.exists());
        assert!(!f.source.exists());
        assert_eq!(f.path_id(&f.destination), Some(f.id));
        assert_eq!(f.path_id(&f.source), None);
        assert_eq!(f.metadata(f.id), before);
        assert_eq!(f.metadata(f.unrelated), unrelated);
        f.reload();
        assert_eq!(
            f.undo().unwrap().rollback.result,
            crate::dat::rename_apply::RollbackResult::FullyRolledBack
        );
        assert!(f.source.exists());
        assert!(!f.destination.exists());
        assert_eq!(f.path_id(&f.source), Some(f.id));
        assert_eq!(f.path_id(&f.destination), None);
        assert_eq!(f.metadata(f.id), before);
        assert_eq!(f.metadata(f.unrelated), unrelated);
        f.undo().unwrap();
    }
}

#[test]
fn replacement_after_preview_and_legacy_preview_are_refused() {
    let f = Fixture::new(OrganisationMode::RenameInPlace);
    std::fs::rename(&f.source, f.temp.path().join("original")).unwrap();
    std::fs::write(&f.source, b"replacement").unwrap();
    assert!(
        build_organisation_transaction(&f.plan, &f.approved, 1)
            .unwrap_err()
            .contains("identity changed")
    );
    let mut plan = f.plan.clone();
    plan.entries[0].source_identity = None;
    assert!(
        build_organisation_transaction(&plan, &f.approved, 1)
            .unwrap_err()
            .contains("no source identity")
    );
}

#[test]
fn stale_source_and_destination_collisions_refuse_without_moves() {
    for fault in 0..4 {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        match fault {
            0 => {
                f.sql()
                    .execute(
                        "UPDATE archives SET absolute_path_cached=?1 WHERE id=?2",
                        params![b"/stale".to_vec(), f.id],
                    )
                    .unwrap();
            }
            1 => {
                std::fs::write(&f.destination, b"occupied").unwrap();
            }
            2 => {
                f.sql()
                    .execute(
                        "UPDATE archives SET absolute_path_cached=?1 WHERE id=?2",
                        params![f.destination.as_os_str().as_encoded_bytes(), f.unrelated],
                    )
                    .unwrap();
            }
            _ => {
                std::fs::write(&f.source, b"changed after build").unwrap();
            }
        }
        let result = f.apply();
        assert!(result.is_err(), "fault {fault}");
        assert!(f.source.exists());
        if fault != 1 {
            assert!(!f.destination.exists());
        }
    }
}

#[test]
fn failed_database_apply_is_in_flight_and_recovers_after_restart() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.fault();
    assert!(f.apply().is_err());
    assert!(f.destination.exists());
    assert_eq!(f.path_id(&f.source), Some(f.id));
    f.reload();
    assert_eq!(f.tx.entries[0].state, EntryState::Applying);
    let issues = f.reconcile();
    assert!(issues.iter().any(|i| i.detail.contains("catalogue")));
    assert_eq!(f.tx.entries[0].state, EntryState::Applying);
    f.clear_fault();
    f.reload();
    f.reconcile();
    assert_eq!(f.tx.state, TransactionState::Applied);
    assert_eq!(f.path_id(&f.destination), Some(f.id));
    f.undo().unwrap();
    assert_eq!(f.path_id(&f.source), Some(f.id));
}

/// A move was cut off, and then the undo of a library repair: finishing the
/// move must not write into the half-saved library that stands there now.
#[test]
fn an_interrupted_move_is_not_finished_in_a_half_undone_library() {
    let state = |library: &Path| {
        let written = std::fs::metadata(library).unwrap().modified().unwrap();
        (written, std::fs::read(library).unwrap())
    };
    for put_back in [false, true] {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        f.fault();
        assert!(f.apply().is_err());
        f.clear_fault();
        f.reload();
        let library = f.db.path().to_path_buf();
        let folder = crate::database::mark_half_undone(&library);
        let before = state(&library);
        if put_back {
            let _ = f.undo();
            assert_ne!(f.tx.state, TransactionState::RolledBack);
        } else {
            f.reconcile();
            assert_eq!(f.tx.entries[0].state, EntryState::Applying);
        }
        assert!(state(&library) == before, "the library was written to");
        if !put_back {
            // Once the undo of the repair is finished, the move can be, too.
            std::fs::rename(&folder, f.temp.path().join("finished")).unwrap();
            f.reload();
            f.reconcile();
            assert_eq!(f.tx.state, TransactionState::Applied);
            assert_eq!(f.path_id(&f.destination), Some(f.id));
        }
    }
}

#[test]
fn failed_database_undo_is_in_flight_and_generic_undo_recovers() {
    let mut f = Fixture::new(OrganisationMode::MoveRealFile);
    f.apply().unwrap();
    f.fault();
    assert!(f.undo().is_err());
    assert!(f.source.exists());
    assert_eq!(f.path_id(&f.destination), Some(f.id));
    f.reload();
    assert_eq!(f.tx.entries[0].state, EntryState::RollingBack);
    f.clear_fault();
    let journal = f.journal();
    let outcome =
        crate::dat::rename_apply::rollback_transaction(&mut f.tx, &journal, &no_cancel()).unwrap();
    assert_eq!(
        outcome.result,
        crate::dat::rename_apply::RollbackResult::FullyRolledBack
    );
    assert_eq!(f.path_id(&f.source), Some(f.id));
}

#[test]
fn undo_stale_association_and_recreated_source_refuse() {
    for db_change in [false, true] {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        f.apply().unwrap();
        if db_change {
            f.sql()
                .execute(
                    "UPDATE archives SET absolute_path_cached=?1 WHERE id=?2",
                    params![b"/changed".to_vec(), f.id],
                )
                .unwrap();
        } else {
            std::fs::write(&f.source, b"new unrelated file").unwrap();
        }
        let result = f.undo();
        assert!(
            result.is_err()
                || result.unwrap().rollback.result
                    != crate::dat::rename_apply::RollbackResult::FullyRolledBack
        );
        assert!(f.destination.exists());
    }
}

#[test]
fn recovery_accepts_committed_db_before_terminal_journal() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.tx.state = TransactionState::Applying;
    f.tx.entries[0].state = EntryState::Applying;
    crate::dat::rename_apply::write_journal(&f.journal(), &f.tx).unwrap();
    f.reload();
    f.reconcile();
    assert_eq!(f.tx.state, TransactionState::Applied);
    assert_eq!(f.path_id(&f.destination), Some(f.id));
}

#[test]
fn missing_or_replaced_database_is_never_created_or_adopted() {
    for replace in [false, true] {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        f.apply().unwrap();
        let path = f.db.path().to_path_buf();
        std::fs::rename(&path, f.temp.path().join("preserved.sqlite3")).unwrap();
        if replace {
            std::fs::write(&path, b"unrelated database object").unwrap();
        }
        assert!(f.undo().is_err());
        assert!(f.destination.exists());
        if replace {
            assert_eq!(std::fs::read(&path).unwrap(), b"unrelated database object");
        } else {
            assert!(!path.exists());
        }
    }
}

#[test]
fn linked_library_keeps_original_catalogue_association() {
    let mut f = Fixture::new(OrganisationMode::BuildLinkedLibrary);
    f.apply().unwrap();
    assert_eq!(f.path_id(&f.source), Some(f.id));
    assert_eq!(f.path_id(&f.destination), None);
    f.undo().unwrap();
    assert!(f.source.exists());
    assert_eq!(f.path_id(&f.source), Some(f.id));
}

#[test]
fn catalogue_game_replaced_after_preview_and_stale_metadata_refuse() {
    for replace_id in [false, true] {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        if replace_id {
            f.sql()
                .execute("UPDATE archives SET id=9001 WHERE id=?1", [f.id])
                .unwrap();
        } else {
            f.sql()
                .execute("UPDATE archives SET size_bytes=99999 WHERE id=?1", [f.id])
                .unwrap();
        }
        assert!(f.apply().is_err());
        assert!(f.source.exists());
        assert!(!f.destination.exists());
    }
}

#[test]
fn actual_commit_failure_keeps_every_catalogue_update_uncommitted() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.sql().execute_batch("CREATE TABLE fixture_deferred (archive_id INTEGER REFERENCES archives(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER fixture_commit_failure AFTER UPDATE OF absolute_path_cached ON archives BEGIN INSERT INTO fixture_deferred VALUES(-999); END;").unwrap();
    let error = f.apply().unwrap_err().to_string();
    assert!(error.contains("commit failed"), "{error}");
    assert!(f.destination.exists());
    assert_eq!(f.path_id(&f.source), Some(f.id));
    f.reload();
    assert_eq!(f.tx.entries[0].state, EntryState::Applying);
    f.sql()
        .execute_batch("DROP TRIGGER fixture_commit_failure")
        .unwrap();
    f.reconcile();
    assert_eq!(f.path_id(&f.destination), Some(f.id));
}

#[test]
fn interrupted_intent_without_filesystem_mutation_keeps_source_association() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.tx.state = TransactionState::Applying;
    f.tx.entries[0].state = EntryState::Applying;
    crate::dat::rename_apply::write_journal(&f.journal(), &f.tx).unwrap();
    f.reload();
    f.reconcile();
    assert_eq!(f.path_id(&f.source), Some(f.id));
    assert!(f.source.exists());
    assert!(!f.destination.exists());
}

#[test]
fn catalogue_binding_cannot_enter_protocol_without_catalogue_completion() {
    let f = Fixture::new(OrganisationMode::RenameInPlace);
    let bytes = serde_json::to_vec(&f.tx).unwrap();
    assert!(matches!(
        crate::dat::rename_apply::compact_recovery::Authority::decode_legacy(&bytes, 1024 * 1024),
        Err(crate::dat::rename_apply::compact_recovery::Error::Binding)
    ));
    assert!(f.source.exists());
    assert!(!f.destination.exists());
    assert!(!f.journal().exists());
}

#[test]
fn cross_source_folder_apply_and_undo_restore_exact_associations() {
    let mut f = Fixture::new(OrganisationMode::MoveRealFile);
    let master = f.temp.path().join("organised");
    std::fs::create_dir(&master).unwrap();
    f.db.register_source_folders(&[f.plan.master_root.clone(), master.clone()])
        .unwrap();
    f.plan.master_root = master.clone();
    f.plan.entries[0].destination_path = master.join("Sony PlayStation Portable/New.zip");
    f.plan.entries[0].catalogue_binding = None;
    prepare_organisation_catalogue(&mut f.plan, &f.db).unwrap();
    f.tx = build_organisation_transaction(&f.plan, &f.approved, 1).unwrap();
    f.destination = f.tx.entries[0].destination_path.clone();
    let old: (i64, Vec<u8>) = f
        .sql()
        .query_row(
            "SELECT source_folder_id,relative_path FROM archives WHERE id=?1",
            [f.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let trusted = TrustedRoots::from_paths([f.temp.path().to_path_buf()]);
    let journal = f.journal();
    super::super::transaction::apply_organisation_transaction(
        &mut f.tx,
        &f.approved,
        1,
        trusted,
        &journal,
        &no_cancel(),
        f.plan.mode,
        &master,
        &f.db,
    )
    .unwrap();
    let new: (i64, Vec<u8>) = f
        .sql()
        .query_row(
            "SELECT source_folder_id,relative_path FROM archives WHERE id=?1",
            [f.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_ne!(old.0, new.0);
    assert_eq!(new.1, b"Sony PlayStation Portable/New.zip");
    f.undo().unwrap();
    let restored: (i64, Vec<u8>) = f
        .sql()
        .query_row(
            "SELECT source_folder_id,relative_path FROM archives WHERE id=?1",
            [f.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(restored, old);
}

#[test]
fn fingerprints_and_owned_audits_follow_identity_but_scan_history_does_not() {
    let mut f = Fixture::new(OrganisationMode::MoveRealFile);
    let c = f.sql();
    c.execute("INSERT INTO scan_fingerprints(source_folder_id,relative_path,size_bytes,modified_time_ns,archive_kind,display_name,normalized_name,scanner_version,parser_version,cache_version,updated_at) SELECT source_folder_id,relative_path,size_bytes,123,archive_kind,'preserved display','preserved normalized','scanner','parser',1,'original-time' FROM archives WHERE id=?1",[f.id]).unwrap();
    c.execute("INSERT INTO dat_set_audit_results(archive_id,archive_path,source_id,game_name,set_state_json,dependency_state_json,audited_at) SELECT id,absolute_path_cached,'dat-fixture','game','{}','{}','original-audit' FROM archives WHERE id=?1",[f.id]).unwrap();
    c.execute_batch(
        "INSERT INTO scan_runs(started_at,triggered_by) VALUES('original-scan','fixture');",
    )
    .unwrap();
    c.execute("INSERT INTO discovery_details(scan_run_id,path,container,validation_state,explanation) VALUES(last_insert_rowid(),?1,'zip','original-state','original-evidence')",[f.source.as_os_str().as_encoded_bytes()]).unwrap();
    f.plan.entries[0].catalogue_binding = None;
    prepare_organisation_catalogue(&mut f.plan, &f.db).unwrap();
    f.tx = build_organisation_transaction(&f.plan, &f.approved, 1).unwrap();
    let rows = || {
        (c.query_row("SELECT display_name,normalized_name,modified_time_ns,updated_at FROM scan_fingerprints",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?,r.get::<_,String>(3)?))).unwrap(),
         c.query_row("SELECT archive_id,source_id,game_name,set_state_json,dependency_state_json,audited_at FROM dat_set_audit_results",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?))).unwrap(),
         c.query_row("SELECT path FROM discovery_details",[],|r|r.get::<_,Vec<u8>>(0)).unwrap())
    };
    let before = rows();
    f.apply().unwrap();
    assert_eq!(rows(), before);
    let audit_path: Vec<u8> = c
        .query_row("SELECT archive_path FROM dat_set_audit_results", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(audit_path, f.destination.as_os_str().as_encoded_bytes());
    let relative: Vec<u8> = c
        .query_row("SELECT relative_path FROM scan_fingerprints", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(relative, b"Sony PlayStation Portable/New.zip");
    f.undo().unwrap();
    assert_eq!(rows(), before);
    let audit_path: Vec<u8> = c
        .query_row("SELECT archive_path FROM dat_set_audit_results", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(audit_path, f.source.as_os_str().as_encoded_bytes());
}

#[test]
fn unrelated_audit_collisions_are_never_rewritten() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    let c = f.sql();
    c.execute("INSERT INTO dat_set_audit_results(archive_id,archive_path,source_id,game_name,set_state_json,dependency_state_json,audited_at) VALUES(?1,?2,'unrelated','unrelated','{}','{}','original')",params![f.unrelated,f.source.as_os_str().as_encoded_bytes()]).unwrap();
    let audits = || -> String {
        c.query_row(
            "SELECT quote(archive_path)||game_name||audited_at FROM dat_set_audit_results",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let before = audits();
    assert!(f.apply().is_err());
    assert!(f.source.exists());
    assert!(!f.destination.exists());
    assert_eq!(before, audits());
}

/// What a scan noted for a file at `relative` of the fixture's folder.
fn note_scan(f: &Fixture, relative: &[u8], modified: i64) {
    f.sql().execute("INSERT INTO scan_fingerprints(source_folder_id,relative_path,size_bytes,modified_time_ns,archive_kind,display_name,normalized_name,scanner_version,parser_version,cache_version,updated_at) SELECT source_folder_id,?2,1,?3,archive_kind,'noted','noted','scanner','parser',1,'original' FROM archives WHERE id=?1",params![f.id,relative,modified]).unwrap();
}
/// Every scan note: its place and the date that tells the notes apart.
fn scan_notes(f: &Fixture) -> Vec<(String, i64)> {
    let c = f.sql();
    let mut stmt = c.prepare("SELECT CAST(relative_path AS TEXT),modified_time_ns FROM scan_fingerprints ORDER BY relative_path").unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// "catalogue fingerprint path collision": a file that once had the new name
/// left its scan note there, and no game is listed. That never blocks a rename.
#[test]
fn a_scan_note_left_by_a_file_that_is_gone_does_not_block_a_rename_or_its_undo() {
    for noted in [false, true] {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        if noted {
            note_scan(&f, b"incoming/Old.zip", 7);
        }
        note_scan(&f, b"incoming/New.zip", 99);
        f.plan.entries[0].catalogue_binding = None;
        prepare_organisation_catalogue(&mut f.plan, &f.db).unwrap();
        f.tx = build_organisation_transaction(&f.plan, &f.approved, 1).unwrap();
        f.apply().unwrap();
        assert_eq!(f.path_id(&f.destination), Some(f.id));
        let own = |place: &str| Vec::from_iter(noted.then(|| (place.to_string(), 7)));
        assert_eq!(scan_notes(&f), own("incoming/New.zip"), "noted: {noted}");
        // The same on the way back: a note at the old name blocks no Undo.
        note_scan(&f, b"incoming/Old.zip", 98);
        f.undo().unwrap();
        assert_eq!(f.path_id(&f.source), Some(f.id));
        assert!(f.source.exists());
        // The note the rename dropped is back, as it was.
        let mut back = own("incoming/Old.zip");
        back.insert(0, ("incoming/New.zip".to_string(), 99));
        assert_eq!(scan_notes(&f), back, "noted: {noted}");
        let kept: String = f
            .sql()
            .query_row("SELECT display_name||size_bytes||scanner_version||updated_at||(platform IS NULL) FROM scan_fingerprints WHERE modified_time_ns=99", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, "noted1scanneroriginal1");
    }
}

/// Only a note the rename's journal holds is dropped, so Undo can put it back.
#[test]
fn a_scan_note_that_came_after_the_preview_asks_for_a_new_preview() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    note_scan(&f, b"incoming/New.zip", 99);
    let why = crate::database::organisation_paths::begin(&f.tx.entries[0], false, false)
        .err()
        .unwrap();
    assert!(why.contains("preview is out of date"), "{why}");
    let _ = f.apply();
    assert!(f.source.exists() && !f.destination.exists());
    assert_eq!(scan_notes(&f), [("incoming/New.zip".to_string(), 99)]);
}

/// A leftover note is only forgotten: a file at the new name is never
/// replaced, and a refused rename leaves the notes as they were.
#[test]
fn a_file_at_the_new_name_still_refuses_when_only_a_scan_note_is_there() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    note_scan(&f, b"incoming/New.zip", 99);
    std::fs::write(&f.destination, b"another file").unwrap();
    // Refused as a whole or for this one game: what counts is what is left.
    let _ = f.apply();
    assert_eq!(f.path_id(&f.source), Some(f.id));
    assert!(f.source.exists());
    assert_eq!(std::fs::read(&f.destination).unwrap(), b"another file");
    assert_eq!(scan_notes(&f), [("incoming/New.zip".to_string(), 99)]);
}

/// "stale association": a scan that notes the renamed game for the first time
/// refuses neither the rename nor, for good, its Undo.
#[test]
fn a_scan_that_notes_the_game_in_between_stops_neither_rename_nor_undo() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    note_scan(&f, b"incoming/Old.zip", 7);
    f.apply().unwrap();
    assert_eq!(scan_notes(&f), [("incoming/New.zip".to_string(), 7)]);
    f.sql()
        .execute("DELETE FROM scan_fingerprints", [])
        .unwrap();
    f.undo().unwrap();
    assert!(f.source.exists());

    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    note_scan(&f, b"incoming/New.zip", 7);
    f.undo().unwrap();
    assert!(f.source.exists());
    assert_eq!(scan_notes(&f), [("incoming/Old.zip".to_string(), 7)]);
}

/// Organise's catalogue commit is durable across power loss: in the
/// library's rollback-journal mode the commit is the journal's unlink, which
/// only synchronous=EXTRA makes durable (a directory fsync). The journal
/// mode is never changed.
#[test]
fn organise_catalogue_commits_are_durable() {
    let f = Fixture::new(OrganisationMode::RenameInPlace);
    let mode = || -> String {
        rusqlite::Connection::open(f.db.path())
            .unwrap()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap()
    };
    let mode_before = mode();
    let guard = crate::database::organisation_paths::begin(&f.tx.entries[0], false, false)
        .unwrap()
        .unwrap();
    assert_eq!(guard.synchronous_level(), 3, "synchronous=EXTRA");
    drop(guard);
    assert_eq!(mode_before, mode(), "the journal mode is never changed");
}

#[test]
fn backing_replacement_during_mutation_cannot_commit_catalogue_success() {
    for database in [false, true] {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        f.tx.state = TransactionState::Applying;
        f.tx.entries[0].state = EntryState::Applying;
        crate::dat::rename_apply::write_journal(&f.journal(), &f.tx).unwrap();
        let guard = crate::database::organisation_paths::begin(&f.tx.entries[0], false, false)
            .unwrap()
            .unwrap();
        // Disposable simulation of the mutation window while the SQLite
        // writer lock is held; namespace renames are not SQLite writers.
        std::fs::rename(&f.source, &f.destination).unwrap();
        if database {
            let path = f.db.path().to_path_buf();
            std::fs::rename(&path, f.temp.path().join("preserved-db")).unwrap();
            std::fs::write(&path, b"replacement database object").unwrap();
        } else {
            std::fs::rename(&f.plan.master_root, f.temp.path().join("preserved-games")).unwrap();
            std::fs::create_dir(&f.plan.master_root).unwrap();
        }
        let error = guard.commit().unwrap_err();
        assert!(error.contains("identity changed"), "{error}");
        assert_eq!(f.path_id(&f.source), Some(f.id));
        f.reload();
        assert_eq!(f.tx.entries[0].state, EntryState::Applying);
    }
}

#[test]
fn changed_expected_destination_is_refused_before_apply() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.tx.entries[0].destination_path = f.source.with_file_name("Unreviewed.zip");
    assert!(f.apply().unwrap_err().to_string().contains("sealed move"));
    assert!(f.source.exists());
    assert!(!f.destination.exists());
}

// --- History's Undo by transaction id -------------------------------------

fn journal_file(f: &Fixture) -> PathBuf {
    crate::dat::rename_apply::journal_path(&f.journal(), &f.tx.transaction_id).unwrap()
}

#[test]
fn history_selection_opens_the_exact_sealed_journal_after_a_restart_and_undoes_it() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.reload(); // restart: History holds the record read from disk
    let history = f.tx.clone();
    let mut opened = open_history_transaction_for_undo(&f.journal(), &history).unwrap();
    assert_eq!(opened.transaction_id, history.transaction_id);
    assert!(is_organisation_transaction(&opened));
    assert!(undo_blocker(&opened).is_none());
    let outcome = rollback_organisation_transaction(
        &mut opened,
        &f.journal(),
        &no_cancel(),
        &f.plan.master_root,
    )
    .unwrap();
    assert_eq!(
        outcome.rollback.result,
        crate::dat::rename_apply::RollbackResult::FullyRolledBack
    );
    assert!(f.source.exists() && !f.destination.exists());
    assert_eq!(f.path_id(&f.source), Some(f.id));
}

#[test]
fn history_selection_refuses_a_wrong_or_unknown_id_and_a_mismatched_record() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.reload();
    let mut other_id = f.tx.clone();
    other_id.transaction_id = crate::dat::rename_apply::journal::new_transaction_id(42);
    assert!(open_history_transaction_for_undo(&f.journal(), &other_id).is_err());
    let mut unsafe_id = f.tx.clone();
    unsafe_id.transaction_id = "../escape".into();
    assert!(open_history_transaction_for_undo(&f.journal(), &unsafe_id).is_err());
    // History's record disagrees with the journal on disk.
    let mut stale = f.tx.clone();
    stale.created_at_unix += 1;
    let error = open_history_transaction_for_undo(&f.journal(), &stale).unwrap_err();
    assert!(error.contains("no longer matches"), "{error}");
    assert!(f.destination.exists() && !f.source.exists());
}

#[test]
fn history_selection_refuses_a_journal_changed_after_it_was_sealed_and_undo_stays_refused() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.reload();
    let history = f.tx.clone();
    let path = journal_file(&f);
    let mut edited: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    edited["created_at_unix"] = serde_json::json!(1);
    std::fs::write(&path, serde_json::to_vec(&edited).unwrap()).unwrap();
    assert!(open_history_transaction_for_undo(&f.journal(), &history).is_err());
    // The shared Undo applies its own seal gate to the same edited journal.
    let mut held = history.clone();
    let error = rollback_organisation_transaction(
        &mut held,
        &f.journal(),
        &no_cancel(),
        &f.plan.master_root,
    )
    .unwrap_err();
    assert!(
        crate::dat::rename_apply::is_journal_integrity_loss(&error),
        "{error}"
    );
    assert!(f.destination.exists() && !f.source.exists());
}

#[test]
fn history_selection_refuses_an_edited_journal_even_when_history_holds_the_same_edit() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.reload();
    let path = journal_file(&f);
    let mut edited: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    edited["created_at_unix"] = serde_json::json!(1);
    std::fs::write(&path, serde_json::to_vec(&edited).unwrap()).unwrap();
    // The digest comparison cannot object here: only the seal can.
    let history = crate::dat::rename_apply::read_journal(&path).unwrap();
    assert_eq!(history.created_at_unix, 1);
    assert!(open_history_transaction_for_undo(&f.journal(), &history).is_err());
    assert!(f.destination.exists() && !f.source.exists());
}

#[test]
fn history_selection_refuses_a_journal_replaced_by_a_symlink() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.reload();
    let history = f.tx.clone();
    let path = journal_file(&f);
    let copy = f.temp.path().join("copy.json");
    std::fs::copy(&path, &copy).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&copy, &path).unwrap();
    assert!(open_history_transaction_for_undo(&f.journal(), &history).is_err());
}

#[test]
fn history_selection_refuses_foreign_and_unsupported_transactions() {
    // A linked library (symlink objects) is not an Organisation rename/move.
    let mut linked = Fixture::new(OrganisationMode::BuildLinkedLibrary);
    linked.apply().unwrap();
    linked.reload();
    let error = open_history_transaction_for_undo(&linked.journal(), &linked.tx).unwrap_err();
    assert!(error.contains("not a ROM Organisation"), "{error}");

    // A plain journalled rename with no catalogue binding is foreign.
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.reload();
    let mut foreign = f.tx.clone();
    for entry in &mut foreign.entries {
        entry.unknown.clear();
    }
    assert!(!is_organisation_transaction(&foreign));
    let mut workflow = f.tx.clone();
    workflow.unknown.insert(
        "workflow".into(),
        serde_json::json!("mame_merged_reconstruction"),
    );
    assert!(!is_organisation_transaction(&workflow));
    let mut copy = f.tx.clone();
    copy.entries[0].operation = crate::dat::rename_apply::model::TransactionOperation::CreateCopy {
        expected_source: copy.entries[0].source_path.clone(),
        destination_root: f.plan.master_root.clone(),
    };
    assert!(!is_organisation_transaction(&copy));
    assert!(!is_organisation_transaction(&RenameTransaction {
        entries: Vec::new(),
        ..f.tx.clone()
    }));
}

#[test]
fn history_selection_of_a_partial_undo_stays_actionable_and_a_finished_one_is_explained() {
    let mut f = Fixture::new(OrganisationMode::MoveRealFile);
    f.apply().unwrap();
    f.fault();
    assert!(f.undo().is_err());
    f.reload();
    assert_eq!(f.tx.entries[0].state, EntryState::RollingBack);
    let reopened = open_history_transaction_for_undo(&f.journal(), &f.tx).unwrap();
    assert!(
        undo_blocker(&reopened).is_none(),
        "an interrupted Undo must stay retryable"
    );
    f.clear_fault();
    let mut retry = reopened;
    rollback_organisation_transaction(&mut retry, &f.journal(), &no_cancel(), &f.plan.master_root)
        .unwrap();
    f.reload();
    let finished = open_history_transaction_for_undo(&f.journal(), &f.tx).unwrap();
    let reason = undo_blocker(&finished).expect("nothing left to undo");
    assert!(reason.contains("already undone"), "{reason}");
}

#[test]
fn undo_blocker_keeps_undo_for_a_transaction_that_only_created_a_directory() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.reload();
    let mut only_directory = f.tx.clone();
    only_directory.state = TransactionState::ApplyFailed;
    for entry in &mut only_directory.entries {
        entry.state = EntryState::Skipped;
    }
    assert!(undo_blocker(&only_directory).is_some());
    only_directory
        .created_directories
        .push(f.plan.master_root.join("PSP"));
    assert!(
        undo_blocker(&only_directory).is_none(),
        "Undo also removes the empty platform directory it created"
    );
}

#[test]
fn history_selection_refuses_a_compacted_journal_with_an_understandable_reason() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.reload();
    let history = f.tx.clone();
    let path = journal_file(&f);
    let sealed = std::fs::read(&path).unwrap();
    std::fs::write(&path, br#"{"format":"emuwiz-enrolled-compact-v3"}"#).unwrap();
    let error = open_history_transaction_for_undo(&f.journal(), &history).unwrap_err();
    assert!(error.contains("compacted recovery format"), "{error}");
    assert!(error.contains("Nothing was changed"), "{error}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        br#"{"format":"emuwiz-enrolled-compact-v3"}"#
    );
    std::fs::write(&path, sealed).unwrap();
    assert!(open_history_transaction_for_undo(&f.journal(), &history).is_ok());
}

#[test]
fn history_selection_with_a_pre_undo_record_is_refused_once_the_journal_has_advanced() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.reload();
    let before_undo = f.tx.clone();
    let mut opened = open_history_transaction_for_undo(&f.journal(), &before_undo).unwrap();
    rollback_organisation_transaction(&mut opened, &f.journal(), &no_cancel(), &f.plan.master_root)
        .unwrap();
    // Adoption racing a finished Undo sees a journal History has not read.
    let error = open_history_transaction_for_undo(&f.journal(), &before_undo).unwrap_err();
    assert!(error.contains("no longer matches"), "{error}");
}

/// Two Undos of the same historical transaction run at the same time, each
/// from its own freshly adopted handle. Whatever the interleaving, the ROM
/// ends up restored exactly once, the catalogue and sealed journal agree, and
/// no pass reports a success the disk does not back.
#[test]
fn concurrent_undo_of_the_same_historical_transaction_never_double_moves_or_corrupts() {
    for round in 0..6 {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        f.apply().unwrap();
        f.reload();
        let history = f.tx.clone();
        let journal = f.journal();
        let master = f.plan.master_root.clone();
        let barrier = std::sync::Barrier::new(2);
        let results: Vec<Result<OrganisationRollbackOutcome, String>> =
            std::thread::scope(|scope| {
                let workers: Vec<_> = (0..2)
                    .map(|_| {
                        scope.spawn(|| {
                            let mut handle =
                                open_history_transaction_for_undo(&journal, &history).unwrap();
                            barrier.wait();
                            rollback_organisation_transaction(
                                &mut handle,
                                &journal,
                                &no_cancel(),
                                &master,
                            )
                        })
                    })
                    .collect();
                workers.into_iter().map(|w| w.join().unwrap()).collect()
            });
        eprintln!(
            "round {round}: {:?}",
            results
                .iter()
                .map(|r| match r {
                    Ok(o) => format!("ok:{:?}", o.rollback.result)
                        .chars()
                        .take(40)
                        .collect::<String>(),
                    Err(e) => format!("err:{}", e.chars().take(60).collect::<String>()),
                })
                .collect::<Vec<_>>()
        );
        for result in &results {
            match result {
                Ok(outcome) => {
                    // A pass claiming a full rollback must be backed by the disk.
                    if outcome.rollback.result
                        == crate::dat::rename_apply::RollbackResult::FullyRolledBack
                    {
                        assert!(
                            f.source.exists() && !f.destination.exists(),
                            "round {round}"
                        );
                    }
                }
                Err(error) => assert!(
                    crate::dat::rename_apply::is_journal_integrity_loss(error) || !error.is_empty(),
                    "round {round}: {error}"
                ),
            }
        }
        assert!(
            results.iter().any(|result| result.is_ok()),
            "round {round}: at least one Undo must complete: {results:?}"
        );
        // One restored original, no stray copy, catalogue follows the file.
        assert!(
            f.source.exists() && !f.destination.exists(),
            "round {round}"
        );
        assert_eq!(std::fs::read(&f.source).unwrap(), b"fixture contents");
        assert_eq!(f.path_id(&f.source), Some(f.id), "round {round}");
        assert_eq!(f.path_id(&f.destination), None, "round {round}");
        // The journal on disk still verifies and records a finished Undo.
        assert!(
            crate::dat::rename_apply::seal::verify(&journal, &history.transaction_id).trusted(),
            "round {round}"
        );
        f.reload();
        assert!(f.tx.is_fully_rolled_back(), "round {round}");
    }
}

/// Two EmuWiz copies on the same library apply the same approved move at the
/// same moment, each with its own catalogue connection and its own journal
/// entry for the same plan. Whichever interleaving happens: the file moves
/// exactly once, the loser is refused with a message (not a crash), the
/// catalogue follows the file, both journals verify, and Undo of each journal
/// ends with the original restored exactly once and the catalogue back.
#[test]
fn two_copies_applying_the_same_move_at_once_move_it_once_and_both_can_undo() {
    for round in 0..8 {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        let mut second = f.tx.clone();
        second.transaction_id = format!("{}-second-copy", f.tx.transaction_id);
        // Each copy opens its own connection to the same library file.
        let db_path = f.db.path().to_path_buf();
        let journal = f.journal();
        let master = f.plan.master_root.clone();
        let approved = f.approved.clone();
        let mode = f.plan.mode;
        let barrier = std::sync::Barrier::new(2);
        let first_tx = &mut f.tx;
        let results: Vec<Result<bool, String>> = std::thread::scope(|scope| {
            let a = scope.spawn(|| {
                let first_db = crate::Database::open_or_create(&db_path).unwrap();
                barrier.wait();
                super::super::transaction::apply_organisation_transaction(
                    first_tx,
                    &approved,
                    1,
                    TrustedRoots::from_paths([master.clone()]),
                    &journal,
                    &no_cancel(),
                    mode,
                    &master,
                    &first_db,
                )
                .map(|o| o.transaction.state == TransactionState::Applied)
                .map_err(|e| e.to_string())
            });
            let b = scope.spawn(|| {
                let other_db = crate::Database::open_or_create(&db_path).unwrap();
                barrier.wait();
                super::super::transaction::apply_organisation_transaction(
                    &mut second,
                    &approved,
                    1,
                    TrustedRoots::from_paths([master.clone()]),
                    &journal,
                    &no_cancel(),
                    mode,
                    &master,
                    &other_db,
                )
                .map(|o| o.transaction.state == TransactionState::Applied)
                .map_err(|e| e.to_string())
            });
            vec![a.join().unwrap(), b.join().unwrap()]
        });
        eprintln!("round {round}: {results:?}");
        let winners = results.iter().filter(|r| matches!(r, Ok(true))).count();
        assert_eq!(
            winners, 1,
            "round {round}: exactly one apply wins: {results:?}"
        );
        for loser in results.iter().filter(|r| !matches!(r, Ok(true))) {
            if let Err(error) = loser {
                assert!(!error.is_empty(), "round {round}: a refusal says why");
            }
        }
        // One file, at the destination, with the original contents.
        assert!(
            f.destination.exists() && !f.source.exists(),
            "round {round}"
        );
        assert_eq!(std::fs::read(&f.destination).unwrap(), b"fixture contents");
        assert_eq!(f.path_id(&f.destination), Some(f.id), "round {round}");
        assert_eq!(f.path_id(&f.source), None, "round {round}");
        let applied = if matches!(results[0], Ok(true)) {
            f.tx.transaction_id.clone()
        } else {
            second.transaction_id.clone()
        };
        // Every journal still verifies; Undo of the winner restores everything.
        for id in [&f.tx.transaction_id, &second.transaction_id] {
            let path = crate::dat::rename_apply::journal_path(&journal, id).unwrap();
            if path.exists() {
                assert!(
                    crate::dat::rename_apply::seal::verify(&journal, id).trusted(),
                    "round {round}: journal {id} verifies"
                );
            }
        }
        let path = crate::dat::rename_apply::journal_path(&journal, &applied).unwrap();
        let mut winner = crate::dat::rename_apply::read_journal(&path).unwrap();
        let undone =
            rollback_organisation_transaction(&mut winner, &journal, &no_cancel(), &master)
                .unwrap();
        assert_eq!(
            undone.rollback.result,
            crate::dat::rename_apply::RollbackResult::FullyRolledBack,
            "round {round}"
        );
        assert!(
            f.source.exists() && !f.destination.exists(),
            "round {round}"
        );
        assert_eq!(std::fs::read(&f.source).unwrap(), b"fixture contents");
        assert_eq!(f.path_id(&f.source), Some(f.id), "round {round}");
        assert_eq!(f.path_id(&f.destination), None, "round {round}");
        // The loser's journal is never an Applied claim on a file it did not move.
        let loser_id = if applied == f.tx.transaction_id {
            second.transaction_id.clone()
        } else {
            f.tx.transaction_id.clone()
        };
        let loser_path = crate::dat::rename_apply::journal_path(&journal, &loser_id).unwrap();
        if loser_path.exists() {
            let loser = crate::dat::rename_apply::read_journal(&loser_path).unwrap();
            assert!(
                loser.entries.iter().all(|e| e.state != EntryState::Applied),
                "round {round}: the refused copy records no applied move: {:?}",
                loser.entries.iter().map(|e| e.state).collect::<Vec<_>>()
            );
        }
    }
}

/// Deterministic: while another Undo of the same transaction is in progress,
/// a second Undo waits instead of racing its journal fence and seal, and then
/// judges the journal the first one left. Nothing is moved while it waits.
#[test]
fn a_second_undo_of_the_same_transaction_waits_for_the_first_instead_of_racing_it() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.reload();
    let history = f.tx.clone();
    let journal = f.journal();
    let master = f.plan.master_root.clone();
    let first =
        crate::dat::rename_apply::journal::serialise_undo(&journal, &history.transaction_id);
    let finished = std::sync::atomic::AtomicBool::new(false);
    let result = std::thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            let mut handle = open_history_transaction_for_undo(&journal, &history).unwrap();
            let result =
                rollback_organisation_transaction(&mut handle, &journal, &no_cancel(), &master);
            finished.store(true, std::sync::atomic::Ordering::SeqCst);
            result
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            !finished.load(std::sync::atomic::Ordering::SeqCst),
            "the second Undo must wait for the first"
        );
        assert!(
            !f.source.exists() && f.destination.exists(),
            "nothing may move while the second Undo waits"
        );
        drop(first);
        waiting.join().unwrap()
    });
    assert!(result.is_ok(), "{result:?}");
    assert!(f.source.exists() && !f.destination.exists());
    assert_eq!(std::fs::read(&f.source).unwrap(), b"fixture contents");
}

/// Simultaneous Undo requests from separately adopted handles: neither may
/// fail, the ROM is restored exactly once with its content intact, the
/// catalogue follows the file and the sealed journal records one finished Undo.
/// Bounded: the deterministic test above proves the serialisation; this guards
/// the end-to-end result across a few real interleavings.
#[test]
fn simultaneous_undo_requests_both_succeed_and_restore_the_file_exactly_once() {
    for round in 0..8 {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        f.apply().unwrap();
        f.reload();
        let history = f.tx.clone();
        let journal = f.journal();
        let master = f.plan.master_root.clone();
        let barrier = std::sync::Barrier::new(2);
        let results: Vec<Result<OrganisationRollbackOutcome, String>> =
            std::thread::scope(|scope| {
                let workers: Vec<_> = (0..2)
                    .map(|_| {
                        scope.spawn(|| {
                            let mut handle =
                                open_history_transaction_for_undo(&journal, &history).unwrap();
                            barrier.wait();
                            rollback_organisation_transaction(
                                &mut handle,
                                &journal,
                                &no_cancel(),
                                &master,
                            )
                        })
                    })
                    .collect();
                workers.into_iter().map(|w| w.join().unwrap()).collect()
            });
        assert!(
            results.iter().all(|r| r.is_ok()),
            "round {round}: neither simultaneous Undo may fail: {results:?}"
        );
        assert!(
            results.iter().any(|r| matches!(
                r,
                Ok(o) if o.rollback.result
                    == crate::dat::rename_apply::RollbackResult::FullyRolledBack
            )),
            "round {round}: {results:?}"
        );
        assert!(
            f.source.exists() && !f.destination.exists(),
            "round {round}"
        );
        assert_eq!(std::fs::read(&f.source).unwrap(), b"fixture contents");
        assert_eq!(f.path_id(&f.source), Some(f.id), "round {round}");
        assert_eq!(f.path_id(&f.destination), None, "round {round}");
        assert!(
            crate::dat::rename_apply::seal::verify(&journal, &history.transaction_id).trusted(),
            "round {round}"
        );
        f.reload();
        assert!(f.tx.is_fully_rolled_back(), "round {round}");
    }
}

/// A cancelled Undo leaves a legitimately advanced journal. The old History
/// record is refused (nothing changes), and reopening History from the
/// journal as it now is allows the Undo to be retried and finished.
#[test]
fn reopening_history_after_an_interrupted_undo_allows_a_safe_retry() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    f.reload();
    let stale_history = f.tx.clone();
    let journal = f.journal();
    let master = f.plan.master_root.clone();
    let cancelled = AtomicBool::new(true);
    let mut handle = open_history_transaction_for_undo(&journal, &stale_history).unwrap();
    let first = rollback_organisation_transaction(&mut handle, &journal, &cancelled, &master);
    assert!(
        !matches!(&first, Ok(o) if o.rollback.result
            == crate::dat::rename_apply::RollbackResult::FullyRolledBack),
        "a cancelled Undo must not claim a full rollback: {first:?}"
    );
    f.reload();
    if f.tx == stale_history {
        // Cancelled before anything was written: the old record is still exact.
        assert!(open_history_transaction_for_undo(&journal, &stale_history).is_ok());
    } else {
        let refused = open_history_transaction_for_undo(&journal, &stale_history).unwrap_err();
        assert!(refused.contains("no longer matches"), "{refused}");
    }
    assert!(
        crate::dat::rename_apply::seal::verify(&journal, &stale_history.transaction_id).trusted()
    );
    // Reopen History from the journal as it is now, then retry.
    let fresh_history = f.tx.clone();
    let mut reopened = open_history_transaction_for_undo(&journal, &fresh_history).unwrap();
    let retry =
        rollback_organisation_transaction(&mut reopened, &journal, &no_cancel(), &master).unwrap();
    assert_eq!(
        retry.rollback.result,
        crate::dat::rename_apply::RollbackResult::FullyRolledBack
    );
    assert!(f.source.exists() && !f.destination.exists());
    assert_eq!(std::fs::read(&f.source).unwrap(), b"fixture contents");
    f.reload();
    assert!(f.tx.is_fully_rolled_back());
}

// --- Platform correction sealed into the catalogue move ---------------------

struct Correction {
    temp: tempfile::TempDir,
    db: crate::Database,
    plan: OrganisationPlan,
    approved: BTreeSet<String>,
    id: i64,
}

fn correction_fixture(initial_source: &str) -> Result<Correction, String> {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("games");
    std::fs::create_dir_all(root.join("snes")).unwrap();
    std::fs::create_dir_all(root.join("nes")).unwrap();
    let cand = candidate(
        &root.join("snes"),
        "Game (USA).zip",
        resolved("NES", PlatformIdentitySource::VerifiedDat),
    );
    let mut db = crate::Database::open_or_create(temp.path().join("fixture.sqlite3")).unwrap();
    db.register_source_folders(std::slice::from_ref(&root))
        .unwrap();
    let folder = db.list_source_folders().unwrap()[0].id;
    let archive = crate::Archive::from_path_in_root(&cand.source_path, &root).unwrap();
    let id = db
        .upsert_archive(folder, &root, &archive)
        .unwrap()
        .archive_id;
    {
        let c = Connection::open(db.path()).unwrap();
        c.execute("DELETE FROM platform_assignments WHERE archive_id=?1", [id])
            .unwrap();
        c.execute(
            "INSERT INTO platform_assignments(archive_id,platform,source,confidence,is_current,assigned_at) \
             VALUES (?1,'SNES',?2,NULL,1,'2026-01-01T00:00:00Z')",
            params![id, initial_source],
        )
        .unwrap();
    }
    let mut plan = plan_for(
        &root,
        OrganisationMode::MoveRealFile,
        std::slice::from_ref(&cand),
        1,
    );
    let corrections = std::collections::BTreeMap::from([(
        cand.source_path.clone(),
        PlatformCorrection {
            platform: "NES".into(),
            source: "verified_dat",
        },
    )]);
    prepare_organisation_catalogue_with_platforms(&mut plan, &db, &corrections)?;
    let approved = approved_of(&[&cand.source_path]);
    Ok(Correction {
        temp,
        db,
        plan,
        approved,
        id,
    })
}

fn current_platform(db: &crate::Database, id: i64) -> (String, String) {
    Connection::open(db.path())
        .unwrap()
        .query_row(
            "SELECT platform,source FROM platform_assignments WHERE archive_id=?1 AND is_current=1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

#[test]
fn platform_correction_commits_with_the_move_and_undo_restores_it() {
    let f = correction_fixture("folder_alias").unwrap();
    let mut tx = build_organisation_transaction(&f.plan, &f.approved, 1).unwrap();
    let destination = tx.entries[0].destination_path.clone();
    assert!(destination.ends_with("nes/Game (USA).zip"));
    let journal = f.temp.path().join("journal");
    super::super::transaction::apply_organisation_transaction(
        &mut tx,
        &f.approved,
        1,
        TrustedRoots::from_paths([f.plan.master_root.clone()]),
        &journal,
        &no_cancel(),
        f.plan.mode,
        &f.plan.master_root,
        &f.db,
    )
    .unwrap();
    assert!(destination.exists());
    assert_eq!(
        current_platform(&f.db, f.id),
        ("NES".into(), "verified_dat".into())
    );
    assert_eq!(
        f.db.find_archive_id_by_absolute_path(&destination).unwrap(),
        Some(f.id)
    );
    rollback_organisation_transaction(&mut tx, &journal, &no_cancel(), &f.plan.master_root)
        .unwrap();
    assert!(!destination.exists());
    assert_eq!(
        current_platform(&f.db, f.id),
        ("SNES".into(), "folder_alias".into())
    );
    let history: i64 = Connection::open(f.db.path())
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM platform_assignments WHERE archive_id=?1",
            [f.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        history, 1,
        "undo removes the correction row and keeps the original"
    );
}

#[test]
fn a_contradicted_manual_choice_is_never_overridden_by_a_correction() {
    let error = correction_fixture("manual").err().expect("refused");
    assert!(error.contains("manual system choice"), "{error}");
}

#[test]
fn a_platform_change_after_preview_refuses_the_apply() {
    let f = correction_fixture("folder_alias").unwrap();
    let mut tx = build_organisation_transaction(&f.plan, &f.approved, 1).unwrap();
    {
        let c = Connection::open(f.db.path()).unwrap();
        c.execute(
            "UPDATE platform_assignments SET is_current=0 WHERE archive_id=?1",
            [f.id],
        )
        .unwrap();
        c.execute(
            "INSERT INTO platform_assignments(archive_id,platform,source,confidence,is_current,assigned_at) \
             VALUES (?1,'Game Boy','manual',NULL,1,'2026-01-02T00:00:00Z')",
            [f.id],
        )
        .unwrap();
    }
    let journal = f.temp.path().join("journal");
    let result = super::super::transaction::apply_organisation_transaction(
        &mut tx,
        &f.approved,
        1,
        TrustedRoots::from_paths([f.plan.master_root.clone()]),
        &journal,
        &no_cancel(),
        f.plan.mode,
        &f.plan.master_root,
        &f.db,
    );
    assert!(result.is_err());
    assert!(f.plan.entries[0].source_path.exists(), "nothing moved");
}

/// PR #278 owner follow-up 2026-11-15: an Organise rename and its Undo keep the
/// same catalogue row, so a favourite or collection entry stays on that game
/// across a restart with nothing to reconcile and nothing proposed.
#[test]
fn organise_and_undo_keep_favourites_and_collections_on_the_same_game() {
    for mode in [
        OrganisationMode::RenameInPlace,
        OrganisationMode::MoveRealFile,
    ] {
        let mut f = Fixture::new(mode);
        let favourites = f.db.favourites_collection_id().unwrap();
        let shelf = f.db.create_game_collection("Shelf").unwrap();
        f.db.add_game_to_collection(favourites, f.id).unwrap();
        f.db.add_game_to_collection(shelf, f.id).unwrap();
        let members = |db: &crate::Database| -> Vec<(i64, Option<i64>, Option<i64>)> {
            db.load_game_collections()
                .unwrap()
                .iter()
                .flat_map(|c| c.items.iter())
                .map(|i| {
                    (
                        i.stored_archive_id,
                        i.resolved_archive_id,
                        i.proposed_archive_id,
                    )
                })
                .collect()
        };
        let expected = vec![(f.id, Some(f.id), None); 2];
        let reopen = |f: &mut Fixture| {
            let path = f.db.path().to_path_buf();
            f.db = crate::Database::open_or_create(path).unwrap();
        };
        assert_eq!(
            f.apply().unwrap().transaction.state,
            TransactionState::Applied
        );
        reopen(&mut f);
        assert_eq!(
            members(&f.db),
            expected,
            "{mode:?}: after Organise and a restart"
        );
        let journal = f.journal();
        let saved = f.db.save_journalled_collection_moves(&journal).unwrap();
        assert_eq!(
            saved,
            crate::JournalledMoves::default(),
            "{mode:?}: nothing to move"
        );
        f.reload();
        assert_eq!(
            f.undo().unwrap().rollback.result,
            crate::dat::rename_apply::RollbackResult::FullyRolledBack
        );
        reopen(&mut f);
        assert_eq!(
            members(&f.db),
            expected,
            "{mode:?}: after Undo and a restart"
        );
        let saved = f.db.save_journalled_collection_moves(&journal).unwrap();
        assert_eq!(
            saved,
            crate::JournalledMoves::default(),
            "{mode:?}: nothing to move"
        );
        assert_eq!(members(&f.db), expected);
    }
}

/// Saved catalogue checks (owner blocker 2026-11-22): a check of exactly the
/// file being renamed moves with it on Apply and back on Undo, so a verified
/// game stays verified after EmuWiz renames it.
mod carried_catalogue_checks {
    use super::*;
    use crate::dat::library_identity_summary::DiscFileState;
    use crate::identity_source::hashing::FileFingerprint;

    fn check_of(path: &Path) -> serde_json::Value {
        serde_json::json!({
            "audit_file": FileFingerprint::observe(path).unwrap(),
            "disc_members": [],
            "archive_member": null,
            "untouched": "every other fact stays as it was",
        })
    }

    fn insert(f: &Fixture, facts: &serde_json::Value) -> i64 {
        let c = f.sql();
        c.execute(
            "INSERT INTO library_dat_identities(archive_id,dat_source_id,verification_state,completeness,audited_at,facts_json,created_at,updated_at) \
             VALUES(?1,'dat-fixture-'||(SELECT COUNT(*) FROM library_dat_identities),'verified_single_match','exhaustive','t',?2,'t','t')",
            params![f.id, serde_json::to_vec(facts).unwrap()],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    fn stored(f: &Fixture, row: i64) -> Vec<u8> {
        f.sql()
            .query_row(
                "SELECT facts_json FROM library_dat_identities WHERE id=?1",
                [row],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn recorded(f: &Fixture, row: i64) -> FileFingerprint {
        let facts: serde_json::Value = serde_json::from_slice(&stored(f, row)).unwrap();
        assert_eq!(facts["untouched"], "every other fact stays as it was");
        serde_json::from_value(facts["audit_file"].clone()).unwrap()
    }

    /// Binds the preview again, as a fresh preview would, after the rows above.
    fn rebind(f: &mut Fixture) {
        for entry in &mut f.plan.entries {
            entry.catalogue_binding = None;
        }
        prepare_organisation_catalogue(&mut f.plan, &f.db).unwrap();
        f.tx = build_organisation_transaction(&f.plan, &f.approved, 1).unwrap();
    }

    #[test]
    fn a_current_check_moves_with_its_file_on_apply_and_back_on_undo() {
        for mode in [
            OrganisationMode::RenameInPlace,
            OrganisationMode::MoveRealFile,
        ] {
            let mut f = Fixture::new(mode);
            let row = insert(&f, &check_of(&f.source));
            rebind(&mut f);
            f.apply().unwrap();
            let moved = recorded(&f, row);
            assert_eq!(moved.path, f.destination, "{mode:?}");
            assert_eq!(
                DiscFileState::of(&moved),
                DiscFileState::Unchanged,
                "{mode:?}"
            );
            f.reload();
            f.undo().unwrap();
            let back = recorded(&f, row);
            assert_eq!(back.path, f.source, "{mode:?}");
            assert_eq!(
                DiscFileState::of(&back),
                DiscFileState::Unchanged,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn a_zip_member_check_moves_with_its_archive_and_keeps_its_member() {
        // Owner item 2: the archive is read again in full and must be
        // byte-identical, so the member inside is the one that was verified.
        for mode in [
            OrganisationMode::RenameInPlace,
            OrganisationMode::MoveRealFile,
        ] {
            let mut f = Fixture::new(mode);
            let mut member = check_of(&f.source);
            let provenance = serde_json::json!({
                "member_name": "Inside (USA).nes", "member_index": 0,
                "archive_format": "zip", "algorithm": "SHA-1"
            });
            member["archive_member"] = provenance.clone();
            let row = insert(&f, &member);
            rebind(&mut f);
            f.apply().unwrap();
            let moved: serde_json::Value = serde_json::from_slice(&stored(&f, row)).unwrap();
            assert_eq!(moved["archive_member"], provenance, "{mode:?}");
            assert_eq!(recorded(&f, row).path, f.destination, "{mode:?}");
            assert_eq!(
                DiscFileState::of(&recorded(&f, row)),
                DiscFileState::Unchanged
            );
            f.reload();
            f.undo().unwrap();
            assert_eq!(recorded(&f, row).path, f.source, "{mode:?}");
            assert_eq!(
                DiscFileState::of(&recorded(&f, row)),
                DiscFileState::Unchanged
            );
        }
    }

    #[test]
    fn a_zip_member_check_of_a_changed_archive_stays_stale() {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        let mut member = check_of(&f.source);
        member["archive_member"] = serde_json::json!({
            "member_name": "Inside (USA).nes", "member_index": 0,
            "archive_format": "zip", "algorithm": "SHA-1"
        });
        let row = insert(&f, &member);
        rebind(&mut f);
        let before = stored(&f, row);
        // The archive's bytes change after the preview, same size and times.
        let meta = std::fs::metadata(&f.source).unwrap();
        let mut bytes = std::fs::read(&f.source).unwrap();
        bytes[0] ^= 0xff;
        std::fs::write(&f.source, &bytes).unwrap();
        let times = std::fs::FileTimes::new()
            .set_modified(meta.modified().unwrap())
            .set_accessed(meta.accessed().unwrap());
        std::fs::File::options()
            .write(true)
            .open(&f.source)
            .unwrap()
            .set_times(times)
            .unwrap();
        let _ = f.apply();
        assert_eq!(
            stored(&f, row),
            before,
            "a changed archive's member check never moves"
        );
    }

    #[test]
    fn stale_disc_and_changed_checks_stay_exactly_where_they_were() {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        // Changed after it was saved: the change time no longer matches.
        let mut stale = check_of(&f.source);
        stale["audit_file"]["object"]["changed_seconds"] = serde_json::json!(1);
        let stale = insert(&f, &stale);
        // A check of a disc set is not a check of this one file.
        let mut disc = check_of(&f.source);
        disc["disc_members"] = serde_json::json!([FileFingerprint::observe(&f.source).unwrap()]);
        let disc = insert(&f, &disc);
        // Current when the preview was bound, then saved again elsewhere.
        let resaved = insert(&f, &check_of(&f.source));
        rebind(&mut f);
        let other = f.temp.path().join("elsewhere.zip");
        std::fs::write(&other, b"other").unwrap();
        f.sql()
            .execute(
                "UPDATE library_dat_identities SET facts_json=?1 WHERE id=?2",
                params![serde_json::to_vec(&check_of(&other)).unwrap(), resaved],
            )
            .unwrap();
        let before: Vec<_> = [stale, disc, resaved]
            .iter()
            .map(|row| stored(&f, *row))
            .collect();
        f.apply().unwrap();
        assert_eq!(
            f.path_id(&f.destination),
            Some(f.id),
            "the game itself moved"
        );
        let after: Vec<_> = [stale, disc, resaved]
            .iter()
            .map(|row| stored(&f, *row))
            .collect();
        assert_eq!(after, before);
        f.reload();
        f.undo().unwrap();
        let undone: Vec<_> = [stale, disc, resaved]
            .iter()
            .map(|row| stored(&f, *row))
            .collect();
        assert_eq!(undone, before);
    }

    #[test]
    fn a_game_with_no_saved_check_gets_none() {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        let count = |f: &Fixture| -> i64 {
            f.sql()
                .query_row("SELECT COUNT(*) FROM library_dat_identities", [], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        f.apply().unwrap();
        assert_eq!(count(&f), 0, "Apply never makes a check");
        f.reload();
        f.undo().unwrap();
        assert_eq!(count(&f), 0, "Undo never makes a check");
    }

    #[test]
    fn a_check_made_stale_after_the_preview_stays_stale() {
        // Same content, but the file changed after the preview (here its
        // permissions, which set a new change time): the check was not
        // valid immediately before the rename, so it is not carried.
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        let row = insert(&f, &check_of(&f.source));
        rebind(&mut f);
        let before = stored(&f, row);
        std::thread::sleep(std::time::Duration::from_millis(20));
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&f.source, std::fs::Permissions::from_mode(0o600)).unwrap();
        f.apply().unwrap();
        assert_eq!(f.path_id(&f.destination), Some(f.id), "the game moved");
        assert_eq!(stored(&f, row), before, "the check was left as it was");
    }

    #[test]
    fn content_changed_after_the_preview_moves_nothing() {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        let row = insert(&f, &check_of(&f.source));
        rebind(&mut f);
        let before = stored(&f, row);
        let modified = std::fs::metadata(&f.source).unwrap().modified().unwrap();
        std::fs::write(&f.source, b"fixture CONTENTS").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&f.source)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(f.apply().is_err() || f.path_id(&f.destination).is_none());
        assert!(f.source.exists() && !f.destination.exists());
        assert_eq!(stored(&f, row), before);
    }

    #[test]
    fn an_interrupted_apply_finished_by_recovery_carries_nothing() {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        let row = insert(&f, &check_of(&f.source));
        rebind(&mut f);
        let before = stored(&f, row);
        f.fault();
        assert!(f.apply().is_err());
        assert!(f.destination.exists());
        assert_eq!(stored(&f, row), before, "the failed commit changed nothing");
        f.clear_fault();
        f.reload();
        f.reconcile();
        assert_eq!(f.tx.state, TransactionState::Applied);
        assert_eq!(f.path_id(&f.destination), Some(f.id));
        assert_eq!(
            stored(&f, row),
            before,
            "recovery cannot prove the moment before the rename: the check stays stale"
        );
        assert_ne!(
            DiscFileState::of(&recorded(&f, row)),
            DiscFileState::Unchanged,
            "and it does not describe the moved file"
        );
    }

    #[test]
    fn an_unverified_check_moves_but_is_never_made_verified() {
        // A saved "no match" result is still a saved result: it follows the
        // file, and its verification state stays exactly what it was.
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        let row = insert(&f, &check_of(&f.source));
        f.sql()
            .execute(
                "UPDATE library_dat_identities SET verification_state='no_match' WHERE id=?1",
                [row],
            )
            .unwrap();
        rebind(&mut f);
        let state = |f: &Fixture| -> String {
            f.sql()
                .query_row(
                    "SELECT verification_state FROM library_dat_identities WHERE id=?1",
                    [row],
                    |r| r.get(0),
                )
                .unwrap()
        };
        f.apply().unwrap();
        assert_eq!(recorded(&f, row).path, f.destination);
        assert_eq!(state(&f), "no_match");
        let count: i64 = f
            .sql()
            .query_row("SELECT COUNT(*) FROM library_dat_identities", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 1, "no check was made");
    }

    #[test]
    fn a_check_made_stale_after_apply_stays_stale_through_undo() {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        let row = insert(&f, &check_of(&f.source));
        rebind(&mut f);
        f.apply().unwrap();
        assert_eq!(recorded(&f, row).path, f.destination);
        assert_eq!(
            DiscFileState::of(&recorded(&f, row)),
            DiscFileState::Unchanged
        );
        // Changed outside EmuWiz after Apply (new change time).
        std::thread::sleep(std::time::Duration::from_millis(20));
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&f.destination, std::fs::Permissions::from_mode(0o600)).unwrap();
        let before = stored(&f, row);
        f.reload();
        assert_eq!(
            f.undo().unwrap().rollback.result,
            crate::dat::rename_apply::RollbackResult::FullyRolledBack
        );
        assert_eq!(f.path_id(&f.source), Some(f.id), "the game went back");
        assert_eq!(stored(&f, row), before, "the stale check did not move");
    }

    #[test]
    fn a_journal_bound_without_checks_reads_and_moves_as_before() {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        let binding = f.tx.entries[0].unknown
            [crate::database::organisation_paths::CATALOGUE_BINDING_KEY]
            .clone();
        assert!(
            binding.get("proofs").is_none(),
            "no field when nothing moves"
        );
        let row = insert(&f, &check_of(&f.source));
        let before = stored(&f, row);
        // The preview was bound before this check existed (as an older
        // journal would be): Apply moves the game and leaves the check.
        f.apply().unwrap();
        assert_eq!(f.path_id(&f.destination), Some(f.id));
        assert_eq!(stored(&f, row), before);
    }

    // Advanced Protection (owner option 1): its engine moves the file, then
    // the catalogue follows with the preview's own sealed binding.
    mod protected {
        use super::*;
        use crate::dat::rom_organisation::protected_catalogue::{
            CatalogueHold, checks_before_protected, complete_protected_catalogue,
            validate_protected_catalogue,
        };

        fn verified(mode: OrganisationMode) -> (Fixture, i64) {
            let mut f = Fixture::new(mode);
            let row = insert(&f, &check_of(&f.source));
            rebind(&mut f);
            (f, row)
        }

        #[test]
        fn the_row_and_its_check_follow_the_protected_rename_and_its_undo() {
            let (f, row) = verified(OrganisationMode::RenameInPlace);
            validate_protected_catalogue(&f.tx, &f.db).unwrap();
            let checked = checks_before_protected(&f.tx, false);
            assert_eq!(checked.values().flatten().collect::<Vec<_>>(), vec![&row]);
            std::fs::rename(&f.source, &f.destination).unwrap();
            let out = complete_protected_catalogue(&f.tx, false, &checked);
            assert_eq!(out.updated, vec![f.destination.clone()]);
            assert!(out.is_consistent());
            assert_eq!(f.path_id(&f.destination), Some(f.id));
            assert_eq!(f.path_id(&f.source), None);
            let moved = recorded(&f, row);
            assert_eq!(moved.path, f.destination);
            assert_eq!(DiscFileState::of(&moved), DiscFileState::Unchanged);
            // Running it again (an interrupted run finished) changes nothing.
            let before = stored(&f, row);
            let again = complete_protected_catalogue(&f.tx, false, &checked);
            assert_eq!(again.updated, vec![f.destination.clone()]);
            assert_eq!(stored(&f, row), before);
            assert_eq!(f.path_id(&f.destination), Some(f.id));
            // Undo: the engine puts the file back, the row and check follow.
            let checked = checks_before_protected(&f.tx, true);
            std::fs::rename(&f.destination, &f.source).unwrap();
            let back = complete_protected_catalogue(&f.tx, true, &checked);
            assert_eq!(back.updated, vec![f.source.clone()]);
            assert_eq!(f.path_id(&f.source), Some(f.id));
            let back = recorded(&f, row);
            assert_eq!(back.path, f.source);
            assert_eq!(DiscFileState::of(&back), DiscFileState::Unchanged);
        }

        #[test]
        fn a_file_the_engine_did_not_move_keeps_its_row() {
            let (f, row) = verified(OrganisationMode::RenameInPlace);
            let before = stored(&f, row);
            let checked = checks_before_protected(&f.tx, false);
            let out = complete_protected_catalogue(&f.tx, false, &checked);
            assert_eq!(out.not_moved, vec![f.source.clone()]);
            assert!(out.updated.is_empty() && out.is_consistent());
            assert_eq!(f.path_id(&f.source), Some(f.id));
            assert_eq!(stored(&f, row), before);
        }

        #[test]
        fn a_different_file_at_the_new_place_changes_nothing() {
            let (f, row) = verified(OrganisationMode::RenameInPlace);
            let before = stored(&f, row);
            let bytes = std::fs::read(&f.source).unwrap();
            std::fs::remove_file(&f.source).unwrap();
            let checked = checks_before_protected(&f.tx, false);
            std::fs::write(&f.destination, bytes).unwrap();
            let out = complete_protected_catalogue(&f.tx, false, &checked);
            assert_eq!(out.needs_review.len(), 1);
            assert!(out.updated.is_empty());
            assert_eq!(f.path_id(&f.source), Some(f.id));
            assert_eq!(f.path_id(&f.destination), None);
            assert_eq!(stored(&f, row), before);
        }

        #[test]
        fn a_changed_library_row_is_a_stale_preview() {
            let (f, _) = verified(OrganisationMode::RenameInPlace);
            f.sql()
                .execute(
                    "UPDATE archives SET size_bytes=size_bytes+1 WHERE id=?1",
                    [f.id],
                )
                .unwrap();
            let refused = validate_protected_catalogue(&f.tx, &f.db).unwrap_err();
            assert!(refused.contains("stale"), "{refused}");
        }

        #[test]
        fn the_hold_keeps_other_writers_out_until_released() {
            let (f, _) = verified(OrganisationMode::RenameInPlace);
            let hold = CatalogueHold::take(f.db.path()).unwrap();
            let other = f.sql();
            other.busy_timeout(std::time::Duration::ZERO).unwrap();
            let write = "UPDATE archives SET size_bytes=size_bytes WHERE id=1";
            assert!(
                other.execute(write, []).is_err(),
                "a writer waits for the hold"
            );
            drop(hold);
            other.execute(write, []).unwrap();
        }

        /// Owner 2026-11-23: the engine moved the file, the library step did
        /// not run (Blue stopped), then a library scan runs.
        fn interrupted(f: &Fixture) -> (PathBuf, PathBuf) {
            use crate::dat::rom_organisation::protected_catalogue::{
                PendingRecord, WORKSPACE_FOLDER, write_record,
            };
            let workspace = f.temp.path().join(WORKSPACE_FOLDER).join("key");
            std::fs::create_dir_all(&workspace).unwrap();
            let record = workspace.join("catalogue-1.json");
            let checked = checks_before_protected(&f.tx, false);
            write_record(
                &record,
                &PendingRecord {
                    version: 1,
                    created_ns: 1,
                    state: "apply_pending".into(),
                    transaction: f.tx.clone(),
                    checked,
                },
            )
            .unwrap();
            std::fs::rename(&f.source, &f.destination).unwrap();
            (workspace, record)
        }

        fn scan(f: &mut Fixture) -> crate::Result<crate::database::ScanPersistSummary> {
            let games = f.temp.path().join("games");
            let config = crate::Config {
                configured_source_roots: Some(vec![games.clone()]),
                source_folders: vec![games],
                mount_root: f.temp.path().join("mount"),
                ratarmount_bin: "ratarmount".into(),
                master_rom_root: None,
            };
            crate::database::scan_and_persist(&mut f.db, &config, "test")
        }

        fn archives(f: &Fixture) -> Vec<(i64, Vec<u8>, Option<String>)> {
            let c = f.sql();
            let mut st = c
                .prepare("SELECT id, absolute_path_cached, last_verified_missing_at FROM archives ORDER BY id")
                .unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        }

        fn state_of(record: &Path) -> String {
            let v: serde_json::Value =
                serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
            v["state"].as_str().unwrap().to_string()
        }

        #[test]
        fn a_rescan_first_finishes_an_interrupted_protected_rename() {
            let (mut f, row) = verified(OrganisationMode::RenameInPlace);
            let rows_before = archives(&f).len();
            let (_, record) = interrupted(&f);
            scan(&mut f).unwrap();
            // The same game entry, at the new name, not missing; no new entry.
            assert_eq!(f.path_id(&f.destination), Some(f.id));
            assert_eq!(f.path_id(&f.source), None);
            assert_eq!(archives(&f).len(), rows_before, "no duplicate entry");
            assert!(
                archives(&f).iter().all(|(_, _, missing)| missing.is_none()),
                "nothing marked missing"
            );
            // Its verified check moved with it, still current.
            let moved = recorded(&f, row);
            assert_eq!(moved.path, f.destination);
            assert_eq!(DiscFileState::of(&moved), DiscFileState::Unchanged);
            assert_eq!(state_of(&record), "applied");
        }

        #[test]
        fn a_rescan_is_refused_when_the_interrupted_rename_cannot_be_proved() {
            let (mut f, row) = verified(OrganisationMode::RenameInPlace);
            let (_, record) = interrupted(&f);
            // Not the file the engine moved: replaced after the move.
            let bytes = std::fs::read(&f.destination).unwrap();
            std::fs::remove_file(&f.destination).unwrap();
            std::fs::write(&f.destination, [bytes.as_slice(), b"x"].concat()).unwrap();
            let before = (archives(&f), stored(&f, row));
            let refused = scan(&mut f).unwrap_err().to_string();
            assert!(refused.contains("Nothing was scanned"), "{refused}");
            // It names the exact game folder and why, and how to resolve it.
            let folder = f.source.parent().unwrap().display().to_string();
            assert!(refused.contains(&folder), "{refused}");
            assert!(
                refused.contains("not at its new place as the same file"),
                "{refused}"
            );
            assert!(
                refused.contains("Let the library rescan these files"),
                "{refused}"
            );
            assert_eq!((archives(&f), stored(&f, row)), before, "nothing changed");
            assert_eq!(state_of(&record), "apply_pending", "kept for review");
            // The reviewed way out, chosen in Advanced Protection: the record
            // is kept (renamed), and the scan then runs, treating the file as
            // moved outside EmuWiz. The old entry keeps its check.
            let reviewed =
                crate::dat::rom_organisation::protected_catalogue::release_for_rescan(&record)
                    .unwrap();
            assert!(reviewed.exists() && !record.exists());
            assert_eq!(state_of(&reviewed), "apply_pending", "evidence unchanged");
            scan(&mut f).unwrap();
            assert!(
                archives(&f)
                    .iter()
                    .any(|(id, _, missing)| *id == f.id && missing.is_some())
            );
            assert!(f.path_id(&f.destination).is_some_and(|id| id != f.id));
            assert!(!stored(&f, row).is_empty(), "the old entry keeps its check");
        }

        #[test]
        fn an_unreadable_record_blocks_the_scan_and_says_where() {
            let (mut f, _) = verified(OrganisationMode::RenameInPlace);
            let workspace = f
                .temp
                .path()
                .join(crate::dat::rom_organisation::protected_catalogue::WORKSPACE_FOLDER)
                .join("key");
            std::fs::create_dir_all(&workspace).unwrap();
            std::fs::write(workspace.join("catalogue-9.json"), b"not json").unwrap();
            let before = archives(&f);
            let refused = scan(&mut f).unwrap_err().to_string();
            assert!(refused.contains("cannot be read"), "{refused}");
            assert!(
                refused.contains(&workspace.display().to_string()),
                "{refused}"
            );
            assert_eq!(archives(&f), before);
        }

        #[test]
        fn a_library_folder_switched_off_does_not_block_the_others() {
            use crate::dat::rom_organisation::protected_catalogue::finish_pending_before_scan;
            let (f, _) = verified(OrganisationMode::RenameInPlace);
            let (_, record) = interrupted(&f);
            std::fs::remove_file(&f.destination).unwrap();
            // A different library folder beside it: not concerned.
            let other = f.temp.path().join("other-library");
            std::fs::create_dir_all(&other).unwrap();
            finish_pending_before_scan([other.as_path()]).unwrap();
            assert_eq!(state_of(&record), "apply_pending");
            assert!(finish_pending_before_scan([f.temp.path().join("games").as_path()]).is_err());
        }

        #[test]
        fn a_rescan_waits_while_advanced_protection_is_working() {
            let (mut f, _) = verified(OrganisationMode::RenameInPlace);
            let (workspace, record) = interrupted(&f);
            let lock = crate::dat::rom_organisation::protected_catalogue::WorkspaceLock::try_take(
                &workspace,
            )
            .unwrap()
            .unwrap();
            let before = archives(&f);
            let refused = scan(&mut f).unwrap_err().to_string();
            assert!(refused.contains("is renaming files"), "{refused}");
            assert_eq!(archives(&f), before);
            drop(lock);
            scan(&mut f).unwrap();
            assert_eq!(f.path_id(&f.destination), Some(f.id));
            assert_eq!(state_of(&record), "applied");
        }
        /// The real recovery engine's enrollment (the same calls the
        /// `--r2-operator` process makes) links an anchor to the file, which
        /// changes its change time and link count. Apply confirms that one
        /// file again (owner approval 2026-11-23); nothing else is accepted.
        mod enrolled {
            use super::*;
            use crate::dat::rename_apply::compact_recovery::{
                controller::RecoveryAction, deployment as d,
            };
            use crate::dat::rom_organisation::protected_catalogue::{
                confirm_enrolled, record_enrollment,
            };
            use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

            struct Enrolled {
                f: Fixture,
                row: i64,
                root: PathBuf,
                state: PathBuf,
                signer: PathBuf,
                workspace: PathBuf,
                operator: RenameTransaction,
            }

            fn hashed_check(path: &Path) -> serde_json::Value {
                let h =
                    crate::identity_source::hashing::hash_file(path, &TrustedRoots::none(), None)
                        .unwrap();
                let mut facts = check_of(path);
                facts["audited_hashes"] = serde_json::json!({
                    "size_bytes": h.fingerprint.size_bytes, "crc32": h.crc32,
                    "md5": h.md5, "sha1": h.sha1, "sha256": null});
                facts["hash_evidence"] = serde_json::json!({
                    "matched_algorithm": "SHA-1", "matched_value": h.sha1,
                    "available_algorithms": ["SHA-1", "MD5", "CRC32"]});
                facts
            }

            /// `None` where the filesystem is not one Advanced Protection
            /// admits (unless `EMUWIZ_R2_REQUIRE_QUALIFIED=1`).
            fn enrolled(record: bool) -> Option<Enrolled> {
                let mut f = Fixture::new(OrganisationMode::RenameInPlace);
                let row = insert(&f, &hashed_check(&f.source));
                rebind(&mut f);
                let root = f.source.parent().unwrap().canonicalize().unwrap();
                if let Err(e) = d::preview_root(&root) {
                    assert_ne!(
                        std::env::var("EMUWIZ_R2_REQUIRE_QUALIFIED").as_deref(),
                        Ok("1"),
                        "{e}"
                    );
                    return None;
                }
                let workspace = f.temp.path().canonicalize().unwrap().join("protection");
                std::fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&workspace)
                    .unwrap();
                let signer = workspace.join("operator");
                let state = workspace.join("state-0");
                let key = d::issuer_init(&signer).unwrap();
                d::provision(
                    &root,
                    &state,
                    &key,
                    "Blue advanced safety operator",
                    "Contract1-I",
                )
                .unwrap();
                let plan = d::plan(&state, &[("Old.zip".into(), "New.zip".into())]).unwrap();
                let bytes = serde_json::to_vec_pretty(&plan).unwrap();
                if record {
                    record_enrollment(&workspace, &f.tx, &plan.transaction_id).unwrap();
                }
                d::enroll(&state, &bytes, &d::plan_confirmation(&bytes).unwrap(), true).unwrap();
                let operator = d::review(&state, RecoveryAction::Apply)
                    .unwrap()
                    .transaction;
                assert_eq!(operator.transaction_id, plan.transaction_id);
                // The anchor is linked: the saved check no longer looks current.
                assert_eq!(std::fs::metadata(&f.source).unwrap().nlink(), 2);
                assert!(matches!(
                    DiscFileState::of(&recorded(&f, row)),
                    DiscFileState::Changed(_)
                ));
                Some(Enrolled {
                    f,
                    row,
                    root,
                    state,
                    signer,
                    workspace,
                    operator,
                })
            }

            fn run(e: &Enrolled, action: RecoveryAction) {
                let review = d::review(&e.state, action).unwrap();
                assert!(review.actionable, "{:?}", review.refusal);
                let grant = d::approve(&e.state, &e.signer, action, &review.confirmation).unwrap();
                assert!(
                    d::execute(&e.state, &grant, action, true)
                        .unwrap()
                        .completed
                );
            }

            fn rows(checked: &std::collections::BTreeMap<usize, Vec<i64>>) -> Vec<i64> {
                checked.values().flatten().copied().collect()
            }

            #[test]
            fn apply_confirms_its_own_enrolled_file_and_the_check_follows_apply_and_undo() {
                let Some(mut e) = enrolled(true) else {
                    return;
                };
                rebind(&mut e.f);
                assert!(rows(&checks_before_protected(&e.f.tx, false)).is_empty());
                assert_eq!(confirm_enrolled(&e.workspace, &e.operator, &e.root), Ok(1));
                assert_eq!(
                    DiscFileState::of(&recorded(&e.f, e.row)),
                    DiscFileState::Unchanged
                );
                // Confirming again (a retried Apply) changes nothing.
                let confirmed = stored(&e.f, e.row);
                assert_eq!(confirm_enrolled(&e.workspace, &e.operator, &e.root), Ok(0));
                assert_eq!(stored(&e.f, e.row), confirmed);
                rebind(&mut e.f);
                validate_protected_catalogue(&e.f.tx, &e.f.db).unwrap();
                let checked = checks_before_protected(&e.f.tx, false);
                assert_eq!(rows(&checked), vec![e.row]);
                run(&e, RecoveryAction::Apply);
                assert!(!e.f.source.exists());
                let out = complete_protected_catalogue(&e.f.tx, false, &checked);
                assert_eq!(out.updated, vec![e.f.destination.clone()]);
                assert!(out.is_consistent());
                let moved = recorded(&e.f, e.row);
                assert_eq!(moved.path, e.f.destination);
                assert_eq!(DiscFileState::of(&moved), DiscFileState::Unchanged);
                assert_eq!(e.f.path_id(&e.f.destination), Some(e.f.id));
                // Undo: the engine puts the file back; the row and check follow.
                let checked = checks_before_protected(&e.f.tx, true);
                assert_eq!(rows(&checked), vec![e.row]);
                run(&e, RecoveryAction::Undo);
                let back = complete_protected_catalogue(&e.f.tx, true, &checked);
                assert_eq!(back.updated, vec![e.f.source.clone()]);
                let back = recorded(&e.f, e.row);
                assert_eq!(back.path, e.f.source);
                assert_eq!(DiscFileState::of(&back), DiscFileState::Unchanged);
                assert_eq!(e.f.path_id(&e.f.source), Some(e.f.id));
                assert_eq!(std::fs::read(&e.f.source).unwrap(), b"fixture contents");
            }

            #[test]
            fn any_other_change_after_enrollment_refuses_and_leaves_the_check_stale() {
                type Change = fn(&Enrolled) -> bool;
                let cases: [(&str, Change, &str); 5] = [
                    (
                        "another hard link",
                        |e| {
                            std::fs::hard_link(&e.f.source, e.f.temp.path().join("extra")).unwrap();
                            true
                        },
                        "hard link other than this operation's recovery anchor",
                    ),
                    (
                        "permissions",
                        |e| {
                            let mode = std::fs::metadata(&e.f.source).unwrap().mode();
                            std::fs::set_permissions(
                                &e.f.source,
                                std::fs::Permissions::from_mode((mode ^ 0o040) & 0o7777),
                            )
                            .unwrap();
                            true
                        },
                        "its permissions changed",
                    ),
                    (
                        "same-size rewrite with the modification time put back",
                        |e| {
                            let modified =
                                std::fs::metadata(&e.f.source).unwrap().modified().unwrap();
                            std::fs::write(&e.f.source, b"Fixture contents").unwrap();
                            std::fs::File::options()
                                .write(true)
                                .open(&e.f.source)
                                .unwrap()
                                .set_modified(modified)
                                .unwrap();
                            true
                        },
                        "its content differs from the content that was prepared",
                    ),
                    (
                        "an extended attribute",
                        |e| {
                            use std::os::unix::ffi::OsStrExt;
                            let path =
                                std::ffi::CString::new(e.f.source.as_os_str().as_bytes()).unwrap();
                            // SAFETY: valid C strings and a 1-byte value.
                            unsafe {
                                libc::lsetxattr(
                                    path.as_ptr(),
                                    c"user.emuwiz-test".as_ptr(),
                                    b"1".as_ptr().cast(),
                                    1,
                                    0,
                                ) == 0
                            }
                        },
                        "its extended attributes",
                    ),
                    (
                        "the game checked again",
                        |e| {
                            let mut facts: serde_json::Value =
                                serde_json::from_slice(&stored(&e.f, e.row)).unwrap();
                            facts["audit_file"]["size_bytes"] = serde_json::json!(1);
                            e.f.sql()
                                .execute(
                                    "UPDATE library_dat_identities SET facts_json=?1 WHERE id=?2",
                                    params![serde_json::to_vec(&facts).unwrap(), e.row],
                                )
                                .unwrap();
                            true
                        },
                        "checked again since it was prepared",
                    ),
                ];
                for (name, change, reason) in cases {
                    let Some(e) = enrolled(true) else {
                        return;
                    };
                    if !change(&e) {
                        eprintln!("skipped {name}: not supported on this filesystem");
                        continue;
                    }
                    let before = stored(&e.f, e.row);
                    let refused =
                        confirm_enrolled(&e.workspace, &e.operator, &e.root).expect_err(name);
                    assert!(refused.contains(reason), "{name}: {refused}");
                    assert!(refused.contains("Nothing was changed"), "{name}: {refused}");
                    assert_eq!(stored(&e.f, e.row), before, "{name}");
                    assert_ne!(
                        DiscFileState::of(&recorded(&e.f, e.row)),
                        DiscFileState::Unchanged,
                        "{name}"
                    );
                    assert!(e.f.source.exists(), "{name}");
                }
            }

            #[test]
            fn an_operation_enrolled_without_a_record_is_not_confirmed() {
                let Some(e) = enrolled(false) else {
                    return;
                };
                let before = stored(&e.f, e.row);
                assert_eq!(confirm_enrolled(&e.workspace, &e.operator, &e.root), Ok(0));
                assert_eq!(stored(&e.f, e.row), before);
                assert!(matches!(
                    DiscFileState::of(&recorded(&e.f, e.row)),
                    DiscFileState::Changed(_)
                ));
            }
        }
    }
}

/// Leaves the fixture's library as a writer that was killed would: part of an
/// uncommitted change in the very same file, and its journal beside it.
fn cut_off_a_write(library: &Path, spare: &Path) -> PathBuf {
    let journal = PathBuf::from(format!("{}-journal", library.display()));
    let writer = Connection::open(library).unwrap();
    writer
        .execute_batch(
            "PRAGMA cache_size=5; BEGIN;
             UPDATE archives SET display_name = hex(randomblob(200000));",
        )
        .unwrap();
    std::fs::copy(library, spare.join("cut-off")).unwrap();
    std::fs::copy(&journal, spare.join("cut-off-journal")).unwrap();
    drop(writer);
    std::fs::copy(spare.join("cut-off"), library).unwrap();
    std::fs::copy(spare.join("cut-off-journal"), &journal).unwrap();
    journal
}

fn repair(library: &Path) -> PathBuf {
    let folder = crate::prepare_journal_recovery(library)
        .unwrap()
        .recovery_dir;
    crate::apply_journal_recovery(library, &folder).unwrap();
    folder
}

/// What the library file is now, with a second name kept for it, or the file
/// that takes its place could get the number of the one that is gone.
fn library_file_kept(f: &Fixture, library: &Path) -> crate::LibraryFile {
    std::fs::hard_link(library, f.temp.path().join("the-first-library-file")).unwrap();
    crate::LibraryFile::at(library).unwrap()
}

/// The library closed, repaired, the repair undone, and repaired again: from
/// then on another file is the library.
fn repair_undo_and_repair_again(f: &mut Fixture) -> PathBuf {
    let library = f.db.path().to_path_buf();
    f.db = crate::Database::open_or_create(f.temp.path().join("other.sqlite3")).unwrap();
    let before = library_file_kept(f, &library);
    cut_off_a_write(&library, f.temp.path());
    let folder = repair(&library);
    crate::undo_journal_recovery(&library, &folder).unwrap();
    repair(&library);
    assert_ne!(crate::LibraryFile::at(&library).unwrap(), before);
    f.db = crate::Database::open_existing(&library).unwrap();
    library
}

#[test]
fn renames_can_be_undone_and_finished_after_a_repair_was_undone() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    repair_undo_and_repair_again(&mut f);
    f.undo().unwrap();
    assert_eq!(f.tx.state, TransactionState::RolledBack);
    assert!(f.source.exists() && !f.destination.exists());
    assert_eq!(f.path_id(&f.source), Some(f.id));

    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.fault();
    assert!(f.apply().is_err());
    f.clear_fault();
    repair_undo_and_repair_again(&mut f);
    f.reload();
    f.reconcile();
    assert_eq!(f.tx.state, TransactionState::Applied);
    assert_eq!(f.path_id(&f.destination), Some(f.id));
}

#[test]
fn renames_can_be_undone_after_a_restore_and_after_its_rollback() {
    for roll_back in [false, true] {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        f.apply().unwrap();
        let library = f.db.path().to_path_buf();
        f.db = crate::Database::open_or_create(f.temp.path().join("other.sqlite3")).unwrap();
        let before = library_file_kept(&f, &library);
        let backup = crate::create_verified_library_backup(&library, "manual")
            .unwrap()
            .backup_path;
        let plan = crate::database::prepare_database_restore(&library, &backup).unwrap();
        let phrase = "RESTORE DATABASE";
        let restored = crate::database::restore_database(&plan, phrase).unwrap();
        if roll_back {
            crate::database::rollback_database_restore(&restored.receipt, phrase).unwrap();
        }
        assert_ne!(crate::LibraryFile::at(&library).unwrap(), before);
        f.db = crate::Database::open_existing(&library).unwrap();
        f.undo().unwrap();
        assert_eq!(f.path_id(&f.source), Some(f.id), "rolled back: {roll_back}");
    }
}

/// A copy somebody else put there is refused, receipts or not.
#[test]
fn a_library_file_emuwiz_did_not_put_there_is_still_refused() {
    for repaired_before in [false, true] {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        f.apply().unwrap();
        let library = f.db.path().to_path_buf();
        if repaired_before {
            repair_undo_and_repair_again(&mut f);
        }
        let foreign = f.temp.path().join("foreign");
        std::fs::copy(&library, &foreign).unwrap();
        std::fs::rename(&library, f.temp.path().join("kept")).unwrap();
        std::fs::rename(&foreign, &library).unwrap();
        let before = std::fs::read(&library).unwrap();
        let entry = &f.tx.entries[0];
        let error = crate::database::organisation_paths::begin(entry, true, false)
            .err()
            .unwrap();
        assert!(error.contains("put the earlier one back"), "{error}");
        assert!(f.undo().is_err());
        assert!(f.destination.exists() && !f.source.exists());
        assert_eq!(std::fs::read(&library).unwrap(), before);
    }
}

/// Even a file EmuWiz put there itself may not arrive during an operation:
/// the change would go to the file that is no longer the library.
#[test]
fn a_library_replaced_during_an_undo_is_noticed() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    let library = f.db.path().to_path_buf();
    let (first, second) = (f.temp.path().join("first"), f.temp.path().join("second"));
    std::fs::hard_link(&library, &first).unwrap();
    repair_undo_and_repair_again(&mut f);
    std::fs::rename(&library, &second).unwrap();
    std::fs::rename(&first, &library).unwrap();
    let undo = crate::database::organisation_paths::begin(&f.tx.entries[0], true, false)
        .unwrap()
        .unwrap();
    std::fs::rename(&library, &first).unwrap();
    std::fs::rename(&second, &library).unwrap();
    let error = undo.commit().unwrap_err();
    assert!(error.contains("identity changed"), "{error}");
}

/// A restart may give a drive another number. Its filesystem's own identity
/// decides then; without one, or with another one, the change is refused.
#[test]
fn a_new_drive_number_is_accepted_only_with_the_same_filesystem() {
    for other_filesystem in [false, true] {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        f.apply().unwrap();
        let sealed = f.tx.entries[0]
            .unknown
            .get_mut(crate::database::organisation_paths::CATALOGUE_BINDING_KEY)
            .unwrap();
        let named = sealed.get("filesystem").is_some();
        let renumber = |device: &mut serde_json::Value| {
            *device = (device.as_u64().unwrap() + 1).into();
        };
        renumber(&mut sealed["device"]);
        for side in ["old", "new"] {
            renumber(&mut sealed[side]["root_identity"]["device"]);
        }
        if other_filesystem && named {
            let byte = &mut sealed["filesystem"]["filesystem_id"][0];
            *byte = (byte.as_u64().unwrap() ^ 1).into();
        }
        let begun =
            crate::database::organisation_paths::begin(&f.tx.entries[0], true, false).map(drop);
        assert_eq!(begun.is_ok(), named && !other_filesystem, "{begun:?}");
    }
}

use crate::dat::rename_apply::drive_number::testing::{record_another_number, recorded_roots};

/// The journal as it would be had the drive had another number at the rename.
/// Whether the filesystem has an identity of its own, which decides.
fn recorded_with_another_number(f: &mut Fixture) -> bool {
    let proves = record_another_number(&mut f.tx.entries[0], 1);
    crate::dat::rename_apply::write_journal(&f.journal(), &f.tx).unwrap();
    proves
}

/// FAT and exFAT give the device number again as the filesystem's id: such
/// an id proves no drive, also where it is the same.
#[test]
fn a_filesystem_id_that_is_only_the_device_number_proves_nothing() {
    use crate::catalogue_health::{SourceRootBinding, own_filesystem_id};
    let sdc1 = [0x21, 0x08, 0, 0, 0, 0, 0, 0];
    let own = [7, 1, 9, 4, 2, 6, 5, 3];
    assert!(!own_filesystem_id(0x0821, &sdc1));
    assert!(!own_filesystem_id(0x0821, &[0; 8]));
    assert!(own_filesystem_id(0x0821, &own));
    let root = |device, filesystem_id: &[u8]| SourceRootBinding {
        device,
        inode: 1,
        filesystem_type: 0x4d44,
        filesystem_id: filesystem_id.to_vec(),
    };
    assert!(!root(0x0821, &sdc1).same_storage(&root(0x0831, &sdc1)));
    assert!(!root(0x0831, &sdc1).same_storage(&root(0x0821, &sdc1)));
    assert!(root(0x0821, &own).same_storage(&root(0x0831, &own)));
}

#[test]
fn a_rename_is_undone_after_its_drive_got_another_number() {
    use std::os::unix::fs::MetadataExt;
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    let named = recorded_with_another_number(&mut f);
    let undone = f.undo();
    assert_eq!(f.source.exists(), named, "{undone:?}");
    assert_eq!(f.destination.exists(), !named);
    if named {
        assert_eq!(f.tx.state, TransactionState::RolledBack);
        assert_eq!(f.path_id(&f.source), Some(f.id));
        // The number of now is on record.
        f.reload();
        let live = std::fs::metadata(&f.source).unwrap().dev();
        assert_eq!(f.tx.entries[0].identity.dev, live);
    }
}

#[test]
fn an_interrupted_rename_is_settled_after_its_drive_got_another_number() {
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.fault();
    assert!(f.apply().is_err());
    f.clear_fault();
    f.reload();
    let named = recorded_with_another_number(&mut f);
    f.reconcile();
    assert_eq!(f.tx.state == TransactionState::Applied, named);
    // The record on disk and the one in hand are the same afterwards.
    f.reconcile();
    if named {
        assert_eq!(f.path_id(&f.destination), Some(f.id));
    }
}

/// Another filesystem at the same place, one without an identity, and a file
/// with other content, even with the same inode, size and time.
#[test]
fn another_number_alone_proves_nothing() {
    for case in ["another filesystem", "no identity", "other content"] {
        let mut f = Fixture::new(OrganisationMode::RenameInPlace);
        f.apply().unwrap();
        recorded_with_another_number(&mut f);
        if case == "other content" {
            let modified = std::fs::metadata(&f.destination)
                .unwrap()
                .modified()
                .unwrap();
            let mut content = std::fs::read(&f.destination).unwrap();
            content[0] ^= 1;
            std::fs::write(&f.destination, content).unwrap();
            let file = std::fs::File::options()
                .write(true)
                .open(&f.destination)
                .unwrap();
            file.set_modified(modified).unwrap();
        } else {
            for root in recorded_roots(&mut f.tx.entries[0]) {
                for byte in root["filesystem_id"].as_array_mut().unwrap() {
                    *byte = if case == "no identity" {
                        0.into()
                    } else {
                        (byte.as_u64().unwrap() ^ 1).into()
                    };
                }
            }
            crate::dat::rename_apply::write_journal(&f.journal(), &f.tx).unwrap();
        }
        let undone = f.undo();
        assert!(f.destination.exists() && !f.source.exists(), "{case}");
        assert_ne!(f.tx.state, TransactionState::RolledBack, "{case}");
        if case != "other content" {
            let error = undone.unwrap_err();
            assert!(error.contains("connect the right one"), "{case}: {error}");
        }
    }
}

/// The rule looks at source folders only, so it costs no reading of games.
#[test]
fn drive_numbers_are_settled_without_looking_at_any_file() {
    use crate::dat::rename_apply::drive_number::take_numbers_now;
    let mut f = Fixture::new(OrganisationMode::RenameInPlace);
    f.apply().unwrap();
    let before = f.tx.clone();
    assert!(!take_numbers_now(&mut f.tx), "the numbers are the same");
    assert_eq!(f.tx, before);
    let named = recorded_with_another_number(&mut f);
    std::fs::rename(&f.destination, f.temp.path().join("away")).unwrap();
    assert_eq!(take_numbers_now(&mut f.tx), named);
    assert_eq!(f.tx == before, named);
}
