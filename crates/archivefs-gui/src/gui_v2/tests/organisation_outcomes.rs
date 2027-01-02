//! Blue verified-game organisation reports only outcomes it can prove. Real
//! core Apply/Undo on disposable files, handed to the real job finisher.
use super::super::CanonicalOrganisationJobKind as Kind;
use super::*;
use crate::rom_organisation_page::RomOrganisationPageState;
use archivefs_core::dat::rename_apply::identity::capture_identity;
use archivefs_core::dat::rename_apply::model::{
    EntryState, RenameTransaction, TransactionEntry, TransactionState,
};
use archivefs_core::dat::rename_apply::preflight::DirectoryPolicy;
use archivefs_core::dat::rename_apply::{
    ApplyError, ApplyExecution, ApplyOutcome, HardConflictMode, apply_transaction,
};
use archivefs_core::safe_read::TrustedRoots;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Writes `<name>.old.bin` and plans its rename to `destination`.
fn entry(root: &Path, name: &str, destination: PathBuf) -> TransactionEntry {
    let source = root.join(format!("{name}.old.bin"));
    fs::write(&source, format!("bytes of {name}")).unwrap();
    TransactionEntry {
        source_path: source.clone(),
        original_basename: format!("{name}.old.bin"),
        proposed_basename: destination
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        destination_path: destination,
        identity: capture_identity(&source).unwrap(),
        operation: Default::default(),
        preflight_passed: false,
        preflight_failures: Vec::new(),
        state: EntryState::Planned,
        failure_reason: None,
        applied_at_unix: None,
        rolled_back_at_unix: None,
        unknown: Default::default(),
    }
}

/// A real journalled core apply of `entries` inside `root`.
fn real_apply(
    root: &Path,
    journal: &Path,
    entries: Vec<TransactionEntry>,
) -> (Result<ApplyOutcome, ApplyError>, RenameTransaction) {
    let approved = entries
        .iter()
        .map(|entry| entry.source_path.to_string_lossy().into_owned())
        .collect();
    let mut transaction = RenameTransaction {
        transaction_id: archivefs_core::dat::rename_apply::journal::new_transaction_id(now()),
        plan_generation: 1,
        classifier_version: Some(
            archivefs_core::dat::classification::CLASSIFIER_VERSION.to_string(),
        ),
        created_at_unix: now(),
        source_scan_root: root.to_string_lossy().into_owned(),
        state: TransactionState::Planned,
        entries,
        created_directories: Vec::new(),
        recovery_resolution: None,
        recovery_resolved_at_unix: None,
        unknown: Default::default(),
    };
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let result = apply_transaction(&mut ApplyExecution {
        transaction: &mut transaction,
        approved_paths: approved,
        current_generation: 1,
        trusted: TrustedRoots::from_paths([root]),
        journal_dir: journal.to_path_buf(),
        hard_conflict_mode: HardConflictMode::AbortAll,
        cancel: &cancel,
        directory_policy: DirectoryPolicy::SameFilesystem,
        allow_symlink_source: false,
    });
    (result, transaction)
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    journal: PathBuf,
}

fn disposable() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap().join("roms");
    let journal = fs::canonicalize(dir.path()).unwrap().join("journal");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&journal).unwrap();
    Fixture {
        _dir: dir,
        root,
        journal,
    }
}

fn reviewed_page(fixture: &Fixture) -> RomOrganisationPageState {
    let mut page = RomOrganisationPageState::default();
    page.configure_for_test(fixture.root.clone(), fixture.journal.clone());
    page.hold_plan_for_test(&fixture.root, "reviewed-source");
    page
}

/// Hands a worker's page state to the real finisher, as the shell does.
fn finish(app: &mut App, kind: Kind, worker: RomOrganisationPageState) -> u64 {
    let id = app
        .activity
        .queue("Organisation", Route::Section(Section::Build), false);
    let generation = app.canonical_organisation_generation;
    app.canonical_organisation_job = Some(super::super::CanonicalOrganisationJob {
        id,
        kind,
        generation,
        input_fingerprint: app.canonical_organisation.input_fingerprint(),
    });
    app.finish_canonical_organisation_job(id, kind, Box::new(worker), generation);
    id
}

/// An app whose page already holds a completed real apply of `names`.
fn applied_app(fixture: &Fixture, names: &[&str]) -> (App, RenameTransaction, u64) {
    let entries = names
        .iter()
        .map(|name| {
            entry(
                &fixture.root,
                name,
                fixture.root.join(format!("{name}.new.bin")),
            )
        })
        .collect();
    let (result, transaction) = real_apply(&fixture.root, &fixture.journal, entries);
    assert!(result.is_ok() && transaction.state == TransactionState::Applied);
    let context = egui::Context::default();
    let mut app = fixture_app(&context);
    let mut worker = reviewed_page(fixture);
    worker.record_apply_result_for_test(result, transaction.clone());
    app.canonical_organisation = reviewed_page(fixture);
    app.equiv.zips.job = Some(u64::MAX);
    let id = finish(&mut app, Kind::Apply, worker);
    // The files moved: what a ZIP check found describes their old places.
    assert!(app.equiv.zips.job.is_none());
    // A complete Apply retires the preview it used: Apply stays off until a
    // fresh preview.
    assert!(!app.canonical_organisation.has_plan_for_test());
    (app, transaction, id)
}

fn fixture_app(context: &egui::Context) -> App {
    super::fixture(context)
}

fn history_state(app: &App, id: &str) -> TransactionState {
    app.canonical_organisation_history
        .iter()
        .find(|item| item.transaction_id == id)
        .expect("the transaction is recorded in History")
        .state
}

/// Whether the page, as rendered, offers its Undo action.
fn page_offers_undo(page: &mut RomOrganisationPageState) -> bool {
    let context = egui::Context::default();
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1400.0, 4000.0),
        )),
        ..Default::default()
    };
    let output = context.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            crate::rom_organisation_page::show_rom_organisation_page(ui, page);
        });
    });
    visible_text(&output, "Roll back this organisation")
}

fn undo(app: &mut App) -> u64 {
    let mut worker = app.canonical_organisation.clone();
    worker.rollback();
    finish(app, Kind::Rollback, worker)
}

#[test]
fn complete_apply_is_reported_as_completed_and_recorded_in_history() {
    let fixture = disposable();
    let (app, transaction, id) = applied_app(&fixture, &["a"]);
    let job = &app.activity.jobs[&id];
    assert_eq!(job.phase, Phase::Complete);
    assert!(
        job.summary.contains("organisation completed"),
        "{}",
        job.summary
    );
    assert_eq!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::Applied
    );
    assert_eq!(
        app.canonical_organisation.applied().unwrap().transaction_id,
        transaction.transaction_id
    );
    assert!(fixture.root.join("a.new.bin").exists());
}

