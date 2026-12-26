// Included inside this page's existing tests. No system inventory or real /proc.
fn gui_fixture_update(
    root: &std::path::Path,
) -> (EmulatorInstallation, UpdateResult, UpdateJournal) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700)).unwrap();
    use archivefs_core::emulator_inventory::{
        BuildChannel, SaveStateRisk, UpdateCapability, VersionConfidence, VersionSource,
    };
    use archivefs_core::emulator_update::{UpdateDownloader, UpdateMetadataSource};
    std::fs::write(root.join("synthetic-emulator"), b"old emulator").unwrap();
    let install = EmulatorInstallation {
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
    };
    let update = UpdateResult {
        emulator: install.emulator,
        executable_path: install.executable_path.clone(),
        installed_version: install.version.clone(),
        installed_channel: BuildChannel::Stable,
        available_version: Some("2.0".into()),
        available_channel: BuildChannel::Stable,
        status: UpdateStatus::UpdateAvailable,
        source: UpdateMetadataSource::OfficialReleaseApi,
        provenance: "synthetic".into(),
        checked_unix_seconds: 1,
        warning: None,
        save_state_warning: false,
    };
    let artifact = UpdateArtifact {
        size: None,
        version: "2.0".into(),
        channel: BuildChannel::Stable,
        url: "https://example.invalid/synthetic".into(),
        sha256: Some("09bd991b6e746a27e5b2305e09b52553dd10a6becc9dfc054566a8d5b09daedf".into()),
        source: UpdateMetadataSource::OfficialReleaseApi,
        provenance: "synthetic".into(),
    };
    struct Bytes;
    impl UpdateDownloader for Bytes {
        fn download(
            &mut self,
            _: &str,
            out: &mut std::fs::File,
        ) -> Result<(), UpdateExecutionError> {
            use std::io::Write;
            out.write_all(b"new emulator")
                .map_err(|e| UpdateExecutionError::Io(e.to_string()))
        }
    }
    let plan = plan_staged_update(&install, &update, artifact, QuiescenceEvidence::Stopped);
    let journal = execute_staged_update(
        &plan,
        &install,
        &update,
        || QuiescenceEvidence::Stopped,
        &mut Bytes,
    )
    .unwrap();
    (install, update, journal)
}
fn gui_interrupted_missing_target(j: &mut UpdateJournal) {
    let stage = j
        .target_path
        .with_file_name(format!(".emuwiz-update-staging-{}", j.transaction_id));
    std::fs::rename(&j.target_path, &stage).unwrap();
    j.staged_path = Some(stage);
    j.state = UpdateTransactionState::Applying;
    std::fs::write(j.record_path().unwrap(), serde_json::to_vec(j).unwrap()).unwrap();
}
#[test]
fn restart_discovery_retains_records_when_inventory_has_no_executable() {
    let root = tempfile::tempdir().unwrap();
    let (_, _, mut j) = gui_fixture_update(root.path());
    gui_interrupted_missing_target(&mut j);
    let roots = remembered_installation_roots().unwrap();
    assert!(roots.contains(&root.path().to_path_buf()));
    let mut page = EmulatorInventoryPageState {
        inventory: Some(EmulatorInventory::default()),
        ..Default::default()
    };
    page.reread_records(vec![root.path().into()], true);
    assert_eq!(page.records.len(), 1);
    assert!(page.records[0].needs_attention());
    assert!(page.review_journal.is_none());
    let ctx = egui::Context::default();
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| page.show(ui, false));
    });
    fn text(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(t) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    text(shape, out);
                }
            }
            _ => {}
        }
    }
    let mut rendered = String::new();
    for shape in &output.shapes {
        text(&shape.shape, &mut rendered);
    }
    assert!(
        rendered.contains("Interrupted or unreadable update records"),
        "{rendered}"
    );
    assert!(rendered.contains("Recover (conservative)"), "{rendered}");
    assert!(
        rendered.contains(&j.target_path.display().to_string()),
        "{rendered}"
    );
    assert_eq!(page.records.len(), 1);
}
#[test]
fn restart_undo_is_explicit_and_associated_with_the_correct_installation() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let (i1, _, j1) = gui_fixture_update(first.path());
    let (i2, _, j2) = gui_fixture_update(second.path());
    let mut page = EmulatorInventoryPageState {
        inventory: Some(EmulatorInventory {
            installations: vec![i1.clone(), i2.clone()],
            ..Default::default()
        }),
        ..Default::default()
    };
    page.reread_records(vec![], true);
    assert!(page.review_journal.is_none());
    page.records.reverse();
    page.rollback_confirmation = "ROLL BACK CEMU".into();
    page.review_undo_for(&i1.executable_path);
    assert_eq!(page.review_journal, Some(j1));
    assert!(page.rollback_confirmation.is_empty());
    page.review_undo_for(&i2.executable_path);
    assert_eq!(page.review_journal, Some(j2));
    page.review_undo_for(&first.path().join("unknown-installation"));
    assert!(page.review_journal.is_none());
}
#[test]
fn restart_recovery_restores_verified_original_and_refreshes_saved_state() {
    let root = tempfile::tempdir().unwrap();
    let (_, _, mut j) = gui_fixture_update(root.path());
    gui_interrupted_missing_target(&mut j);
    let mut page = EmulatorInventoryPageState {
        inventory: Some(EmulatorInventory::default()),
        ..Default::default()
    };
    page.reread_records(vec![root.path().into()], true);
    page.recover_record_with(&j.record_path().unwrap(), || QuiescenceEvidence::Stopped);
    assert!(page.error.is_none());
    {
        let said = page.feedback.as_deref().unwrap();
        assert!(
            said.contains("is unchanged and ready to use") || said.contains("Recovery finished"),
            "{said}"
        );
    }
    assert_eq!(std::fs::read(&j.target_path).unwrap(), b"old emulator");
    assert!(!page.records[0].needs_attention());
}
#[test]
fn restart_recovery_refusal_clears_old_success_and_preserves_external_executable() {
    let root = tempfile::tempdir().unwrap();
    let (_, _, mut j) = gui_fixture_update(root.path());
    gui_interrupted_missing_target(&mut j);
    std::fs::write(&j.target_path, b"external executable").unwrap();
    let mut page = EmulatorInventoryPageState {
        inventory: Some(EmulatorInventory::default()),
        ..Default::default()
    };
    page.reread_records(vec![root.path().into()], true);
    page.feedback = Some("old successful restoration".into());
    page.recover_record_with(&j.record_path().unwrap(), || QuiescenceEvidence::Stopped);
    assert!(page.feedback.is_none());
    assert!(page.error.as_ref().unwrap().contains("did not complete"));
    assert_eq!(
        std::fs::read(&j.target_path).unwrap(),
        b"external executable"
    );
}
#[test]
fn duplicate_or_legacy_ordering_never_selects_an_arbitrary_undo() {
    let root = tempfile::tempdir().unwrap();
    let (_, _, mut j) = gui_fixture_update(root.path());
    j.sequence = None;
    std::fs::write(j.record_path().unwrap(), serde_json::to_vec(&j).unwrap()).unwrap();
    let mut records = discover_update_records(root.path());
    records.push(records[0].clone());
    assert!(actionable_undo(&records, &j.target_path).is_none());
}
#[test]
fn terminal_disk_conflict_is_visible_after_restart_and_not_offered_as_undo() {
    let root = tempfile::tempdir().unwrap();
    let (_, _, j) = gui_fixture_update(root.path());
    std::fs::write(&j.target_path, b"user custom build").unwrap();
    let mut page = EmulatorInventoryPageState {
        inventory: Some(EmulatorInventory::default()),
        ..Default::default()
    };
    page.reread_records(vec![root.path().into()], true);
    assert!(page.records[0].needs_attention());
    assert!(actionable_undo(&page.records, &j.target_path).is_none());
}

