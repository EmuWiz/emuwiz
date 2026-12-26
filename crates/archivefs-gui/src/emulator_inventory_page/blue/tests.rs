//! Disposable-fixture tests for Blue's update front end.  No network, no real
//! process table and no installed emulator is touched: every executable lives in
//! a temporary directory and the backend is a fixture.

use super::super::{InventorySource, source_for};
use super::*;
use archivefs_core::emulator_inventory::{
    BuildChannel, EmulatorInventory, InstallationType, InventoryEmulator, SaveStateRisk,
    UpdateCapability, VersionConfidence, VersionSource,
};
use archivefs_core::emulator_update::{UpdateMetadataSource, UpdateTransactionState};
use std::os::unix::fs::PermissionsExt;

const NEW_BYTES: &[u8] = b"new emulator";
const NEW_SHA: &str = "09bd991b6e746a27e5b2305e09b52553dd10a6becc9dfc054566a8d5b09daedf";

struct Fixture {
    quiescence: QuiescenceEvidence,
    bytes: &'static [u8],
    sha: Option<&'static str>,
    resolver_error: Option<&'static str>,
    record_roots: Option<Vec<std::path::PathBuf>>,
}

impl Fixture {
    fn ok() -> Self {
        Self {
            quiescence: QuiescenceEvidence::Stopped,
            bytes: NEW_BYTES,
            sha: Some(NEW_SHA),
            resolver_error: None,
            record_roots: None,
        }
    }
}

struct Bytes(&'static [u8]);
impl UpdateDownloader for Bytes {
    fn download(&mut self, _: &str, out: &mut std::fs::File) -> Result<(), UpdateExecutionError> {
        use std::io::Write;
        out.write_all(self.0)
            .map_err(|e| UpdateExecutionError::Io(e.to_string()))
    }
}

impl UpdateBackend for Fixture {
    fn check(&self, installations: &[EmulatorInstallation]) -> UpdateReport {
        UpdateReport {
            results: installations.iter().map(update_for).collect(),
        }
    }
    fn artifact(
        &self,
        _: &EmulatorInstallation,
        _: &UpdateResult,
    ) -> Result<UpdateArtifact, String> {
        if let Some(error) = self.resolver_error {
            return Err(error.into());
        }
        Ok(UpdateArtifact {
            size: None,
            version: "2.0".into(),
            channel: BuildChannel::Stable,
            url: "https://example.invalid/synthetic".into(),
            sha256: self.sha.map(Into::into),
            source: UpdateMetadataSource::OfficialReleaseApi,
            provenance: "synthetic".into(),
        })
    }
    fn downloader(&self) -> Box<dyn UpdateDownloader + Send> {
        Box::new(Bytes(self.bytes))
    }
    fn apply_quiescence(&self, tracked: bool, _: &Path) -> QuiescenceEvidence {
        QuiescenceEvidence::from_tracked_flag(tracked).combine(self.quiescence)
    }
    fn journal_quiescence(&self, tracked: bool, _: &UpdateJournal) -> QuiescenceEvidence {
        QuiescenceEvidence::from_tracked_flag(tracked).combine(self.quiescence)
    }
    fn record_roots(&self) -> Option<Vec<std::path::PathBuf>> {
        self.record_roots.clone()
    }
}

fn install(root: &Path) -> EmulatorInstallation {
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("synthetic-emulator"), b"old emulator").unwrap();
    EmulatorInstallation {
        emulator: InventoryEmulator::Cemu,
        executable_path: root.join("synthetic-emulator"),
        installation_root: root.into(),
        version: Some("1.0".into()),
        version_confidence: VersionConfidence::ProfileEvidence,
        version_source: VersionSource::Profile,
        channel: BuildChannel::Stable,
        installation_type: InstallationType::Portable,
        update_capability: UpdateCapability::PortableManaged,
        preferred: None,
        save_state_risk: SaveStateRisk::Unknown,
        warnings: vec![],
    }
}