#[test]
fn partial_apply_is_not_success_and_keeps_undo_plan_and_approvals() {
    let fixture = disposable();
    let locked = fixture.root.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(locked.join("probe"), b"x").is_ok() {
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("SKIPPED: directory permissions are not enforced for this user");
        return;
    }
    let entries = vec![
        entry(&fixture.root, "a", fixture.root.join("a.new.bin")),
        entry(&fixture.root, "b", locked.join("b.new.bin")),
    ];
    let (result, transaction) = real_apply(&fixture.root, &fixture.journal, entries);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    // The engine returns Ok for a batch that failed after preflight.
    let summary = &result
        .as_ref()
        .expect("post-preflight failure is Ok")
        .summary;
    assert!(
        summary.applied == 1 && !summary.fully_resolved(),
        "{summary:?}"
    );

    let context = egui::Context::default();
    let mut app = fixture_app(&context);
    app.canonical_organisation = reviewed_page(&fixture);
    let mut worker = reviewed_page(&fixture);
    worker.record_apply_result_for_test(result, transaction.clone());
    let id = finish(&mut app, Kind::Apply, worker);

    let job = &app.activity.jobs[&id];
    assert_eq!(job.phase, Phase::Failed);
    assert!(job.summary.contains("did not complete"), "{}", job.summary);
    assert!(!job.summary.contains("organisation completed"));
    assert!(job.technical.contains("1 failed"), "{}", job.technical);
    assert_eq!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::ApplyFailed
    );
    let page = &app.canonical_organisation;
    assert_eq!(
        page.applied().unwrap().transaction_id,
        transaction.transaction_id
    );
    assert!(page.has_plan_for_test());
    assert_eq!(
        page.approvals_for_test(),
        vec!["reviewed-source".to_string()]
    );
    assert!(fixture.root.join("a.new.bin").exists());
    assert!(fixture.root.join("b.old.bin").exists());
}

#[test]
fn failed_apply_without_changes_says_nothing_was_applied_and_records_nothing() {
    let fixture = disposable();
    let entries = vec![entry(&fixture.root, "a", fixture.root.join("a.new.bin"))];
    let (result, transaction) = real_apply(&fixture.root, &fixture.journal, entries);
    assert!(result.is_ok());
    // A stale plan is refused before any mutation.
    let refused = archivefs_core::dat::rename_apply::ApplyError::StalePlan {
        plan: 1,
        current: 2,
    };
    let mut untouched = transaction.clone();
    for entry in &mut untouched.entries {
        entry.state = EntryState::Planned;
    }
    let context = egui::Context::default();
    let mut app = fixture_app(&context);
    app.canonical_organisation = reviewed_page(&fixture);
    let mut worker = reviewed_page(&fixture);
    worker.record_apply_result_for_test(Err(refused), untouched);
    let id = finish(&mut app, Kind::Apply, worker);
    let job = &app.activity.jobs[&id];
    assert_eq!(job.phase, Phase::Failed);
    assert!(job.summary.contains("stopped safely"), "{}", job.summary);
    assert!(app.canonical_organisation_history.is_empty());
    assert!(app.canonical_organisation.applied().is_none());
    assert!(app.canonical_organisation.has_plan_for_test());
}

#[test]
fn failed_apply_after_changes_keeps_an_undo_handle_and_history() {
    let fixture = disposable();
    let entries = vec![entry(&fixture.root, "a", fixture.root.join("a.new.bin"))];
    let (_, moved) = real_apply(&fixture.root, &fixture.journal, entries);
    // As when a journal write fails after the rename already happened.
    let failure = archivefs_core::dat::rename_apply::ApplyError::Journal("disk full".into());
    let context = egui::Context::default();
    let mut app = fixture_app(&context);
    app.canonical_organisation = reviewed_page(&fixture);
    let mut worker = reviewed_page(&fixture);
    worker.record_apply_result_for_test(Err(failure), moved.clone());
    let id = finish(&mut app, Kind::Apply, worker);
    let job = &app.activity.jobs[&id];
    assert_eq!(job.phase, Phase::Failed);
    assert!(
        job.summary.contains("Some changes may have been made"),
        "{}",
        job.summary
    );
    assert_eq!(
        app.canonical_organisation.applied().unwrap().transaction_id,
        moved.transaction_id
    );
    assert!(
        app.canonical_organisation_history
            .iter()
            .any(|item| item.transaction_id == moved.transaction_id)
    );
    assert!(page_offers_undo(&mut app.canonical_organisation));
}

#[test]
fn complete_undo_is_proven_before_history_is_marked_rolled_back() {
    let fixture = disposable();
    let (mut app, transaction, _) = applied_app(&fixture, &["a"]);
    let id = undo(&mut app);
    let job = &app.activity.jobs[&id];
    assert_eq!(job.phase, Phase::Complete);
    assert!(job.summary.contains("undone safely"), "{}", job.summary);
    assert_eq!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::RolledBack
    );
    assert!(fixture.root.join("a.old.bin").exists());
    assert!(!fixture.root.join("a.new.bin").exists());
    assert!(app.canonical_organisation.applied().is_none());
    // History holds the journal receipt, not just a relabelled state.
    let recorded = app
        .canonical_organisation_history
        .iter()
        .find(|item| item.transaction_id == transaction.transaction_id)
        .unwrap();
    assert!(recorded.is_fully_rolled_back());
    assert!(!page_offers_undo(&mut app.canonical_organisation));
}

#[test]
fn partial_undo_keeps_handle_plan_and_never_marks_history_rolled_back() {
    let fixture = disposable();
    let (mut app, transaction, _) = applied_app(&fixture, &["a", "b"]);
    // A preview made after the Apply: a partial Undo must keep it.
    app.canonical_organisation
        .hold_plan_for_test(&fixture.root, "reviewed-source");
    // Undo reverses b first, then finds a's original name taken.
    let blocker = fixture.root.join("a.old.bin");
    fs::write(&blocker, b"someone else's file").unwrap();

    let id = undo(&mut app);
    let job = &app.activity.jobs[&id];
    assert_eq!(job.phase, Phase::Failed);
    assert!(
        job.summary.contains("Undo did not finish"),
        "{}",
        job.summary
    );
    assert!(!job.summary.contains("undone safely"));
    assert_eq!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::RollbackFailed
    );
    let page = &app.canonical_organisation;
    assert_eq!(
        page.applied().unwrap().transaction_id,
        transaction.transaction_id
    );
    assert!(page.has_plan_for_test());
    assert_eq!(
        page.approvals_for_test(),
        vec!["reviewed-source".to_string()]
    );
    assert!(fixture.root.join("b.old.bin").exists());
    assert!(fixture.root.join("a.new.bin").exists());
    assert_eq!(fs::read(&blocker).unwrap(), b"someone else's file");

    assert!(page_offers_undo(&mut app.canonical_organisation));

    // The blocker still present: the guarded retry changes nothing.
    let again = undo(&mut app);
    assert_eq!(app.activity.jobs[&again].phase, Phase::Failed);
    assert!(
        app.activity.jobs[&again].technical.contains("NOT complete"),
        "{}",
        app.activity.jobs[&again].technical
    );
    assert_ne!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::RolledBack
    );
    assert_eq!(fs::read(&blocker).unwrap(), b"someone else's file");
    assert!(fixture.root.join("a.new.bin").exists());

    // Once the obstruction is gone, Undo retries that file, and only then is
    // History marked rolled back.
    fs::remove_file(&blocker).unwrap();
    let last = undo(&mut app);
    assert_eq!(app.activity.jobs[&last].phase, Phase::Complete);
    assert_eq!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::RolledBack
    );
    assert!(fixture.root.join("a.old.bin").exists());
    assert!(!fixture.root.join("a.new.bin").exists());
    assert!(app.canonical_organisation.applied().is_none());
}