fn rendered(page: &mut EmulatorInventoryPageState) -> String {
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
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| page.show(ui, false));
    });
    let mut out = String::new();
    for shape in &output.shapes {
        text(&shape.shape, &mut out);
    }
    out
}

#[test]
fn undo_that_stops_after_the_executable_moved_requires_recovery_and_drops_the_stale_offer() {
    let root = tempfile::tempdir().unwrap();
    let (install, _, journal) = gui_fixture_update(root.path());
    let inventory = EmulatorInventory {
        installations: vec![install.clone()],
        ..Default::default()
    };
    let mut page = EmulatorInventoryPageState {
        inventory: Some(inventory.clone()),
        ..Default::default()
    };
    page.reread_records(vec![], true);
    page.review_undo_for(&install.executable_path);
    assert_eq!(page.review_journal.as_ref(), Some(&journal));
    page.rollback_confirmation = "ROLL BACK CEMU".into();
    // The emulator becomes unverifiable AFTER the published executable moved.
    let calls = std::cell::Cell::new(0);
    page.rollback_review_with(|| {
        calls.set(calls.get() + 1);
        if calls.get() >= 3 {
            QuiescenceEvidence::Unknown
        } else {
            QuiescenceEvidence::Stopped
        }
    });
    let message = page.error.clone().unwrap();
    assert!(message.contains("RECOVERY REQUIRED"), "{message}");
    assert!(message.contains("already moved"), "{message}");
    assert!(
        !message.contains("No executable was replaced"),
        "a partial operation must not claim nothing changed: {message}"
    );
    // Stale snapshots and confirmations are gone; saved state was re-read.
    assert!(page.review_journal.is_none() && page.review.is_none());
    assert!(page.rollback_confirmation.is_empty() && page.confirmation.is_empty());
    assert!(!journal.target_path.exists());
    assert_eq!(page.records.len(), 1);
    assert!(page.records[0].needs_attention());
    assert!(actionable_undo(&page.records, &journal.target_path).is_none());
    let shown = rendered(&mut page);
    assert!(shown.contains("Recover (conservative)"), "{shown}");
    assert!(!shown.contains("Review Undo"), "{shown}");

    // Restart (a fresh page) shows the same obligation; recovery completes once
    // and a repeat is a harmless no-op.
    let record = journal.record_path().unwrap();
    let mut restarted = EmulatorInventoryPageState {
        inventory: Some(inventory),
        ..Default::default()
    };
    restarted.reread_records(vec![root.path().into()], true);
    assert!(restarted.records[0].needs_attention());
    restarted.recover_record_with(&record, || QuiescenceEvidence::Stopped);
    assert!(restarted.error.is_none(), "{:?}", restarted.error);
    assert_eq!(
        std::fs::read(&journal.target_path).unwrap(),
        b"new emulator"
    );
    assert!(!restarted.records[0].needs_attention());
    let saved = std::fs::read(&record).unwrap();
    restarted.recover_record_with(&record, || QuiescenceEvidence::Stopped);
    assert!(restarted.error.is_none());
    assert_eq!(std::fs::read(&record).unwrap(), saved);
    assert!(actionable_undo(&restarted.records, &journal.target_path).is_some());
}