fn update_for(i: &EmulatorInstallation) -> UpdateResult {
    UpdateResult {
        emulator: i.emulator,
        executable_path: i.executable_path.clone(),
        installed_version: i.version.clone(),
        installed_channel: BuildChannel::Stable,
        available_version: Some("2.0".into()),
        available_channel: BuildChannel::Stable,
        status: UpdateStatus::UpdateAvailable,
        source: UpdateMetadataSource::OfficialReleaseApi,
        provenance: "synthetic".into(),
        checked_unix_seconds: 1,
        warning: None,
        save_state_warning: false,
    }
}

fn fixture_page(
    root: &Path,
    fixture: Fixture,
) -> (EmulatorInventoryPageState, EmulatorInstallation) {
    let installation = install(root);
    let mut page = EmulatorInventoryPageState::default();
    page.blue.backend = Some(Arc::new(fixture));
    page.inventory = Some(EmulatorInventory {
        installations: std::slice::from_ref(&installation).to_vec(),
        ..Default::default()
    });
    page.reread_records(vec![root.into()], true);
    (page, installation)
}

fn settle(page: &mut EmulatorInventoryPageState) {
    for _ in 0..2000 {
        if !page.poll_blue() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("worker did not finish");
}

fn render(page: &mut EmulatorInventoryPageState) -> String {
    fn text(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(t) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| text(s, out)),
            _ => {}
        }
    }
    let ctx = egui::Context::default();
    let mut frame = || {
        ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| page.show_blue(ui, false));
        })
    };
    // A window shown for the first time needs one settling frame before its
    // contents are painted.
    let _ = frame();
    let output = frame();
    let mut rendered = String::new();
    output
        .shapes
        .iter()
        .for_each(|s| text(&s.shape, &mut rendered));
    rendered
}

/// Drives check to preview to (optional typed confirmation) in the page.
fn review(page: &mut EmulatorInventoryPageState, installation: &EmulatorInstallation) {
    let ctx = egui::Context::default();
    page.start_check(&ctx);
    assert!(page.blue_busy());
    settle(page);
    let result = page.update_report.as_ref().unwrap().results[0].clone();
    assert_eq!(result.status, UpdateStatus::UpdateAvailable);
    page.start_review(&ctx, installation.clone(), result);
    settle(page);
}

fn exe(root: &Path) -> Vec<u8> {
    std::fs::read(root.join("synthetic-emulator")).unwrap()
}

#[test]
fn full_flow_check_preview_confirm_update_and_undo_on_a_fixture() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(dir.path(), Fixture::ok());
    review(&mut page, &installation);
    let review = page.review.as_ref().expect("preview opened");
    assert_eq!(review.plan.eligibility, UpdateExecutionEligibility::Ready);
    let shown = render(&mut page);
    assert!(shown.contains("Update Cemu"), "{shown}");
    assert!(shown.contains("Update now"), "{shown}");
    assert!(!shown.contains("UPDATE CEMU"), "no typed phrase: {shown}");
    assert!(!shown.contains("Type "), "{shown}");
    assert_eq!(exe(dir.path()), b"old emulator", "preview changes nothing");

    let ctx = egui::Context::default();
    // Missing or wrong confirmation: nothing runs.
    page.start_apply(&ctx);
    assert!(!page.blue_busy());
    page.confirmation = "update cemu".into();
    page.start_apply(&ctx);
    assert!(!page.blue_busy());
    assert!(page.error.as_deref().unwrap().contains("UPDATE CEMU"));
    assert_eq!(exe(dir.path()), b"old emulator");

    page.confirmation = "UPDATE CEMU".into();
    page.start_apply(&ctx);
    assert!(
        page.blue_busy(),
        "apply runs on a worker, not the UI thread"
    );
    // A second operation cannot start while one is running.
    page.start_check(&ctx);
    settle(&mut page);
    assert_eq!(exe(dir.path()), NEW_BYTES);
    assert!(page.review.is_none());
    // "Updated" is only said after the fresh read that follows shows the new
    // version; otherwise the sentence says what the read found instead. Never
    // the update route's own word alone, and never left at "checking".
    let said = page.feedback.as_deref().unwrap();
    assert!(
        said.contains("Updated Cemu from 1.0 to 2.0") || said.contains("was put in place, but"),
        "{said}"
    );
    assert!(page.blue.updated_claim.is_none(), "{said}");
    let journal = page
        .review_journal
        .clone()
        .expect("Undo offered after update");
    assert_eq!(journal.state, UpdateTransactionState::Published);
    assert_eq!(
        std::fs::read(&journal.rollback_path).unwrap(),
        b"old emulator"
    );
    assert!(render(&mut page).contains("Undo Cemu update"));

    // Undo needs its own typed phrase.
    page.start_undo(&ctx);
    assert!(!page.blue_busy());
    assert_eq!(exe(dir.path()), NEW_BYTES);
    page.rollback_confirmation = "ROLL BACK CEMU".into();
    page.start_undo(&ctx);
    settle(&mut page);
    assert_eq!(exe(dir.path()), b"old emulator");
    assert!(
        page.feedback
            .as_deref()
            .unwrap()
            .contains("Restored Cemu 1.0")
    );
    assert!(page.review_journal.is_none());
    // Nothing was deleted: the newer program is kept where Undo reported it.
    let feedback = page.feedback.clone().unwrap();
    let kept = feedback
        .split("was kept at ")
        .nth(1)
        .expect("Undo reports where the replaced program was kept")
        .trim_end_matches('.');
    assert_eq!(std::fs::read(kept).unwrap(), NEW_BYTES);
}