#[test]
fn guarded_undo_refusals_change_nothing_and_keep_the_handle() {
    let fixture = disposable();
    let (mut app, transaction, _) = applied_app(&fixture, &["a"]);

    // Advanced Protection needs its own separate approval.
    let mut worker = app.canonical_organisation.clone();
    worker.select_advanced_protection_for_test(true);
    worker.rollback();
    let id = finish(&mut app, Kind::Rollback, worker);
    assert_eq!(app.activity.jobs[&id].phase, Phase::Failed);
    assert!(
        app.activity.jobs[&id]
            .summary
            .contains("Undo could not finish safely")
    );

    // The organisation folder is unavailable.
    let mut worker = app.canonical_organisation.clone();
    worker.select_advanced_protection_for_test(false);
    worker.clear_root_for_test();
    worker.rollback();
    let id = finish(&mut app, Kind::Rollback, worker);
    assert_eq!(app.activity.jobs[&id].phase, Phase::Failed);
    assert!(app.activity.jobs[&id].technical.contains("not available"));
    // This record is not an Organisation record, so the folder it names is
    // never used in place of a configured one.
    assert!(
        app.activity.jobs[&id]
            .technical
            .contains("did not record an organisation folder"),
        "{}",
        app.activity.jobs[&id].technical
    );
    // The kept handle is still reachable from the page once the folder returns.
    let mut remounted = app.canonical_organisation.clone();
    remounted.configure_for_test(fixture.root.clone(), fixture.journal.clone());
    assert!(page_offers_undo(&mut remounted));

    assert_eq!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::Applied
    );
    assert!(fixture.root.join("a.new.bin").exists());
    assert!(!fixture.root.join("a.old.bin").exists());
    // The guarded page still holds the original handle. Restore its root and
    // standard protection; the earlier refusals are not carried forward.
    app.canonical_organisation
        .configure_for_test(fixture.root.clone(), fixture.journal.clone());
    app.canonical_organisation
        .select_advanced_protection_for_test(false);
    assert_eq!(
        app.canonical_organisation.applied().unwrap().transaction_id,
        transaction.transaction_id
    );
    let id = undo(&mut app);
    assert_eq!(app.activity.jobs[&id].phase, Phase::Complete);
    assert_eq!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::RolledBack
    );
}

#[test]
fn undo_without_a_handle_is_refused_and_history_is_untouched() {
    let fixture = disposable();
    let context = egui::Context::default();
    let mut app = fixture_app(&context);
    app.canonical_organisation = reviewed_page(&fixture);
    let id = undo(&mut app);
    let job = &app.activity.jobs[&id];
    assert_eq!(job.phase, Phase::Failed);
    assert!(
        job.technical.contains("no applied organisation"),
        "{}",
        job.technical
    );
    assert!(app.canonical_organisation_history.is_empty());
}

#[test]
fn a_tampered_journal_quarantines_undo_for_the_session_without_any_write() {
    let fixture = disposable();
    let (mut app, transaction, _) = applied_app(&fixture, &["a", "b"]);
    // 1. A valid partial Undo.
    let blocker = fixture.root.join("a.old.bin");
    fs::write(&blocker, b"someone else's file").unwrap();
    undo(&mut app);
    assert_eq!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::RollbackFailed
    );
    fs::remove_file(&blocker).unwrap();

    // 2. The journal is edited outside this session.
    let path = archivefs_core::dat::rename_apply::journal_path(
        &fixture.journal,
        &transaction.transaction_id,
    )
    .unwrap();
    let mut recorded = archivefs_core::dat::rename_apply::read_journal(&path).unwrap();
    recorded.entries[0].failure_reason = Some("edited elsewhere".into());
    fs::write(&path, serde_json::to_string(&recorded).unwrap()).unwrap();
    let tampered = fs::read(&path).unwrap();

    // 3. Undo is refused.
    let id = undo(&mut app);
    let job = &app.activity.jobs[&id];
    assert_eq!(job.phase, Phase::Failed);
    assert!(
        job.summary.contains("journal changed outside this session"),
        "{}",
        job.summary
    );
    assert!(
        job.technical.contains("journal integrity lost"),
        "{}",
        job.technical
    );
    // 4. The journal is byte-for-byte unchanged and nothing moved.
    assert_eq!(fs::read(&path).unwrap(), tampered);
    assert!(fixture.root.join("a.new.bin").exists());
    assert!(!fixture.root.join("a.old.bin").exists());
    // The handle is quarantined, never offered as an ordinary Undo again, and
    // History keeps the transaction for review.
    let page = &mut app.canonical_organisation;
    assert!(page.applied().is_none());
    assert_eq!(
        page.quarantined_undo().unwrap().transaction_id,
        transaction.transaction_id
    );
    assert!(!page_offers_undo(page));
    assert_eq!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::RollbackFailed
    );

    // History cannot re-enable it by selecting its own id, even though the
    // history copy still equals what was last sealed.
    app.canonical_organisation_history
        .push(marked(transaction.clone()));
    app.select_organisation_transaction(&transaction.transaction_id);
    assert!(app.canonical_organisation.applied().is_none());
    assert!(app.canonical_organisation.quarantined_undo().is_some());
    let refusal = app.canonical_organisation.error().unwrap();
    assert!(refusal.contains("not opened for Undo again"), "{refusal}");
    assert_eq!(fs::read(&path).unwrap(), tampered);

    // 5-6. Undo again in the same session: refused, with no mutation at all.
    let again = undo(&mut app);
    assert_eq!(app.activity.jobs[&again].phase, Phase::Failed);
    assert_eq!(fs::read(&path).unwrap(), tampered);
    assert!(fixture.root.join("a.new.bin").exists());
    assert!(!fixture.root.join("a.old.bin").exists());
    assert_ne!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::RolledBack
    );
}

#[test]
fn a_journal_edited_before_the_first_undo_is_refused_and_quarantined() {
    let fixture = disposable();
    let (mut app, transaction, _) = applied_app(&fixture, &["a"]);
    let path = archivefs_core::dat::rename_apply::journal_path(
        &fixture.journal,
        &transaction.transaction_id,
    )
    .unwrap();
    let mut recorded = archivefs_core::dat::rename_apply::read_journal(&path).unwrap();
    recorded.entries[0].destination_path = fixture.root.join("elsewhere.bin");
    fs::write(&path, serde_json::to_string(&recorded).unwrap()).unwrap();
    let tampered = fs::read(&path).unwrap();
    for _ in 0..2 {
        let id = undo(&mut app);
        assert_eq!(app.activity.jobs[&id].phase, Phase::Failed);
        assert_eq!(fs::read(&path).unwrap(), tampered);
        assert!(fixture.root.join("a.new.bin").exists());
        assert!(!fixture.root.join("a.old.bin").exists());
        assert_eq!(
            history_state(&app, &transaction.transaction_id),
            TransactionState::Applied
        );
        assert!(!page_offers_undo(&mut app.canonical_organisation));
    }
    assert_eq!(
        app.canonical_organisation
            .quarantined_undo()
            .unwrap()
            .transaction_id,
        transaction.transaction_id
    );
}