#[test]
fn legacy_records_show_no_undo_control_and_say_why() {
    let root = tempfile::tempdir().unwrap();
    let (install, _, journal) = gui_fixture_update(root.path());
    let mut old = serde_json::to_value(&journal).unwrap();
    for key in [
        "sequence",
        "root_binding",
        "target_parent_binding",
        "original_identity",
        "staged_identity",
    ] {
        old.as_object_mut().unwrap().remove(key);
    }
    std::fs::write(
        journal.record_path().unwrap(),
        serde_json::to_vec(&old).unwrap(),
    )
    .unwrap();
    let mut page = EmulatorInventoryPageState {
        inventory: Some(EmulatorInventory {
            installations: vec![install.clone()],
            ..Default::default()
        }),
        ..Default::default()
    };
    page.reread_records(vec![], true);
    assert!(actionable_undo(&page.records, &install.executable_path).is_none());
    page.review_undo_for(&install.executable_path);
    assert!(page.review_journal.is_none());
    let shown = rendered(&mut page);
    assert!(!shown.contains("Review Undo"), "{shown}");
    assert!(shown.contains("Undo unavailable"), "{shown}");
    assert_eq!(
        std::fs::read(&install.executable_path).unwrap(),
        b"new emulator"
    );
}

#[test]
fn unknown_process_visibility_is_labelled_differently_from_a_running_emulator() {
    assert_ne!(
        eligibility_label(UpdateExecutionEligibility::QuiescenceUnknown),
        eligibility_label(UpdateExecutionEligibility::RunningBlocked)
    );
    assert!(
        eligibility_label(UpdateExecutionEligibility::QuiescenceUnknown)
            .contains("can't tell whether")
    );
    use archivefs_core::emulator_inventory::BuildChannel;
    use archivefs_core::emulator_update::UpdateMetadataSource;
    let root = tempfile::tempdir().unwrap();
    let (install, update, _) = gui_fixture_update(root.path());
    let artifact = UpdateArtifact {
        size: None,
        version: "2.0".into(),
        channel: BuildChannel::Stable,
        url: "https://example.invalid/synthetic".into(),
        sha256: Some("09bd991b6e746a27e5b2305e09b52553dd10a6becc9dfc054566a8d5b09daedf".into()),
        source: UpdateMetadataSource::OfficialReleaseApi,
        provenance: "synthetic".into(),
    };
    let label = |evidence| {
        eligibility_label(
            plan_staged_update(&install, &update, artifact.clone(), evidence).eligibility,
        )
    };
    assert_eq!(
        label(QuiescenceEvidence::Running),
        "Blocked: emulator is running"
    );
    assert!(label(QuiescenceEvidence::Unknown).contains("can't tell whether"));
    assert_ne!(
        label(QuiescenceEvidence::Unknown),
        label(QuiescenceEvidence::Running)
    );
}