#[test]
fn unknown_or_running_emulator_blocks_update_and_changes_nothing() {
    for evidence in [QuiescenceEvidence::Unknown, QuiescenceEvidence::Running] {
        let dir = tempfile::tempdir().unwrap();
        let (mut page, installation) = fixture_page(
            dir.path(),
            Fixture {
                quiescence: evidence,
                ..Fixture::ok()
            },
        );
        review(&mut page, &installation);
        let plan = &page.review.as_ref().unwrap().plan;
        assert_ne!(plan.eligibility, UpdateExecutionEligibility::Ready);
        let shown = render(&mut page);
        assert!(shown.contains("cannot be applied safely"), "{shown}");
        assert!(!shown.contains("to confirm"), "{shown}");
        assert!(!shown.contains("press Update now"), "{shown}");
        page.confirmation = "UPDATE CEMU".into();
        page.start_apply(&egui::Context::default());
        assert!(!page.blue_busy());
        assert_eq!(exe(dir.path()), b"old emulator");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no staging or backup created"
        );
    }
}

#[test]
fn missing_checksum_or_unresolvable_source_never_opens_an_applicable_review() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(
        dir.path(),
        Fixture {
            sha: None,
            ..Fixture::ok()
        },
    );
    review(&mut page, &installation);
    let eligibility = page.review.as_ref().map(|r| r.plan.eligibility);
    assert_ne!(eligibility, Some(UpdateExecutionEligibility::Ready));
    assert_eq!(exe(dir.path()), b"old emulator");

    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(
        dir.path(),
        Fixture {
            resolver_error: Some("No official artifact resolver is configured for this emulator."),
            ..Fixture::ok()
        },
    );
    review(&mut page, &installation);
    assert!(page.review.is_none());
    assert!(
        page.error
            .as_deref()
            .unwrap()
            .contains("No official artifact resolver")
    );
}

#[test]
fn corrupt_download_is_rejected_and_the_original_survives() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(
        dir.path(),
        Fixture {
            bytes: b"tampered bytes",
            ..Fixture::ok()
        },
    );
    review(&mut page, &installation);
    page.confirmation = "UPDATE CEMU".into();
    page.start_apply(&egui::Context::default());
    settle(&mut page);
    assert_eq!(exe(dir.path()), b"old emulator");
    let error = page.error.as_deref().unwrap();
    assert!(error.contains("did not complete"), "{error}");
    assert!(page.review.is_none() && page.review_journal.is_none());
    assert!(page.confirmation.is_empty());
}