/// A fake process table holding one older EmuWiz for this thread only.
fn older_emuwiz_running() -> tempfile::TempDir {
    let table = tempfile::tempdir().unwrap();
    let process = table.path().join("4000020");
    fs::create_dir_all(&process).unwrap();
    std::os::unix::fs::symlink("/opt/old-build/emuwiz", process.join("exe")).unwrap();
    fs::write(
        process.join("stat"),
        "4000020 (emuwiz) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 31 0 0",
    )
    .unwrap();
    archivefs_core::dat::rename_apply::writer_gate::set_process_root_for_this_thread(Some(
        table.path().to_path_buf(),
    ));
    table
}

#[test]
fn an_older_emuwiz_disables_organisation_and_undo_without_any_change() {
    let fixture = disposable();
    let (mut app, transaction, _) = applied_app(&fixture, &["a"]);
    let path = archivefs_core::dat::rename_apply::journal_path(
        &fixture.journal,
        &transaction.transaction_id,
    )
    .unwrap();
    let before = fs::read(&path).unwrap();
    let _table = older_emuwiz_running();

    let context = egui::Context::default();
    let output = context.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            crate::rom_organisation_page::show_rom_organisation_page(
                ui,
                &mut app.canonical_organisation,
            );
        });
    });
    assert!(visible_text(&output, "Organising and Undo are disabled"));

    let id = undo(&mut app);
    archivefs_core::dat::rename_apply::writer_gate::set_process_root_for_this_thread(None);
    let job = &app.activity.jobs[&id];
    assert_eq!(job.phase, Phase::Failed);
    assert!(
        job.technical
            .contains("another EmuWiz that could write to this library's folders is running"),
        "{}",
        job.technical
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(fixture.root.join("a.new.bin").exists());
    // Not a journal problem: the handle is kept, not set aside.
    assert!(app.canonical_organisation.quarantined_undo().is_none());
    assert!(app.canonical_organisation.applied().is_some());
    // Once the older build has gone, the same Undo runs.
    let id = undo(&mut app);
    assert_eq!(app.activity.jobs[&id].phase, Phase::Complete);
}

// --- History's Undo by transaction id: page-level refusals ----------------

/// A sealed catalogue marker, so the record is shaped like an Organisation
/// record. Opening it still needs the journal's own seal and exact match.
fn marked(mut transaction: RenameTransaction) -> RenameTransaction {
    for entry in &mut transaction.entries {
        entry
            .unknown
            .insert("organisation_catalogue_v1".into(), serde_json::json!({}));
    }
    transaction
}

/// An app holding a completed real apply into a folder inside the library
/// folder. A real Organisation journal also carries a catalogue binding,
/// which these journalled fixtures cannot have, so the page is told to
/// assume the record is an Organisation one (see the seam's own comment);
/// the gate itself is covered in the refusal tests with the seam unset.
fn organised_app(fixture: &Fixture, names: &[&str]) -> (App, RenameTransaction) {
    let entries = names
        .iter()
        .map(|name| {
            entry(
                &fixture.root,
                name,
                fixture.root.join("sorted").join(format!("{name}.new.bin")),
            )
        })
        .collect();
    fs::create_dir_all(fixture.root.join("sorted")).unwrap();
    crate::rom_organisation_page::ASSUME_ORGANISATION_RECORD_FOR_TEST.with(|flag| flag.set(true));
    let (result, transaction) = real_apply(&fixture.root, &fixture.journal, entries);
    assert!(
        result.is_ok() && transaction.state == TransactionState::Applied,
        "{result:?} {:?} {:?}",
        transaction.state,
        transaction
            .entries
            .iter()
            .map(|entry| (&entry.preflight_failures, &entry.failure_reason))
            .collect::<Vec<_>>()
    );
    let context = egui::Context::default();
    let mut app = fixture_app(&context);
    let mut worker = reviewed_page(fixture);
    worker.record_apply_result_for_test(result, transaction.clone());
    app.canonical_organisation = reviewed_page(fixture);
    finish(&mut app, Kind::Apply, worker);
    (app, transaction)
}

/// Undo with no folder configured; returns the job.
fn undo_without_a_folder(app: &mut App) -> u64 {
    let mut worker = app.canonical_organisation.clone();
    worker.clear_root_for_test();
    worker.rollback();
    finish(app, Kind::Rollback, worker)
}

/// Release finding F2 / backlog O1 (owner approval 2026-12-04): with no
/// folder configured, Undo recovers through the folder the transaction
/// recorded, once that folder is verified.
#[test]
fn undo_without_a_configured_folder_recovers_through_the_verified_recorded_folder() {
    let fixture = disposable();
    let (mut app, transaction) = organised_app(&fixture, &["a", "b"]);
    assert_eq!(
        crate::rom_organisation_page::recorded_organisation_root(&transaction),
        Ok(fixture.root.clone())
    );
    // An Undo that was stopped: one game back, the other caught on its way.
    let mut stopped = transaction.clone();
    stopped.entries[0].state = EntryState::RolledBack;
    stopped.entries[1].state = EntryState::RollingBack;
    assert_eq!(
        crate::rom_organisation_page::recorded_organisation_root(&stopped),
        Ok(fixture.root.clone())
    );
    stopped.entries[1].identity.ino += 1;
    assert!(
        crate::rom_organisation_page::recorded_organisation_root(&stopped).is_err(),
        "another file proves nothing"
    );
    let id = undo_without_a_folder(&mut app);
    assert_eq!(
        app.activity.jobs[&id].phase,
        Phase::Complete,
        "{}",
        app.activity.jobs[&id].technical
    );
    assert_eq!(
        history_state(&app, &transaction.transaction_id),
        TransactionState::RolledBack
    );
    for name in ["a", "b"] {
        assert_eq!(
            fs::read_to_string(fixture.root.join(format!("{name}.old.bin"))).unwrap(),
            format!("bytes of {name}")
        );
        assert!(
            !fixture
                .root
                .join("sorted")
                .join(format!("{name}.new.bin"))
                .exists()
        );
    }
}