#[test]
fn the_records_are_read_on_a_worker_not_by_the_drawing_thread() {
    let root = tempfile::tempdir().unwrap();
    let mut page = EmulatorInventoryPageState::default();
    // Production path: the read is started, and nothing is read yet.
    page.start_records_read(
        InventorySource::Given(EmulatorInventory::default()),
        vec![root.path().into()],
    );
    assert!(page.records_checking());
    assert!(page.records.is_empty() && page.undo_targets.is_empty());
    // Undo and Recover are not offered while it runs, and the answer is
    // taken once it is in.
    page.wait_for_records();
    assert!(!page.records_checking());
    // An older read never replaces a newer one.
    let (tx, rx) = std::sync::mpsc::channel();
    page.blue.records_seq = 5;
    tx.send(blue::RecordsRead {
        number: 4,
        records: Vec::new(),
        assessment: archivefs_core::emulator_update::RecordAssessment {
            attention: vec![true],
            ..Default::default()
        },
        silent: Vec::new(),
        inventory: None,
    })
    .unwrap();
    page.blue.records_job = Some(rx);
    page.poll_records();
    assert!(!page.records_checking());
    assert!(page.attention.is_empty(), "the older answer was taken");
}

#[test]
fn folders_are_told_apart_missing_silent_and_unreadable() {
    use std::sync::Arc;
    let fast = tempfile::tempdir().unwrap();
    let missing = std::path::PathBuf::from("/nonexistent-drive-for-test/gone");
    let silent = std::path::PathBuf::from("/nonexistent-drive-for-test/silent");
    let broken = std::path::PathBuf::from("/nonexistent-drive-for-test/broken");
    let panicking = std::path::PathBuf::from("/nonexistent-drive-for-test/panics");
    let folders = vec![
        fast.path().to_path_buf(),
        missing.clone(),
        silent.clone(),
        broken.clone(),
        panicking.clone(),
    ];
    let (s, b, p, m) = (silent.clone(), broken.clone(), panicking.clone(), missing);
    let reader: super::FolderReader = Arc::new(move |folder| {
        if folder == s {
            // A reader the drive never lets go of.
            std::thread::sleep(std::time::Duration::from_secs(30));
            super::FolderRead::Nothing
        } else if folder == b {
            super::FolderRead::Held(super::Held::CannotRead)
        } else if folder == p {
            panic!("a reader that stops");
        } else if folder == m {
            super::FolderRead::Nothing
        } else {
            super::FolderRead::Found(Vec::new(), Default::default())
        }
    });
    let started = std::time::Instant::now();
    let (_, _, held) = super::read_folders(folders, std::time::Duration::from_millis(300), reader);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    // A missing folder is no message; the others are named, each its own way.
    assert_eq!(
        held,
        vec![
            (silent, super::Held::NoAnswer),
            (broken, super::Held::CannotRead),
            (panicking, super::Held::CannotRead),
        ]
    );
}

#[test]
fn a_stopped_read_is_tried_again_once_by_itself_then_offered_as_a_button() {
    let mut page = EmulatorInventoryPageState::default();
    for round in 1..=2 {
        let (tx, rx) = std::sync::mpsc::channel::<blue::RecordsRead>();
        drop(tx);
        page.blue.records_job = Some(rx);
        page.blue.records_loaded = true;
        page.poll_records();
        if round == 1 {
            assert!(!page.blue.records_loaded, "nothing would read again");
        } else {
            // The page's own start-up read stays done: no third read by itself.
            assert!(page.blue.records_loaded && page.blue.records_failed);
        }
    }
}