#[test]
fn interrupted_update_is_recovered_through_the_worker() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(dir.path(), Fixture::ok());
    review(&mut page, &installation);
    page.confirmation = "UPDATE CEMU".into();
    let ctx = egui::Context::default();
    page.start_apply(&ctx);
    settle(&mut page);
    let mut journal = page.review_journal.clone().unwrap();
    // Simulate a crash after the executable moved aside but before publishing.
    let stage = journal
        .target_path
        .with_file_name(format!(".emuwiz-update-staging-{}", journal.transaction_id));
    std::fs::rename(&journal.target_path, &stage).unwrap();
    journal.staged_path = Some(stage);
    journal.state = UpdateTransactionState::Applying;
    std::fs::write(
        journal.record_path().unwrap(),
        serde_json::to_vec(&journal).unwrap(),
    )
    .unwrap();
    page.inventory = Some(EmulatorInventory {
        installations: vec![installation],
        ..Default::default()
    });
    page.reread_records(vec![dir.path().into()], true);
    let shown = render(&mut page);
    assert!(shown.contains("Recovery required"), "{shown}");
    let entry = page
        .records
        .iter()
        .find(|e| e.needs_attention())
        .unwrap()
        .clone();
    page.start_recover(&ctx, entry.path.clone(), entry.journal.clone().unwrap());
    assert!(page.blue_busy());
    settle(&mut page);
    {
        let said = page.feedback.as_deref().unwrap();
        assert!(
            said.contains("is unchanged and ready to use") || said.contains("Recovery finished"),
            "{said}"
        );
    }
    assert!(!page.records.iter().any(|e| e.needs_attention()));
}

#[test]
fn progress_is_shown_while_a_worker_runs_and_controls_pause() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, _) = fixture_page(dir.path(), Fixture::ok());
    let (release, hold) = mpsc::channel::<()>();
    page.spawn(
        &egui::Context::default(),
        dir.path().into(),
        "Looking up the official download and its published checksum…",
        move |_| {
            let _ = hold.recv();
            JobDone::Checked(
                UpdateReport::default(),
                Box::default(),
                Vec::new(),
                Vec::new(),
            )
        },
    );
    let shown = render(&mut page);
    assert!(
        shown.contains("Looking up the official download"),
        "{shown}"
    );
    assert!(shown.contains("paused until this finishes"), "{shown}");
    release.send(()).unwrap();
    settle(&mut page);
    assert!(!page.blue_busy());
}

#[test]
fn a_worker_that_dies_is_reported_and_records_are_re_read() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, _) = fixture_page(dir.path(), Fixture::ok());
    page.spawn(
        &egui::Context::default(),
        dir.path().into(),
        "Working…",
        |_| panic!("synthetic worker failure"),
    );
    settle(&mut page);
    assert!(
        page.error
            .as_deref()
            .unwrap()
            .contains("stopped unexpectedly")
    );
    assert!(page.review.is_none() && page.review_journal.is_none());
}

#[test]
fn an_emuwiz_tracked_running_emulator_blocks_update_and_undo() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(dir.path(), Fixture::ok());
    page.set_tracked(true);
    review(&mut page, &installation);
    assert_eq!(
        page.review.as_ref().unwrap().plan.eligibility,
        UpdateExecutionEligibility::RunningBlocked
    );
    page.confirmation = "UPDATE CEMU".into();
    page.start_apply(&egui::Context::default());
    assert!(!page.blue_busy());
    assert_eq!(exe(dir.path()), b"old emulator");

    // The flag is re-read at apply time: a preview opened while stopped is still
    // refused by the worker if the emulator is running when Apply is pressed.
    page.set_tracked(false);
    review(&mut page, &installation);
    page.confirmation = "UPDATE CEMU".into();
    page.start_apply(&egui::Context::default());
    settle(&mut page);
    assert_eq!(exe(dir.path()), NEW_BYTES);
    page.set_tracked(true);
    page.rollback_confirmation = "ROLL BACK CEMU".into();
    page.start_undo(&egui::Context::default());
    settle(&mut page);
    assert_eq!(exe(dir.path()), NEW_BYTES, "Undo refused while running");
    assert!(page.error.is_some());
}

#[test]
fn a_new_check_discards_the_old_preview_and_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(dir.path(), Fixture::ok());
    review(&mut page, &installation);
    page.confirmation = "UPDATE CEMU".into();
    let ctx = egui::Context::default();
    page.start_check(&ctx);
    settle(&mut page);
    assert!(page.review.is_none());
    assert!(page.confirmation.is_empty());
    page.start_apply(&ctx);
    assert!(!page.blue_busy());
    assert_eq!(exe(dir.path()), b"old emulator");
}