/// The same Undo is refused, and nothing moves, when the recorded folder
/// cannot be trusted: reached through a link, a folder inside it replaced by
/// a link leading out, or the moved file no longer the journalled file (a
/// different drive mounted there, or a replaced copy).
#[test]
fn undo_without_a_configured_folder_refuses_an_unsafe_recorded_folder() {
    use crate::rom_organisation_page::recorded_organisation_root as recorded;
    let refused = |app: &mut App, fixture: &Fixture, moved: &Path, wanted: &str| {
        let id = undo_without_a_folder(app);
        let job = &app.activity.jobs[&id];
        assert_eq!(job.phase, Phase::Failed);
        assert!(job.technical.contains("not available"), "{}", job.technical);
        assert!(
            job.technical.contains("Nothing was undone"),
            "{}",
            job.technical
        );
        assert!(job.technical.contains(wanted), "{}", job.technical);
        assert!(moved.exists(), "the moved file stays where it is");
        assert!(
            !fixture.root.join("a.old.bin").exists(),
            "nothing is put back"
        );
        assert!(
            app.canonical_organisation.applied().is_some(),
            "Undo is kept"
        );
    };

    // The recorded folder is now a link to somewhere else.
    let fixture = disposable();
    let (mut app, transaction) = organised_app(&fixture, &["a"]);
    let elsewhere = fixture.root.with_file_name("elsewhere");
    fs::rename(&fixture.root, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &fixture.root).unwrap();
    assert!(recorded(&transaction).is_err());
    refused(
        &mut app,
        &fixture,
        &elsewhere.join("sorted/a.new.bin"),
        "reached through a link",
    );

    // A folder inside it was replaced by a link that leads outside.
    let fixture = disposable();
    let (mut app, transaction) = organised_app(&fixture, &["a"]);
    let outside = fixture.root.with_file_name("outside");
    fs::rename(fixture.root.join("sorted"), &outside).unwrap();
    std::os::unix::fs::symlink(&outside, fixture.root.join("sorted")).unwrap();
    assert!(recorded(&transaction).is_err());
    refused(
        &mut app,
        &fixture,
        &outside.join("a.new.bin"),
        "leads outside the recorded folder",
    );

    // The file at the recorded place is not the journalled file, as when a
    // different drive is mounted at the same path.
    let fixture = disposable();
    let (mut app, transaction) = organised_app(&fixture, &["a"]);
    let moved = fixture.root.join("sorted/a.new.bin");
    let aside = fixture.root.join("sorted/a.aside");
    fs::rename(&moved, &aside).unwrap();
    fs::copy(&aside, &moved).unwrap();
    assert!(recorded(&transaction).is_err());
    refused(&mut app, &fixture, &moved, "no longer the same file");

    // A record that is not an Organisation record, a path outside the
    // folder, and a folder that is not a full path are all refused.
    crate::rom_organisation_page::ASSUME_ORGANISATION_RECORD_FOR_TEST.with(|flag| flag.set(false));
    let fixture = disposable();
    let (_, plain) = real_apply(
        &fixture.root,
        &fixture.journal,
        vec![entry(&fixture.root, "a", fixture.root.join("a.new.bin"))],
    );
    assert!(recorded(&plain).is_err(), "not an organisation transaction");
    let organised = marked(plain);
    assert_eq!(recorded(&organised), Ok(fixture.root.clone()));
    let mut outside = organised.clone();
    outside.entries[0].destination_path = fixture.journal.join("a.new.bin");
    assert!(recorded(&outside).is_err(), "a path outside the folder");
    let mut dotted = organised.clone();
    dotted.entries[0].destination_path = fixture.root.join("../journal/a.new.bin");
    assert!(recorded(&dotted).is_err(), "a path that climbs out");
    let mut relative = organised;
    relative.source_scan_root = "roms".into();
    assert!(recorded(&relative).is_err(), "not a full path");
}

#[test]
fn history_selection_of_a_wrong_id_or_unsealed_record_keeps_the_held_handle_and_says_which() {
    let fixture = disposable();
    let (mut app, held, _) = applied_app(&fixture, &["a"]);
    // A record History shows whose journal does not exist or does not verify.
    let mut elsewhere = marked(held.clone());
    elsewhere.transaction_id =
        archivefs_core::dat::rename_apply::journal::new_transaction_id(now() + 5);
    let before = fs::read(
        archivefs_core::dat::rename_apply::journal_path(&fixture.journal, &held.transaction_id)
            .unwrap(),
    )
    .unwrap();
    app.canonical_organisation_history.push(elsewhere.clone());
    app.select_organisation_transaction(&elsewhere.transaction_id);
    let page = &app.canonical_organisation;
    assert_eq!(page.applied().unwrap().transaction_id, held.transaction_id);
    let error = page.error().expect("a refusal is explained");
    assert!(error.contains("Nothing was changed"), "{error}");
    assert!(
        error.contains(&held.transaction_id),
        "the page says which transaction Undo still belongs to: {error}"
    );
    assert_eq!(
        fs::read(
            archivefs_core::dat::rename_apply::journal_path(&fixture.journal, &held.transaction_id)
                .unwrap()
        )
        .unwrap(),
        before,
        "the held journal is untouched"
    );
    assert!(fixture.root.join("a.new.bin").exists());
}

#[test]
fn history_selection_of_a_foreign_record_is_refused_even_when_it_looks_organised() {
    let fixture = disposable();
    let (mut app, held, _) = applied_app(&fixture, &["a"]);
    // The held journal is a real sealed record, but unmarked: selecting it as
    // an Organisation record must be refused, not adopted.
    app.canonical_organisation_history.clear();
    app.canonical_organisation_history
        .push(marked(held.clone()));
    app.select_organisation_transaction(&held.transaction_id);
    let error = app.canonical_organisation.error().unwrap();
    assert!(
        error.contains("not a ROM Organisation") || error.contains("no longer matches"),
        "{error}"
    );
    assert_eq!(
        app.canonical_organisation.applied().unwrap().transaction_id,
        held.transaction_id
    );
}

#[test]
fn history_selection_never_replaces_an_unresolved_handle() {
    let fixture = disposable();
    let locked = fixture.root.join("locked");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(locked.join("probe"), b"x").is_ok() {
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!("SKIPPED: directory permissions are not enforced for this user");
        return;
    }
    let entries = vec![
        entry(&fixture.root, "a", fixture.root.join("a.new.bin")),
        entry(&fixture.root, "b", locked.join("b.new.bin")),
    ];
    let (result, transaction) = real_apply(&fixture.root, &fixture.journal, entries);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    let context = egui::Context::default();
    let mut app = fixture_app(&context);
    app.canonical_organisation = reviewed_page(&fixture);
    let mut worker = reviewed_page(&fixture);
    worker.record_apply_result_for_test(result, transaction.clone());
    finish(&mut app, Kind::Apply, worker);
    let held = app.canonical_organisation.applied().unwrap().clone();

    let mut other = marked(held.clone());
    other.transaction_id =
        archivefs_core::dat::rename_apply::journal::new_transaction_id(now() + 9);
    app.canonical_organisation_history.push(other.clone());
    app.select_organisation_transaction(&other.transaction_id);
    let page = &app.canonical_organisation;
    assert_eq!(page.applied().unwrap().transaction_id, held.transaction_id);
    let error = page.error().unwrap();
    assert!(error.contains("still needs recovery"), "{error}");
    assert!(error.contains(&held.transaction_id), "{error}");
    assert!(page.has_plan_for_test(), "the reviewed plan is kept");
}

#[test]
fn history_selection_waits_for_a_running_organisation_job() {
    let fixture = disposable();
    let (mut app, held, _) = applied_app(&fixture, &["a"]);
    app.canonical_organisation_history
        .push(marked(held.clone()));
    let id = app
        .activity
        .queue("Organisation", Route::Section(Section::Build), false);
    let generation = app.canonical_organisation_generation;
    app.canonical_organisation_job = Some(super::super::CanonicalOrganisationJob {
        id,
        kind: Kind::Rollback,
        generation,
        input_fingerprint: app.canonical_organisation.input_fingerprint(),
    });
    app.select_organisation_transaction(&held.transaction_id);
    assert!(app.notice.is_some());
    assert!(app.canonical_organisation.error().is_none());
}

// --- End to end: a real database-bound Organisation, restart, History -----

/// A real catalogue-bound Organisation Apply on disposable files and a
/// disposable SQLite catalogue, through the same core entry points the page
/// uses. Returns the catalogue path, the archive id and the applied record.
fn bound_organisation_apply(
    fixture: &Fixture,
) -> (
    PathBuf,
    i64,
    PathBuf,
    PathBuf,
    ApplyOutcome,
    RenameTransaction,
) {
    use archivefs_core::dat::rom_organisation as org;
    use archivefs_core::platform::identity::{
        PlatformIdentityConfidence, PlatformIdentityEvidence, PlatformIdentityResolution,
        PlatformIdentitySource,
    };
    let root = fixture.root.clone();
    let incoming = root.join("incoming");
    fs::create_dir_all(&incoming).unwrap();
    let source = incoming.join("Old.zip");
    fs::write(&source, b"fixture contents").unwrap();
    let db_path = fixture.journal.parent().unwrap().join("catalogue.sqlite3");
    let mut db = archivefs_core::Database::open_or_create(&db_path).unwrap();
    db.register_source_folders(std::slice::from_ref(&root))
        .unwrap();
    let folder = db.list_source_folders().unwrap()[0].id;
    let archive = archivefs_core::Archive::from_path_in_root(&source, &root).unwrap();
    let id = db
        .upsert_archive(folder, &root, &archive)
        .unwrap()
        .archive_id;
    let candidate = org::OrganisationCandidate {
        source_path: source.clone(),
        resolution: PlatformIdentityResolution::Resolved {
            generation: 1,
            platform: "PSP".into(),
            display_name: archivefs_core::platform::display_name_for("PSP").to_string(),
            confidence: PlatformIdentityConfidence::High,
            evidence: vec![PlatformIdentityEvidence {
                platform: "PSP".into(),
                source: PlatformIdentitySource::Manual,
                confidence: PlatformIdentityConfidence::High,
                generation: 1,
                detail: "test evidence".into(),
            }],
        },
        canonical_name: Some("New.zip".into()),
        content_classification: None,
        original_metadata: Default::default(),
    };
    let mode = org::OrganisationMode::RenameInPlace;
    let mut plan = org::build_organisation_plan(&org::OrganisationPlanRequest {
        master_root: &root,
        mode,
        content_policy: archivefs_core::dat::classification::ContentSelectionPolicy::AllEntries,
        candidates: std::slice::from_ref(&candidate),
        generation: 1,
        unknown_folder: None,
        preferred_folders: None,
        link_target_roots: None,
    });
    org::prepare_organisation_catalogue(&mut plan, &db).unwrap();
    let approved: std::collections::BTreeSet<String> =
        [source.to_string_lossy().into_owned()].into();
    let mut transaction = org::build_organisation_transaction(&plan, &approved, 1).unwrap();
    let destination = transaction.entries[0].destination_path.clone();
    let outcome = org::apply_organisation_transaction(
        &mut transaction,
        &approved,
        1,
        TrustedRoots::from_paths([root.clone()]),
        &fixture.journal,
        &std::sync::atomic::AtomicBool::new(false),
        mode,
        &root,
        &db,
    )
    .expect("the bound organisation applies");
    assert_eq!(outcome.transaction.state, TransactionState::Applied);
    (db_path, id, source, destination, outcome, transaction)
}

/// Restart: a new app and a fresh page that hold nothing in memory; History
/// is rebuilt only from the sealed journals on disk.
fn restarted_app(fixture: &Fixture) -> App {
    let context = egui::Context::default();
    let mut app = fixture_app(&context);
    app.canonical_organisation = reviewed_page(fixture);
    match super::super::backend::load_repair_history(&fixture.journal, &[]) {
        super::super::backend::Payload::RepairHistory { organisations, .. } => {
            app.canonical_organisation_history = organisations.into();
        }
        _ => unreachable!("load_repair_history returns the history payload"),
    }
    app
}

#[test]
fn history_selection_never_discards_a_clean_handle_history_cannot_reopen() {
    let fixture = disposable();
    let (_db, _archive, _source, _destination, _outcome, selectable) =
        bound_organisation_apply(&fixture);
    let id = selectable.transaction_id.clone();
    let mut app = restarted_app(&fixture);

    let entries = vec![entry(
        &fixture.root,
        "held",
        fixture.root.join("held.new.bin"),
    )];
    let (result, transaction) = real_apply(&fixture.root, &fixture.journal, entries);
    let mut worker = reviewed_page(&fixture);
    worker.record_apply_result_for_test(result, transaction);
    finish(&mut app, Kind::Apply, worker);
    let held = app.canonical_organisation.applied().unwrap().clone();
    assert_ne!(held.transaction_id, id);
    assert!(!archivefs_core::dat::rom_organisation::is_organisation_transaction(&held));
    assert!(archivefs_core::dat::rom_organisation::undo_blocker(&held).is_none());

    app.select_organisation_transaction(&id);
    let page = &app.canonical_organisation;
    assert_eq!(page.applied().unwrap().transaction_id, held.transaction_id);
    let error = page.error().unwrap();
    assert!(error.contains(&held.transaction_id), "{error}");
    assert!(error.contains("Nothing was changed"), "{error}");
}