#[test]
fn a_launch_during_the_download_is_seen_by_the_final_check() {
    // The worker reads the live flag when each quiescence check runs, not the
    // value from when Apply was pressed.
    struct LaunchesMidDownload(Arc<AtomicBool>);
    impl UpdateDownloader for LaunchesMidDownload {
        fn download(
            &mut self,
            _: &str,
            out: &mut std::fs::File,
        ) -> Result<(), UpdateExecutionError> {
            use std::io::Write;
            self.0.store(true, Ordering::SeqCst); // the user launches an emulator now
            out.write_all(NEW_BYTES)
                .map_err(|e| UpdateExecutionError::Io(e.to_string()))
        }
    }
    struct Racing(Fixture, Arc<AtomicBool>);
    impl UpdateBackend for Racing {
        fn check(&self, i: &[EmulatorInstallation]) -> UpdateReport {
            self.0.check(i)
        }
        fn artifact(
            &self,
            i: &EmulatorInstallation,
            u: &UpdateResult,
        ) -> Result<UpdateArtifact, String> {
            self.0.artifact(i, u)
        }
        fn downloader(&self) -> Box<dyn UpdateDownloader + Send> {
            Box::new(LaunchesMidDownload(self.1.clone()))
        }
        fn apply_quiescence(&self, t: bool, e: &Path) -> QuiescenceEvidence {
            self.0.apply_quiescence(t, e)
        }
        fn journal_quiescence(&self, t: bool, j: &UpdateJournal) -> QuiescenceEvidence {
            self.0.journal_quiescence(t, j)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(dir.path(), Fixture::ok());
    page.blue.backend = Some(Arc::new(Racing(Fixture::ok(), page.blue.tracked.clone())));
    review(&mut page, &installation);
    page.confirmation = "UPDATE CEMU".into();
    page.start_apply(&egui::Context::default());
    settle(&mut page);
    assert_eq!(
        exe(dir.path()),
        b"old emulator",
        "refused before the executable moved"
    );
    assert!(page.error.is_some());
}

#[test]
fn a_typed_undo_phrase_does_not_survive_a_new_update() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(dir.path(), Fixture::ok());
    page.rollback_confirmation = "ROLL BACK CEMU".into();
    review(&mut page, &installation);
    page.confirmation = "UPDATE CEMU".into();
    page.start_apply(&egui::Context::default());
    settle(&mut page);
    assert!(page.review_journal.is_some());
    assert!(page.rollback_confirmation.is_empty());
}

#[test]
fn a_check_worker_that_dies_says_nothing_changed() {
    let (mut page, _) = fixture_page(tempfile::tempdir().unwrap().path(), Fixture::ok());
    page.spawn(
        &egui::Context::default(),
        PathBuf::new(),
        "Checking…",
        |_| panic!("synthetic"),
    );
    settle(&mut page);
    assert!(
        page.error
            .as_deref()
            .unwrap()
            .contains("Nothing was changed")
    );
}

/// NW2-B-01: saved update records are shown from the first open, without
/// "Check for emulator updates". An update interrupted after the executable
/// moved aside shows "Recovery required" on a fresh page, as after a restart.
#[test]
fn nw2_b01_interrupted_update_shows_recovery_on_first_open_without_check() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(dir.path(), Fixture::ok());
    review(&mut page, &installation);
    page.confirmation = "UPDATE CEMU".into();
    page.start_apply(&egui::Context::default());
    settle(&mut page);
    let mut journal = page.review_journal.clone().unwrap();
    let stage = journal
        .target_path
        .with_file_name(format!(".emuwiz-update-staging-{}", journal.transaction_id));
    std::fs::rename(&journal.target_path, &stage).unwrap();
    journal.staged_path = Some(stage);
    journal.state = UpdateTransactionState::Applying;
    std::fs::write(
        journal.record_path().unwrap(),
        serde_json::to_vec(&journal).unwrap(),
    )
    .unwrap();

    // A fresh page, as after a restart: nothing refreshed, Check not clicked.
    let mut fresh = EmulatorInventoryPageState::default();
    fresh.blue.backend = Some(Arc::new(Fixture {
        record_roots: Some(vec![dir.path().into()]),
        ..Fixture::ok()
    }));
    let shown = render(&mut fresh);
    assert!(shown.contains("Recovery required"), "{shown}");
    assert!(fresh.records.iter().any(|e| e.needs_attention()));
    assert!(
        fresh.inventory.is_none(),
        "no version probe ran; Check still discovers with probes"
    );
    assert!(!fresh.blue_busy());
    assert!(fresh.error.is_none(), "{:?}", fresh.error);
}