#[test]
fn a_bound_organisation_is_selected_by_its_history_row_after_a_restart_and_undone_safely() {
    use super::super::history_view::{HistorySources, build_entries};
    let fixture = disposable();
    let (db_path, archive_id, source, destination, outcome, transaction) =
        bound_organisation_apply(&fixture);
    let id = transaction.transaction_id.clone();
    assert!(destination.exists() && !source.exists());

    // Create, in a first session, through the real finisher.
    {
        let context = egui::Context::default();
        let mut app = fixture_app(&context);
        app.canonical_organisation = reviewed_page(&fixture);
        let mut worker = reviewed_page(&fixture);
        worker.record_apply_result_for_test(Ok(outcome), transaction.clone());
        finish(&mut app, Kind::Apply, worker);
        assert_eq!(history_state(&app, &id), TransactionState::Applied);
    } // session closed

    // Restart: nothing is held in memory.
    let mut app = restarted_app(&fixture);
    assert!(app.canonical_organisation.applied().is_none());
    let rows = build_entries(
        &HistorySources {
            quarantine: &[],
            playing_library: &[],
            organisation: &app.canonical_organisation_history,
            mame: &[],
            evidence: &[],
        },
        None,
    );
    let row = rows.iter().find(|row| row.transaction_id == id).unwrap();
    assert!(row.handoff.selects_organisation);
    assert_eq!(row.handoff.label, "Open Undo in Rename Games");
    assert_eq!(row.handoff.route, Route::RenameGames);

    // The History click selects exactly that row's transaction.
    app.select_organisation_transaction(&row.transaction_id);
    let page = &mut app.canonical_organisation;
    assert!(page.error().is_none(), "{:?}", page.error());
    assert_eq!(page.applied().unwrap().transaction_id, id);
    assert!(page_offers_undo(page));

    // Undo restores the original file and the catalogue association.
    let job = undo(&mut app);
    assert_eq!(app.activity.jobs[&job].phase, Phase::Complete);
    assert_eq!(fs::read(&source).unwrap(), b"fixture contents");
    assert!(!destination.exists());
    let db = archivefs_core::Database::open_or_create(&db_path).unwrap();
    assert_eq!(
        db.find_archive_id_by_absolute_path(&source).unwrap(),
        Some(archive_id)
    );
    assert_eq!(
        db.find_archive_id_by_absolute_path(&destination).unwrap(),
        None
    );
    assert_eq!(history_state(&app, &id), TransactionState::RolledBack);
    assert!(app.canonical_organisation.applied().is_none());

    // Another restart: the finished Undo is a status, not a Roll back button.
    let mut again = restarted_app(&fixture);
    again.select_organisation_transaction(&id);
    let page = &mut again.canonical_organisation;
    assert!(page.applied().is_none());
    assert!(page.error().is_none(), "{:?}", page.error());
    assert!(page.result_complete());
    assert!(
        page.result_message().unwrap().contains("already undone"),
        "{:?}",
        page.result_message()
    );
    assert!(!page_offers_undo(page));
}

/// Owner 2026-12-04: Undo works on History itself, with no hand-off to
/// Quick Rename. History → Preview undo → Confirm → result on the row, by
/// the Organisation page's own Undo job, and the library is read again.
#[test]
fn history_undoes_an_organisation_itself_and_marks_its_row() {
    use super::super::history_view::ORGANISATION_UNDO_CONFIRM;
    let fixture = disposable();
    let (db_path, archive_id, source, destination, outcome, transaction) =
        bound_organisation_apply(&fixture);
    let id = transaction.transaction_id.clone();
    {
        let context = egui::Context::default();
        let mut app = fixture_app(&context);
        app.canonical_organisation = reviewed_page(&fixture);
        let mut worker = reviewed_page(&fixture);
        worker.record_apply_result_for_test(Ok(outcome), transaction.clone());
        finish(&mut app, Kind::Apply, worker);
    }
    let mut app = restarted_app(&fixture);
    let context = egui::Context::default();
    let size = [1290.0, 850.0];

    // The confirmation is drawn on History, naming what goes back.
    app.go(Route::Section(Section::History));
    super::frame(&context, &mut app, size);
    app.history_view.confirm_undo = Some(id.clone());
    // A new window is measured on its first frame and drawn on the next.
    super::frame(&context, &mut app, size);
    let output = super::frame(&context, &mut app, size);
    assert_eq!(app.history_view.confirm_undo.as_ref(), Some(&id));
    assert!(visible_text(&output, ORGANISATION_UNDO_CONFIRM));
    assert!(visible_text(&output, "Nothing changes until you confirm"));
    assert_eq!(app.router.current, Route::Section(Section::History));
    assert!(destination.exists() && !source.exists());
    // While what followed the rename is still read, it says so and waits.
    let waits = super::super::history_follow::READING_FOR_UNDO;
    assert!(!visible_text(&output, waits));
    let reader = app.history_follow.hold_for_test();
    super::frame(&context, &mut app, size);
    let output = super::frame(&context, &mut app, size);
    assert!(visible_text(&output, waits));
    // The reader stops without an answer: Undo is free, and says that what
    // goes back with the games is not known.
    let unknown = super::super::history_follow::NOT_KNOWN_FOR_UNDO;
    assert!(!visible_text(&output, unknown));
    app.history_follow.forget_for_test();
    drop(reader);
    super::frame(&context, &mut app, size);
    let output = super::frame(&context, &mut app, size);
    assert!(!visible_text(&output, waits));
    assert!(visible_text(&output, unknown));

    // Confirming starts the page's own Undo job and stays on History.
    app.history_view.confirm_undo = None;
    app.undo_organisation_from_history(&id);
    assert_eq!(app.history_view.notice, None);
    let job = app.history_view.undo_attempts[&id];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while app.canonical_organisation_job.is_some() {
        assert!(std::time::Instant::now() < deadline, "Undo did not finish");
        // The test frame only draws; results are collected by the poll the
        // running app makes before each frame.
        app.poll(&context);
        super::frame(&context, &mut app, size);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        app.activity.jobs[&job].phase,
        Phase::Complete,
        "{}",
        app.activity.jobs[&job].technical
    );
    assert_eq!(app.router.current, Route::Section(Section::History));
    assert_eq!(history_state(&app, &id), TransactionState::RolledBack);
    assert_eq!(fs::read(&source).unwrap(), b"fixture contents");
    assert!(!destination.exists());
    let db = archivefs_core::Database::open_or_create(&db_path).unwrap();
    assert_eq!(
        db.find_archive_id_by_absolute_path(&source).unwrap(),
        Some(archive_id)
    );

    // A second Undo of the same row changes nothing and says why.
    app.undo_organisation_from_history(&id);
    assert!(app.canonical_organisation_job.is_none());
    assert!(app.history_view.notice.is_some());
    assert_eq!(fs::read(&source).unwrap(), b"fixture contents");
}

#[test]
fn history_undo_waits_for_a_running_organisation_job() {
    let fixture = disposable();
    let (mut app, held, _) = applied_app(&fixture, &["a"]);
    app.canonical_organisation_history
        .push(marked(held.clone()));
    let id = app
        .activity
        .queue("Organisation", Route::Section(Section::Build), false);
    let generation = app.canonical_organisation_generation;
    app.canonical_organisation_job = Some(super::super::CanonicalOrganisationJob {
        id,
        kind: Kind::Apply,
        generation,
        input_fingerprint: app.canonical_organisation.input_fingerprint(),
    });
    app.undo_organisation_from_history(&held.transaction_id);
    assert!(
        app.history_view
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("still running"))
    );
    assert!(
        !app.history_view
            .undo_attempts
            .contains_key(&held.transaction_id)
    );
    assert!(fixture.root.join("a.new.bin").exists());
}

/// After a bulk Apply the in-memory library is read again, so the Library and
/// Game Details show the renamed files instead of "file not found" until a
/// restart.
#[test]
fn an_apply_asks_for_the_library_to_be_read_again() {
    let fixture = disposable();
    let context = egui::Context::default();
    let mut app = fixture_app(&context);
    assert!(!app.game_rename.reload_pending);
    let (applied, _, _) = {
        let entries = vec![entry(&fixture.root, "a", fixture.root.join("a.new.bin"))];
        let (result, transaction) = real_apply(&fixture.root, &fixture.journal, entries);
        let mut worker = reviewed_page(&fixture);
        worker.record_apply_result_for_test(result, transaction.clone());
        app.canonical_organisation = reviewed_page(&fixture);
        let id = finish(&mut app, Kind::Apply, worker);
        (app.game_rename.reload_pending, transaction, id)
    };
    assert!(applied, "the library must be reloaded after an Apply");
}

/// History says "Renamed 2 games with 1 folder and 1 save (approved in Mr
/// Wizzy's chat)" in plain words, not "Moved 3 files", for a rename that also
/// renamed a game's own folder and carried a save.
#[test]
fn history_describes_a_rename_with_folder_and_saves_in_plain_words() {
    use archivefs_core::dat::rename_apply::model::RECREATE_SOURCE_DIR_KEY;
    use archivefs_core::dat::rom_organisation::game_rename::{
        APPROVAL_SURFACE_KEY, SAVE_ENTRY_KEY,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut folder_game = entry(root, "a", root.join("New A").join("a.bin"));
    folder_game.unknown.insert(
        RECREATE_SOURCE_DIR_KEY.into(),
        serde_json::json!(root.display().to_string()),
    );
    folder_game
        .unknown
        .insert(APPROVAL_SURFACE_KEY.into(), "assistant_chat".into());
    let mut plain_game = entry(root, "b", root.join("b2.bin"));
    let mut save = entry(root, "c", root.join("c2.srm"));
    save.unknown
        .insert(SAVE_ENTRY_KEY.into(), serde_json::json!(true));
    for moved in [&mut folder_game, &mut plain_game, &mut save] {
        moved.state = EntryState::Applied;
    }
    let transaction = RenameTransaction {
        transaction_id: "t".into(),
        plan_generation: 1,
        classifier_version: None,
        created_at_unix: 0,
        source_scan_root: root.to_string_lossy().into_owned(),
        state: TransactionState::Applied,
        entries: vec![folder_game, plain_game, save],
        created_directories: Vec::new(),
        recovery_resolution: None,
        recovery_resolved_at_unix: None,
        unknown: Default::default(),
    };
    assert_eq!(
        super::super::history_view::renamed_games_text(&transaction).as_deref(),
        Some("Renamed 2 games with 1 folder and 1 save (approved in Mr Wizzy's chat)")
    );
    // CHRONOS J2 2026-12-25: a rename that never finished never says "Renamed".
    let mut unfinished = transaction.clone();
    unfinished.state = TransactionState::Applying;
    assert_eq!(
        super::super::history_view::renamed_games_text(&unfinished).as_deref(),
        Some("Rename of 2 games with 1 folder and 1 save (approved in Mr Wizzy's chat)")
    );
}

/// An Undo that paused (library busy) and was then finished from Rename Games
/// must not leave History saying "Latest Undo attempt - Needs attention" or
/// Activity counting a job that needs attention: the Undo did finish.
#[test]
fn an_undo_finished_from_rename_games_settles_the_paused_attempt() {
    use super::super::activity::{CancelPolicy, Phase};
    let context = egui::Context::default();
    let mut app = super::fixture(&context);
    let paused = app.activity.queue_with(
        "Undoing game organisation",
        Route::Section(Section::History),
        CancelPolicy::NotCancellable,
    );
    app.activity.start(paused);
    app.activity.finish(
        paused,
        "Undo paused because your library was busy loading.".into(),
        Some("database is locked".into()),
    );
    app.history_view.undo_attempts.insert("tx-1".into(), paused);
    app.history_view
        .undo_attempts
        .insert("tx-other".into(), paused + 1000);
    assert_eq!(
        app.activity.failed(),
        1,
        "the paused attempt needs attention"
    );

    // Finishing the Undo from Rename Games records which transaction it undid.
    app.rename_rule.undone_transactions.push("tx-1".into());
    app.settle_earlier_undo_attempts();

    assert_eq!(
        app.activity.failed(),
        0,
        "nothing is left needing attention"
    );
    assert_eq!(app.activity.jobs[&paused].phase, Phase::Superseded);
    assert!(
        app.activity.jobs[&paused]
            .summary
            .contains("finished from Rename Games"),
        "{}",
        app.activity.jobs[&paused].summary
    );
    assert!(!app.history_view.undo_attempts.contains_key("tx-1"));
    assert!(
        app.history_view.undo_attempts.contains_key("tx-other"),
        "another entry's attempt is untouched"
    );
    assert!(app.rename_rule.undone_transactions.is_empty());
}

/// A job that is still running, or that failed for another reason on a
/// different transaction, is never settled by an unrelated Undo.
#[test]
fn settling_only_resolves_failed_attempts() {
    use super::super::activity::{CancelPolicy, Phase};
    let context = egui::Context::default();
    let mut app = super::fixture(&context);
    let running = app.activity.queue_with(
        "Undoing game organisation",
        Route::Section(Section::History),
        CancelPolicy::NotCancellable,
    );
    app.activity.start(running);
    app.history_view
        .undo_attempts
        .insert("tx-1".into(), running);
    app.rename_rule.undone_transactions.push("tx-1".into());
    app.settle_earlier_undo_attempts();
    assert_eq!(
        app.activity.jobs[&running].phase,
        Phase::Running,
        "a running Undo is left alone"
    );
}

/// Another entry's Undo that really failed keeps needing attention, with its
/// own text, when an unrelated Undo finishes from Rename Games.
#[test]
fn finishing_one_undo_leaves_another_entrys_failed_attempt_needing_attention() {
    use super::super::activity::{CancelPolicy, Phase};
    let context = egui::Context::default();
    let mut app = super::fixture(&context);
    let failed_attempt = |app: &mut super::super::App, transaction: &str, reason: &str| {
        let job = app.activity.queue_with(
            "Undoing game organisation",
            Route::Section(Section::History),
            CancelPolicy::NotCancellable,
        );
        app.activity.start(job);
        app.activity
            .finish(job, reason.into(), Some("technical detail".into()));
        app.history_view
            .undo_attempts
            .insert(transaction.into(), job);
        job
    };
    let finished_later = failed_attempt(&mut app, "tx-1", "Undo paused: library busy.");
    let unrelated = failed_attempt(&mut app, "tx-2", "Undo could not finish safely.");
    assert_eq!(app.activity.failed(), 2);

    app.rename_rule.undone_transactions.push("tx-1".into());
    app.settle_earlier_undo_attempts();

    assert_eq!(app.activity.jobs[&finished_later].phase, Phase::Superseded);
    assert_eq!(app.activity.jobs[&unrelated].phase, Phase::Failed);
    assert_eq!(
        app.activity.jobs[&unrelated].summary,
        "Undo could not finish safely."
    );
    assert_eq!(app.activity.jobs[&unrelated].technical, "technical detail");
    assert_eq!(
        app.activity.failed(),
        1,
        "only the unrelated one still counts"
    );
    assert_eq!(app.history_view.undo_attempts.get("tx-2"), Some(&unrelated));
    assert!(!app.history_view.undo_attempts.contains_key("tx-1"));
}