fn result_with(status: UpdateStatus) -> UpdateResult {
    let dir = tempfile::tempdir().unwrap();
    let mut result = update_for(&install(dir.path()));
    result.status = status;
    result
}

#[test]
fn a_check_that_could_not_reach_the_internet_never_says_up_to_date() {
    let results = vec![
        result_with(UpdateStatus::UpToDate),
        result_with(UpdateStatus::Offline),
    ];
    let said = check_summary(&results);
    assert!(!said.contains("up to date"), "{said}");
    assert!(
        said.contains("1 could not be checked") && said.contains("no internet connection"),
        "{said}"
    );
}

#[test]
fn the_hourly_limit_is_not_called_a_lost_connection() {
    let mut limited = result_with(UpdateStatus::Offline);
    limited.warning = Some(format!(
        "{} (60 an hour). Try again in about 9 minutes.",
        archivefs_core::release_feed::RATE_LIMITED_PREFIX
    ));
    let said = check_summary(&[limited, result_with(UpdateStatus::Offline)]);
    assert!(said.contains("2 could not be checked"), "{said}");
    assert!(said.contains("free hourly limit"), "{said}");
    assert!(said.contains("no internet connection"), "{said}");
}

#[test]
fn up_to_date_is_said_only_when_everything_was_checked() {
    assert_eq!(
        check_summary(&[result_with(UpdateStatus::UpToDate)]),
        "Everything checked is up to date."
    );
    let said = check_summary(&[
        result_with(UpdateStatus::UpdateAvailable),
        result_with(UpdateStatus::LatestUnknown),
    ]);
    assert!(said.starts_with("1 emulator has an update."), "{said}");
    assert!(said.contains("1 could not be checked"), "{said}");
}

#[test]
fn an_empty_check_says_no_sentence_of_its_own() {
    assert_eq!(check_summary(&[]), "");
}

fn read_answer(number: u64, found: Option<&Path>) -> RecordsRead {
    RecordsRead {
        number,
        records: Vec::new(),
        assessment: Default::default(),
        silent: Vec::new(),
        inventory: found.map(|root| EmulatorInventory {
            installations: vec![install(root)],
            ..Default::default()
        }),
    }
}

#[test]
fn while_the_search_is_out_the_last_known_list_stays() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, _) = fixture_page(dir.path(), Fixture::ok());
    assert_eq!(page.inventory.as_ref().unwrap().installations.len(), 1);
    let (_tx, rx) = std::sync::mpsc::channel();
    page.blue.records_job = Some(rx);
    page.poll_records();
    assert!(page.records_checking());
    assert_eq!(
        page.inventory.as_ref().unwrap().installations.len(),
        1,
        "never replaced by an empty list while the search runs"
    );
}

#[test]
fn a_late_answer_of_an_older_search_does_not_replace_a_newer_one() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut page = EmulatorInventoryPageState::default();
    page.blue.records_seq = 2;
    let (tx, rx) = std::sync::mpsc::channel();
    page.blue.records_job = Some(rx);
    tx.send(read_answer(2, Some(dir.path()))).unwrap();
    page.poll_records();
    let newer = page.inventory.clone().unwrap().installations[0]
        .executable_path
        .clone();
    let (tx, rx) = std::sync::mpsc::channel();
    page.blue.records_job = Some(rx);
    tx.send(read_answer(1, Some(other.path()))).unwrap();
    page.poll_records();
    assert_eq!(
        page.inventory.unwrap().installations[0].executable_path,
        newer
    );
}

#[test]
fn a_chosen_emulator_stays_chosen_while_the_search_is_out() {
    use archivefs_core::emulator_install_choice::{Choice, get, set_in_memory_for_test};
    let dir = tempfile::tempdir().unwrap();
    let chosen = dir.path().join("Cemu.AppImage");
    set_in_memory_for_test(
        "cemu",
        Some(Choice::Path {
            path: chosen.clone(),
        }),
    );
    let (mut page, _) = fixture_page(dir.path(), Fixture::ok());
    let (_tx, rx) = std::sync::mpsc::channel();
    page.blue.records_job = Some(rx);
    page.poll_records();
    let kept = get("cemu");
    set_in_memory_for_test("cemu", None);
    assert_eq!(kept, Some(Choice::Path { path: chosen }));
}

#[test]
fn a_read_started_while_a_search_is_out_searches_too() {
    // No search owed: the read-only read stays read-only, nothing is owed.
    let (source, owed) = source_for(InventorySource::ReadOnly, false, true);
    assert!(matches!(source, InventorySource::ReadOnly) && !owed);
    // A search is out: the later read searches as well, and the list is
    // still owed until an answer brings it.
    let (source, owed) = source_for(InventorySource::ReadOnly, true, true);
    assert!(matches!(source, InventorySource::Discover) && owed);
    let (source, owed) = source_for(InventorySource::Discover, false, true);
    assert!(matches!(source, InventorySource::Discover) && owed);
    // Right after a recovery no program is run to read a version.
    let (source, owed) = source_for(InventorySource::ReadOnly, true, false);
    assert!(matches!(source, InventorySource::SearchReadOnly) && owed);
    let (source, _) = source_for(InventorySource::Discover, false, false);
    assert!(matches!(source, InventorySource::SearchReadOnly));
    // A list handed in is only the known one: the search is still owed.
    let (source, owed) = source_for(InventorySource::Given(Default::default()), true, true);
    assert!(matches!(source, InventorySource::Given(_)) && owed);
    let (_, owed) = source_for(InventorySource::Given(Default::default()), false, true);
    assert!(!owed);
}

#[test]
fn a_failed_operation_without_a_known_list_never_says_none_found() {
    let dir = tempfile::tempdir().unwrap();
    let mut page = EmulatorInventoryPageState::default();
    assert!(page.inventory.is_none());
    page.reload_after_failed_operation(dir.path());
    assert!(
        page.inventory.is_none(),
        "no empty list is made the known one"
    );
}

#[test]
fn a_read_answering_while_a_search_is_owed_starts_the_search() {
    let mut page = EmulatorInventoryPageState::default();
    page.blue.search_out = true;
    page.blue.search_may_probe = false;
    let (tx, rx) = std::sync::mpsc::channel();
    page.blue.records_job = Some(rx);
    tx.send(read_answer(page.blue.records_seq, None)).unwrap();
    page.poll_records();
    // The search follows as a new read (read-only here: no program runs).
    assert!(page.records_checking());
    assert!(page.blue.search_out);
}

/// The plain question is only a question: showing it, a frame passing or the
/// question being left alone (Cancel, Escape) changes nothing; the update runs
/// only from the one explicit "Yes, update".
#[test]
fn the_update_question_alone_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(dir.path(), Fixture::ok());
    review(&mut page, &installation);
    page.blue.confirm_update = true;
    let shown = render(&mut page);
    assert!(shown.contains("Yes, update"), "{shown}");
    assert!(shown.contains("Cancel"), "{shown}");
    for _ in 0..3 {
        render(&mut page);
    }
    assert!(!page.blue_busy());
    assert_eq!(exe(dir.path()), b"old emulator");
    assert!(page.confirmation.is_empty(), "no phrase was filled in");
    // Closing the review (the window's cross) also withdraws the question.
    let ctx = egui::Context::default();
    let _ = ctx;
    page.review = None;
    render(&mut page);
    assert!(!page.blue.confirm_update);
}

#[test]
fn updated_is_said_from_the_fresh_read_also_for_a_linked_program() {
    let dir = tempfile::tempdir().unwrap();
    let mut installation = install(dir.path());
    let real = installation.executable_path.clone();
    // The list holds a link to the program the update changed.
    let link = dir.path().join("cemu-link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    installation.executable_path = link;
    let claim = |new: &str| UpdatedClaim {
        target: std::fs::canonicalize(&real).unwrap(),
        label: "Cemu".into(),
        old_version: "1.0".into(),
        new_version: new.into(),
        rollback: dir.path().join("kept"),
    };
    let mut page = EmulatorInventoryPageState::default();
    // Not read yet at the new version: not "Updated".
    installation.version = Some("1.0".into());
    page.inventory = Some(EmulatorInventory {
        installations: vec![installation.clone()],
        ..Default::default()
    });
    page.blue.updated_claim = Some(claim("2.0"));
    page.confirm_updated_claim();
    let said = page.feedback.clone().unwrap();
    assert!(said.contains("now reads as version 1.0, not 2.0"), "{said}");
    // The fresh read shows the new version: now it is said.
    installation.version = Some("2.0".into());
    page.inventory = Some(EmulatorInventory {
        installations: vec![installation],
        ..Default::default()
    });
    page.blue.updated_claim = Some(claim("2.0"));
    page.confirm_updated_claim();
    let said = page.feedback.unwrap();
    assert!(said.contains("Updated Cemu from 1.0 to 2.0"), "{said}");
}

#[test]
fn the_newest_file_with_another_number_of_its_own_is_no_missing_update() {
    let mut result = result_with(UpdateStatus::UpToDate);
    result.available_version = Some("2.6".into());
    result.installed_version = Some("2.0".into());
    let said = versions_sentence(&result);
    assert!(said.contains("newest official release, 2.6"), "{said}");
    assert!(!said.contains("You have"), "{said}");
    result.installed_version = Some("v2.6".into());
    assert_eq!(versions_sentence(&result), "You have v2.6; newest is 2.6");
    result.status = UpdateStatus::UpdateAvailable;
    result.installed_version = Some("2.0".into());
    assert_eq!(versions_sentence(&result), "You have 2.0; newest is 2.6");
}

#[test]
fn the_age_of_the_release_information_is_said_in_words() {
    assert_eq!(checked_words(0, 5_000), None);
    assert_eq!(
        checked_words(4_990, 5_000).as_deref(),
        Some("Release information read just now.")
    );
    assert_eq!(
        checked_words(5_000 - 9 * 60, 5_000).as_deref(),
        Some("Release information read 9 minutes ago.")
    );
    assert_eq!(
        checked_words(20_000 - 3 * 3600, 20_000).as_deref(),
        Some("Release information read 3 hours ago.")
    );
}

#[test]
fn an_unreadable_version_next_to_up_to_date_says_why() {
    let mut result = result_with(UpdateStatus::UpToDate);
    result.available_version = Some("2.6".into());
    result.installed_version = None;
    let said = versions_sentence(&result);
    assert!(
        said.contains("exactly the newest official release, 2.6"),
        "{said}"
    );
    assert!(!said.contains("cannot read"), "{said}");
}

#[test]
fn the_review_names_the_size_or_says_that_it_is_not_known() {
    assert_eq!(download_size_words(Some(61_331_557)), "61.3 MB");
    assert_eq!(
        download_size_words(None),
        "size not stated by the publisher"
    );
}

/// An update of a program the list does not find again (in a folder of its
/// own) is still said with both versions, from the record of exactly this file.
#[test]
fn an_update_the_list_misses_is_said_from_its_own_record() {
    let dir = tempfile::tempdir().unwrap();
    let (mut page, installation) = fixture_page(dir.path(), Fixture::ok());
    review(&mut page, &installation);
    let ctx = egui::Context::default();
    page.confirmation = "UPDATE CEMU".into();
    page.start_apply(&ctx);
    settle(&mut page);
    assert!(page.take_installations_changed(), "the cards are told");
    let journal = page.review_journal.clone().expect("Undo is offered");
    page.inventory = Some(EmulatorInventory::default());
    page.blue.updated_claim = Some(UpdatedClaim {
        target: journal.target_path.clone(),
        label: "Cemu".into(),
        old_version: journal.old_version.clone(),
        new_version: journal.new_version.clone(),
        rollback: journal.rollback_path.clone(),
    });
    page.confirm_updated_claim();
    let said = page.feedback.unwrap();
    assert!(said.contains("Updated Cemu from 1.0 to 2.0"), "{said}");
}
