//! Blue game-page save snapshots: selection, missing saves, incompatible
//! profiles, stale snapshots, closure refusal and the supported create action.
use super::super::save_snapshots::{
    PRE_CHEAT_BADGE, RESTORE_UNAVAILABLE, RecordSnapshots, SnapshotReport, SnapshotTarget,
    closure_message, create, freshness_label, load_history, restore_button_text, snapshot_target,
};
use super::*;
use archivefs_core::game_identity::{GameIdentityReport, IdentityImageFormat, IdentityPlatform};
use archivefs_core::save_snapshots::{
    EmulatorUseStatus,
    history::SnapshotFreshness,
    tree_restore::safety::{DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider},
};

struct Observed(EmulatorQuiescence);
impl QuiescenceProvider for Observed {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
}

fn serial(value: &str) -> IdentityEvidence {
    IdentityEvidence {
        kind: IdentityKind::Ps2Serial,
        status: IdentityStatus::Verified,
        value: Some(value.into()),
        confidence: IdentityConfidence::StructuredMetadata,
        provenance: IdentityProvenance {
            archive_path: "synthetic".into(),
            member_path: None,
            member_index: None,
            method: "fixture".into(),
        },
        diagnostic: "fixture".into(),
    }
}

fn game_with(serials: &[&str]) -> Game {
    let mut archive = archive(301, "Synthetic PS2 Game", Some("PS2"));
    archive.identity_report = Some(GameIdentityReport {
        archive_path: archive.absolute_path.clone(),
        platform: IdentityPlatform::PlayStation2,
        format: IdentityImageFormat::Iso,
        evidence: serials.iter().map(|value| serial(value)).collect(),
        warnings: vec![],
        bytes_read: 0,
        archive_members_inspected: 0,
        metadata_paths_inspected: 0,
        nested_container_depth: 0,
        complete: true,
    });
    Game::from_archive(archive)
}

fn card_record(path: &Path, emulator: StateEmulator) -> PersistentStateRecord {
    let mut record = state_record(PersistentStateType::MemoryCard, emulator);
    record.path = path.to_path_buf();
    record.game_identity = vec![serial("SLUS-20001")];
    record
}

fn target_for(path: &Path, emulator: StateEmulator) -> SnapshotTarget {
    snapshot_target(&card_record(path, emulator), &game_with(&["SLUS-20001"])).unwrap()
}

#[test]
fn snapshot_target_requires_shared_verified_identity_and_a_game_save_type() {
    let game = game_with(&["SLUS-20001"]);
    let record = card_record(Path::new("/fixture/Mcd001.ps2"), StateEmulator::Pcsx2);
    let target = snapshot_target(&record, &game).unwrap();
    assert_eq!(target.game_identity, "Ps2Serial:SLUS-20001");
    assert_eq!(target.platform, game.platform);

    // Another game's serial: never inferred from the path or filename.
    assert!(snapshot_target(&record, &game_with(&["SLUS-99999"])).is_err());
    let mut unidentified = record.clone();
    unidentified.game_identity.clear();
    assert!(snapshot_target(&unidentified, &game).is_err());
    let mut system = record.clone();
    system.state_type = PersistentStateType::NandOrVirtualDisk;
    assert!(snapshot_target(&system, &game).is_err());
    let mut warned = record;
    warned.warnings.push("unreadable".into());
    assert!(snapshot_target(&warned, &game).is_err());
}

/// #367: EmuWiz's own Snes9x battery save is an SRAM target for its
/// verified cartridge (so a save-choice snapshot restores from the Saves
/// page); another cartridge's digest never matches.
#[test]
fn an_emuwiz_snes9x_battery_save_is_an_sram_target_for_its_verified_cartridge() {
    let digest = "ab".repeat(32);
    let sha = |value: &str| IdentityEvidence {
        kind: IdentityKind::LooseRomSha256,
        ..serial(value)
    };
    let mut archive = archive(302, "Synthetic SNES Game", Some("SNES"));
    archive.identity_report = Some(GameIdentityReport {
        archive_path: archive.absolute_path.clone(),
        platform: IdentityPlatform::Snes,
        format: IdentityImageFormat::LooseCartridgeRom,
        evidence: vec![sha(&digest)],
        warnings: vec![],
        bytes_read: 0,
        archive_members_inspected: 0,
        metadata_paths_inspected: 0,
        nested_container_depth: 0,
        complete: true,
    });
    let game = Game::from_archive(archive);
    let mut record = state_record(PersistentStateType::NativeSave, StateEmulator::Snes9x);
    record.path = "/data/snes9x-saves/f00d/Game (USA).srm".into();
    record.game_identity = vec![sha(&digest)];
    let target = snapshot_target(&record, &game).unwrap();
    assert_eq!(
        target.location.artifact_type,
        archivefs_core::save_snapshots::SaveArtifactType::Sram
    );
    assert_eq!(target.game_identity, format!("LooseRomSha256:{digest}"));
    assert_eq!(target.emulator, StateEmulator::Snes9x);
    record.game_identity = vec![sha(&"cd".repeat(32))];
    assert!(snapshot_target(&record, &game).is_err());
}

#[test]
fn supported_closure_creates_a_verified_snapshot_and_history_shows_it() {
    let dir = tempfile::tempdir().unwrap();
    let card = dir.path().join("Mcd001.ps2");
    fs::write(&card, b"card-v1").unwrap();
    let root = dir.path().join("snapshots");
    let target = target_for(&card, StateEmulator::Pcsx2);

    let id = create(&root, &target, &Observed(EmulatorQuiescence::Closed)).unwrap();
    assert_eq!(fs::read(&card).unwrap(), b"card-v1", "live save only read");
    let report = load_history(
        &root,
        std::slice::from_ref(&target),
        &Observed(EmulatorQuiescence::Closed),
        None,
    );
    let snapshots = &report.records[&card];
    assert_eq!(snapshots.emulator_use, Some(EmulatorUseStatus::NotDetected));
    assert_eq!(snapshots.entries.len(), 1);
    let entry = &snapshots.entries[0];
    assert_eq!(entry.snapshot.manifest.snapshot_id, id);
    assert_eq!(entry.snapshot.manifest.original_save_path, card);
    assert!(entry.compatible());
    assert_eq!(entry.freshness, SnapshotFreshness::MatchesCurrentSave);
}

#[test]
fn active_ambiguous_or_unsupported_closure_refuses_without_copying() {
    let dir = tempfile::tempdir().unwrap();
    let card = dir.path().join("Mcd001.ps2");
    fs::write(&card, b"card").unwrap();
    let root = dir.path().join("snapshots");
    for (emulator, observed) in [
        (StateEmulator::Pcsx2, EmulatorQuiescence::Running),
        (StateEmulator::Pcsx2, EmulatorQuiescence::Unknown),
        // No reviewed closure observer for DuckStation: "closed" is ignored.
        (StateEmulator::DuckStation, EmulatorQuiescence::Closed),
    ] {
        let target = target_for(&card, emulator);
        assert!(create(&root, &target, &Observed(observed)).is_err());
        assert!(
            !root.exists(),
            "nothing written for {emulator:?}/{observed:?}"
        );
    }
    assert!(closure_message(StateEmulator::Dolphin, None).contains("cannot yet confirm"));
    assert!(
        closure_message(StateEmulator::Pcsx2, Some(EmulatorUseStatus::Running))
            .contains("Close it")
    );
    let in_use = closure_message(StateEmulator::Pcsx2, Some(EmulatorUseStatus::CardInUse));
    assert!(in_use.contains("in use") && in_use.contains("Another application"));
    assert!(!in_use.contains("emulator is running"), "{in_use}");
}

#[test]
fn stale_snapshot_and_incompatible_profile_are_explained() {
    let dir = tempfile::tempdir().unwrap();
    let card = dir.path().join("Mcd001.ps2");
    fs::write(&card, b"card-v1").unwrap();
    let root = dir.path().join("snapshots");
    let target = target_for(&card, StateEmulator::Pcsx2);
    create(&root, &target, &Observed(EmulatorQuiescence::Closed)).unwrap();
    fs::write(&card, b"card-v2-after-play").unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&card)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(120))
        .unwrap();
    let mut other_profile = target.clone();
    other_profile.location.profile = Some("another-profile".into());
    let report = load_history(
        &root,
        &[other_profile],
        &Observed(EmulatorQuiescence::Closed),
        None,
    );
    let entry = &report.records[&card].entries[0];
    assert_eq!(entry.freshness, SnapshotFreshness::CurrentSaveNewer);
    assert!(freshness_label(entry.freshness).contains("played since"));
    assert!(!entry.compatible());
}

fn render_section(
    context: &egui::Context,
    app: &mut App,
    record: &PersistentStateRecord,
    target: Result<&SnapshotTarget, &'static str>,
    click: Option<egui::Pos2>,
) -> egui::FullOutput {
    let mut events = Vec::new();
    if let Some(point) = click {
        events.push(egui::Event::PointerMoved(point));
        events.push(egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        events.push(egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        });
    }
    context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 900.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                super::super::save_snapshots::show(ui, app, record, target);
            });
        },
    )
}

fn report_for(path: &Path, emulator_use: EmulatorUseStatus) -> SnapshotReport {
    let mut report = SnapshotReport::default();
    report.records.insert(
        path.to_path_buf(),
        RecordSnapshots {
            entries: Vec::new(),
            emulator_use: Some(emulator_use),
            undoable: None,
            played_since: None,
            unwatchable: None,
            working_copies: Vec::new(),
        },
    );
    report
}

fn click_create(
    context: &egui::Context,
    app: &mut App,
    record: &PersistentStateRecord,
    target: &SnapshotTarget,
) -> Vec<String> {
    let first = render_section(context, app, record, Ok(target), None);
    let point = text_bounds(&first, "Create snapshot")
        .first()
        .expect("create action is visible")
        .center();
    // Press and release over two frames, as a real click is delivered.
    render_section(context, app, record, Ok(target), Some(point));
    render_section(context, app, record, Ok(target), None);
    text(&first)
}

#[test]
fn blue_section_offers_create_only_with_proven_closure_and_never_restore() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    app.saves_states.snapshots.root = Some(dir.path().join("snapshots"));
    app.saves_states.snapshots.root_resolved = true;
    let card = dir.path().join("Mcd001.ps2");
    let record = card_record(&card, StateEmulator::Pcsx2);
    let target = target_for(&card, StateEmulator::Pcsx2);

    app.saves_states.snapshots.report = Some(report_for(&card, EmulatorUseStatus::Running));
    let shown = click_create(&context, &mut app, &record, &target);
    assert!(shown.iter().any(|s| s == "Memory card snapshots"));
    assert!(
        shown
            .iter()
            .any(|s| s.contains("No snapshots of this save yet"))
    );
    assert!(shown.iter().any(|s| s.contains("Close it, then refresh")));
    assert!(shown.iter().any(|s| s == "Restore"));
    assert!(
        app.saves_states.snapshots.create_job.is_none(),
        "running emulator refuses"
    );

    app.saves_states.snapshots.report = Some(report_for(&card, EmulatorUseStatus::NotDetected));
    click_create(&context, &mut app, &record, &target);
    assert!(
        app.saves_states.snapshots.create_job.is_some(),
        "closed emulator may snapshot"
    );
    assert!(RESTORE_UNAVAILABLE.contains("not available"));
}

#[test]
fn blue_section_explains_missing_saves_and_unsupported_emulators() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.saves_states.snapshots.root = Some("/fixture/snapshots".into());
    app.saves_states.snapshots.root_resolved = true;
    let record = card_record(Path::new("/fixture/duck.mcd"), StateEmulator::DuckStation);

    let shown = text(&render_section(
        &context,
        &mut app,
        &record,
        Err("This game has no verified identity yet, so EmuWiz cannot tie a snapshot to it."),
        None,
    ));
    assert!(shown.iter().any(|s| s.contains("Mr Wiz")));
    assert!(shown.iter().any(|s| s.contains("no verified identity")));

    let target = target_for(&record.path, StateEmulator::DuckStation);
    app.saves_states.snapshots.report = Some(report_for(&record.path, EmulatorUseStatus::Unknown));
    let shown = click_create(&context, &mut app, &record, &target);
    assert!(
        shown
            .iter()
            .any(|s| s.contains("cannot yet confirm this emulator is closed"))
    );
    assert!(app.saves_states.snapshots.create_job.is_none());
}

#[test]
fn a_pre_cheat_snapshot_is_marked_and_its_restore_says_so() {
    use archivefs_core::save_snapshots::{
        SaveArtifactType, SaveLocation, SaveProvenance, SaveSnapshotRequest, create_snapshot,
    };
    let dir = tempfile::tempdir().unwrap();
    let save = dir.path().join("game.srm");
    fs::write(&save, b"before cheats").unwrap();
    let make = |id: &str| {
        create_snapshot(&SaveSnapshotRequest {
            location: SaveLocation {
                path: save.clone(),
                emulator: Some("RetroArch".into()),
                profile: None,
                artifact_type: SaveArtifactType::Sram,
                provenance: SaveProvenance::EmulatorProfile,
            },
            game_identity: Some("LooseRomSha256:abc".into()),
            platform: None,
            storage_root: dir.path().join("snapshots"),
            available_space_bytes: None,
            snapshot_id: Some(id.into()),
            now_unix_seconds: Some(1),
            emulator_use: EmulatorUseStatus::NotDetected,
        })
        .unwrap()
    };
    assert_eq!(
        restore_button_text(&make("pre-cheat-1-0")),
        "Restore pre-cheat save…"
    );
    assert_eq!(restore_button_text(&make("1-abc")), "Preview restore…");
    assert_eq!(PRE_CHEAT_BADGE, "Before cheats");
}

#[test]
fn a_save_state_is_offered_with_its_version_warning_but_not_with_another() {
    use archivefs_core::persistent_state_inventory::SAVE_STATE_VERSION_WARNING;
    use archivefs_core::save_snapshots::SaveArtifactType;
    use std::path::PathBuf;
    let game = game_with(&["SLUS-20001"]);
    let mut record = state_record(PersistentStateType::SaveState, StateEmulator::Pcsx2);
    record.path = PathBuf::from("/fixture/SLUS-20001.p2s");
    record.game_identity = vec![serial("SLUS-20001")];
    record.warnings = vec![SAVE_STATE_VERSION_WARNING.into()];
    let target = snapshot_target(&record, &game).unwrap();
    assert_eq!(target.location.artifact_type, SaveArtifactType::SaveState);
    record.warnings.push("unreadable".into());
    assert!(snapshot_target(&record, &game).is_err());
}

/// Renders the game page's "earlier saves" section (once per page).
fn render_backups(context: &egui::Context, app: &mut App) -> Vec<String> {
    let output = context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 900.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                super::super::save_snapshots::show_pre_cheat_backups(ui, app);
            });
        },
    );
    text(&output)
}

/// The owner's stale save-history defect: the previous game's backups (with
/// working Restore and Undo) must never be on another game's page. Its list
/// goes the moment another game is shown; a late answer for a game no longer
/// shown is discarded (A -> B -> A); a failed read lists nothing and says why,
/// with Try again.
#[test]
fn another_games_save_history_is_never_shown_after_a_switch_a_late_answer_or_a_failed_read() {
    use super::super::save_snapshots::{ensure_history, history_received, history_try_again};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    app.saves_states.snapshots.root = Some(dir.path().join("snapshots"));
    app.saves_states.snapshots.root_resolved = true;
    let generation = app.saves_states.generation;
    let save_a = dir.path().join("Game A.srm");
    let save_b = dir.path().join("Game B.srm");
    let target_a = target_for(&save_a, StateEmulator::RetroArch);
    let target_b = target_for(&save_b, StateEmulator::RetroArch);
    // A queued read: the job id the worker would answer with.
    let queued = |app: &mut App, id: u64| app.saves_states.snapshots.history_job = Some(id);

    // Game A shown and read.
    ensure_history(&mut app, 1, vec![target_a.clone()], None);
    queued(&mut app, 7);
    history_received(
        &mut app,
        7,
        Ok((
            report_for(&save_a, EmulatorUseStatus::NotDetected),
            generation,
        )),
    );
    assert!(app.saves_states.snapshots.report.is_some());

    // Game B shown: A's list is gone at once, before B's read answers.
    ensure_history(&mut app, 2, vec![target_b.clone()], None);
    assert!(
        app.saves_states.snapshots.report.is_none(),
        "A's list on B's page"
    );
    queued(&mut app, 8);
    // A late answer for A (an older job) is not listed on B's page.
    history_received(
        &mut app,
        7,
        Ok((
            report_for(&save_a, EmulatorUseStatus::NotDetected),
            generation,
        )),
    );
    assert!(app.saves_states.snapshots.report.is_none());

    // Back to A while B's read still runs; B's answer arrives late.
    ensure_history(&mut app, 1, vec![target_a.clone()], None);
    assert!(app.saves_states.snapshots.report.is_none());
    history_received(
        &mut app,
        8,
        Ok((
            report_for(&save_b, EmulatorUseStatus::NotDetected),
            generation,
        )),
    );
    assert!(
        app.saves_states.snapshots.report.is_none(),
        "B's list on A's page"
    );
    // A is read afresh.
    ensure_history(&mut app, 1, vec![target_a.clone()], None);
    queued(&mut app, 9);
    history_received(
        &mut app,
        9,
        Ok((
            report_for(&save_a, EmulatorUseStatus::NotDetected),
            generation,
        )),
    );
    assert!(
        app.saves_states
            .snapshots
            .report
            .as_ref()
            .unwrap()
            .records
            .contains_key(&save_a)
    );

    // Game B shown and its read fails (its save drive is away): nothing is
    // listed, the page says why, with Try again; no Restore anywhere.
    ensure_history(&mut app, 2, vec![target_b.clone()], None);
    queued(&mut app, 10);
    history_received(&mut app, 10, Err("the drive did not answer".into()));
    assert!(app.saves_states.snapshots.report.is_none());
    let shown = render_backups(&context, &mut app);
    assert!(
        shown.iter().any(
            |s| s.contains("could not be read: the drive did not answer")
                && s.contains("Press Try again")
                && !s.contains("disconnected")
        ),
        "{shown:?}"
    );
    assert!(shown.iter().any(|s| s == "Try again"));
    let record_b = card_record(&save_b, StateEmulator::RetroArch);
    let section = text(&render_section(
        &context,
        &mut app,
        &record_b,
        Ok(&target_b),
        None,
    ));
    assert!(
        section.iter().any(|s| s.contains("see the note above")),
        "{section:?}"
    );
    assert!(
        !section.iter().any(|s| s.contains("Restore")),
        "{section:?}"
    );
    // The failure is not retried in a loop; Try again reads once more.
    ensure_history(&mut app, 2, vec![target_b.clone()], None);
    assert!(app.saves_states.snapshots.history_problem.is_some());
    history_try_again(&mut app);
    ensure_history(&mut app, 2, vec![target_b], None);
    assert!(app.saves_states.snapshots.history_problem.is_none());
    assert_eq!(
        app.saves_states.snapshots.history_for,
        Some((2, generation))
    );
}

/// A read for the game shown before hangs on a drive that does not answer:
/// the page shown now lists nothing of that game, and after a while says
/// that it is waiting, instead of "Checking" for ever.
#[test]
fn a_hanging_read_of_the_previous_game_is_named_and_lists_nothing() {
    use super::super::save_snapshots::{
        HISTORY_PATIENCE, ensure_history, history_received, waiting_for_another_games_read,
    };
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    app.saves_states.snapshots.root = Some(dir.path().join("snapshots"));
    app.saves_states.snapshots.root_resolved = true;
    let generation = app.saves_states.generation;
    let save_a = dir.path().join("Game A.srm");
    let save_b = dir.path().join("Game B.srm");
    // A's read starts and hangs.
    ensure_history(
        &mut app,
        1,
        vec![target_for(&save_a, StateEmulator::RetroArch)],
        None,
    );
    app.saves_states.snapshots.history_job = Some(21);
    // B shown: nothing listed, B waits for A's read.
    ensure_history(
        &mut app,
        2,
        vec![target_for(&save_b, StateEmulator::RetroArch)],
        None,
    );
    assert!(app.saves_states.snapshots.report.is_none());
    assert!(waiting_for_another_games_read(&app.saves_states.snapshots).is_none());
    app.saves_states.snapshots.history_started =
        Some(std::time::Instant::now() - HISTORY_PATIENCE - std::time::Duration::from_secs(1));
    let shown = render_backups(&context, &mut app);
    assert!(
        shown
            .iter()
            .any(|s| s.contains("still waiting for the saves of the game shown before")),
        "{shown:?}"
    );
    // A's answer at last: not listed on B's page; B is read next.
    history_received(
        &mut app,
        21,
        Ok((
            report_for(&save_a, EmulatorUseStatus::NotDetected),
            generation,
        )),
    );
    assert!(app.saves_states.snapshots.report.is_none());
    ensure_history(
        &mut app,
        2,
        vec![target_for(&save_b, StateEmulator::RetroArch)],
        None,
    );
    assert_eq!(
        app.saves_states.snapshots.history_for,
        Some((2, generation))
    );
}

/// ORACLE R2/R3: a save whose folder is gone is explained (not "no
/// snapshots yet"), lists nothing and offers Try again; this game's own read
/// that hangs is named too.
#[test]
fn a_save_folder_that_is_gone_is_explained_and_a_slow_own_read_is_named() {
    use super::super::save_snapshots::{
        HISTORY_PATIENCE, ensure_history, history_received, history_report_in,
        waiting_for_another_games_read,
    };
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("snapshots");
    app.saves_states.snapshots.root = Some(root.clone());
    app.saves_states.snapshots.root_resolved = true;
    let generation = app.saves_states.generation;
    // One save of a game whose folder is gone, beside a healthy one: only
    // that save is not offered, the healthy one is listed.
    let healthy = dir.path().join("Game A (healthy).srm");
    std::fs::write(&healthy, b"made-up save").unwrap();
    let gone = dir.path().join("drive-taken-away/saves/Game A.srm");
    let target = target_for(&gone, StateEmulator::RetroArch);
    let both = history_report_in(
        &root,
        &[
            target.clone(),
            target_for(&healthy, StateEmulator::RetroArch),
        ],
        None,
        &Observed(EmulatorQuiescence::Closed),
        None,
    );
    assert!(both.unreadable.is_none());
    assert!(
        both.records.contains_key(&healthy),
        "{:?}",
        both.records.keys()
    );
    assert!(!both.records.contains_key(&gone));
    assert!(both.unreadable_saves[&gone].contains("cannot be found"));
    // Only one save, its folder gone: still per save (only the backups'
    // folder fails the whole game); its row says why and offers no restore.
    let report = history_report_in(
        &root,
        std::slice::from_ref(&target),
        None,
        &Observed(EmulatorQuiescence::Closed),
        None,
    );
    assert!(report.unreadable.is_none());
    let why = report.unreadable_saves[&gone].clone();
    assert!(
        why.contains("cannot be found") && !why.contains("disconnected"),
        "{why}"
    );
    ensure_history(&mut app, 1, vec![target.clone()], None);
    app.saves_states.snapshots.history_job = Some(31);
    // Own read slow: named.
    app.saves_states.snapshots.history_started =
        Some(std::time::Instant::now() - HISTORY_PATIENCE - std::time::Duration::from_secs(1));
    let slow = waiting_for_another_games_read(&app.saves_states.snapshots).expect("named");
    assert!(slow.contains("taking unusually long"), "{slow}");
    history_received(&mut app, 31, Ok((report, generation)));
    let record = card_record(&gone, StateEmulator::RetroArch);
    let shown = text(&render_section(
        &context,
        &mut app,
        &record,
        Ok(&target),
        None,
    ));
    assert!(
        shown.iter().any(|s| s.contains("cannot be found")
            && s.contains("the game's other saves are not affected")),
        "{shown:?}"
    );
    assert!(
        shown.iter().any(|s| s.contains("Look for saves again")),
        "{shown:?}"
    );
    for offered in ["No snapshots of this save yet", "Create snapshot"] {
        assert!(
            !shown.iter().any(|s| s.contains(offered)),
            "{offered}: {shown:?}"
        );
    }
}

/// ORACLE B2: while the list on screen is from before (nothing is read for
/// it), opening another game still clears the previous game's backups and
/// any confirmation opened on its page at once.
#[test]
fn a_switch_clears_the_previous_games_backups_even_while_a_past_list_is_shown() {
    use super::super::save_snapshots::page_shows;
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    app.saves_states.snapshots.root = Some(dir.path().join("snapshots"));
    app.saves_states.snapshots.root_resolved = true;
    let generation = app.saves_states.generation;
    let save_a = dir.path().join("Game A.srm");
    let save_b = dir.path().join("Game B.srm");
    page_shows(
        &mut app,
        1,
        &[target_for(&save_a, StateEmulator::RetroArch)],
        None,
    );
    app.saves_states.snapshots.report = Some(report_for(&save_a, EmulatorUseStatus::NotDetected));
    app.saves_states.snapshots.report_for = Some((1, generation));
    // Game B shown; no read is started (a list from before is on screen).
    page_shows(
        &mut app,
        2,
        &[target_for(&save_b, StateEmulator::RetroArch)],
        None,
    );
    assert!(app.saves_states.snapshots.report.is_none());
    assert_eq!(app.saves_states.snapshots.wanted, Some((2, generation)));
    assert!(app.saves_states.snapshots.history_job.is_none());
    assert_eq!(
        app.saves_states.snapshots.shown.as_ref().unwrap().targets[0]
            .location
            .path,
        save_b
    );
}

/// Only a backup folder that cannot be read fails the whole game's read:
/// the reason is shown with Try again and nothing is listed.
#[test]
fn an_unreadable_backup_folder_fails_the_whole_games_read() {
    use super::super::save_snapshots::{ensure_history, history_received, history_report_in};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    // The backups' "folder" is a file: answered, but not a folder.
    let root = dir.path().join("snapshots");
    std::fs::write(&root, b"not a folder").unwrap();
    app.saves_states.snapshots.root = Some(root.clone());
    app.saves_states.snapshots.root_resolved = true;
    let generation = app.saves_states.generation;
    let save = dir.path().join("Game A.srm");
    std::fs::write(&save, b"made-up save").unwrap();
    let target = target_for(&save, StateEmulator::RetroArch);
    let report = history_report_in(
        &root,
        std::slice::from_ref(&target),
        None,
        &Observed(EmulatorQuiescence::Closed),
        None,
    );
    let why = report.unreadable.clone().expect("the whole read failed");
    assert!(why.contains("the folder EmuWiz keeps backups in"), "{why}");
    assert!(report.records.is_empty());
    ensure_history(&mut app, 1, vec![target], None);
    app.saves_states.snapshots.history_job = Some(41);
    history_received(&mut app, 41, Ok((report, generation)));
    assert!(app.saves_states.snapshots.report.is_none());
    let shown = render_backups(&context, &mut app);
    assert!(
        shown
            .iter()
            .any(|s| s.contains("the folder EmuWiz keeps backups in")
                && s.contains("Press Try again")),
        "{shown:?}"
    );
}

/// Owner 2026-12-24 ("missing save folders are handled safely"): a save
/// folder whose drive does not answer is named as such, and nothing of that
/// save is listed, so there is nothing to restore by mistake.
#[test]
fn a_save_folder_whose_drive_does_not_answer_is_named_and_lists_nothing() {
    use super::super::save_snapshots::{history_report_in, tests_folder_not_answering};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("snapshots");
    let folder = dir.path().join("silent-drive/saves");
    std::fs::create_dir_all(&folder).unwrap();
    let save = folder.join("Game A.srm");
    std::fs::write(&save, b"made-up save").unwrap();
    let target = target_for(&save, StateEmulator::RetroArch);
    // Answers normally first: the save is listed.
    let healthy = history_report_in(
        &root,
        std::slice::from_ref(&target),
        None,
        &Observed(EmulatorQuiescence::Closed),
        None,
    );
    assert!(
        healthy.unreadable_saves.is_empty(),
        "{:?}",
        healthy.unreadable_saves
    );
    assert!(healthy.records.contains_key(&save));
    tests_folder_not_answering(&folder);
    let report = history_report_in(
        &root,
        std::slice::from_ref(&target),
        None,
        &Observed(EmulatorQuiescence::Closed),
        None,
    );
    assert!(report.unreadable.is_none());
    assert!(!report.records.contains_key(&save));
    let why = &report.unreadable_saves[&save];
    assert!(why.contains("not answering"), "{why}");
}

/// ORACLE 5 / owner: the Saves page opened again (after another page, a game
/// played or a drive taken away) drops the list it read before and reads it
/// afresh; nothing is listed, so nothing can be restored, until then.
#[test]
fn a_saves_page_opened_again_reads_its_list_afresh() {
    use super::super::save_snapshots::{ensure_history, history_received, page_drawn};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("snapshots");
    app.saves_states.snapshots.root = Some(root.clone());
    app.saves_states.snapshots.root_resolved = true;
    let generation = app.saves_states.generation;
    let save = dir.path().join("Game A.srm");
    std::fs::write(&save, b"made-up save").unwrap();
    let target = target_for(&save, StateEmulator::RetroArch);
    ensure_history(&mut app, 1, vec![target], None);
    let job = app.saves_states.snapshots.history_job.unwrap_or(51);
    app.saves_states.snapshots.history_job = Some(job);
    history_received(&mut app, job, Ok((Default::default(), generation)));
    assert!(app.saves_states.snapshots.report.is_some());
    // Drawn pass after pass: the list stays.
    page_drawn(&mut app, 10);
    page_drawn(&mut app, 11);
    page_drawn(&mut app, 11);
    assert!(app.saves_states.snapshots.report.is_some());
    // Away for a while, then opened again: dropped, to be read afresh.
    page_drawn(&mut app, 40);
    assert!(app.saves_states.snapshots.report.is_none());
    assert!(app.saves_states.snapshots.report_for.is_none());
    assert!(app.saves_states.snapshots.loaded_for.is_none());
}

/// ORACLE 2 / owner "until the current game's history loads successfully": a
/// read of the game shown that has not ended after the patience does not keep
/// its list on offer; the page names it and Try again starts a fresh read.
#[test]
fn a_slow_own_read_drops_its_list_and_try_again_reads_afresh() {
    use super::super::save_snapshots::{
        HISTORY_PATIENCE, own_list_being_read, page_drawn, read_again_now,
    };
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let generation = app.saves_states.generation;
    let key = Some((1, generation));
    let panel = &mut app.saves_states.snapshots;
    panel.wanted = key;
    panel.report = Some(Default::default());
    panel.report_for = key;
    panel.loaded_for = key;
    panel.history_job = Some(61);
    panel.history_for = key;
    panel.history_started = Some(std::time::Instant::now());
    // Within the patience: the list stays readable, but it is being read.
    page_drawn(&mut app, 1);
    assert!(app.saves_states.snapshots.report.is_some());
    assert!(own_list_being_read(&app.saves_states.snapshots));
    // Past it: the list goes, the slow read is named with Try again.
    app.saves_states.snapshots.history_started =
        Some(std::time::Instant::now() - HISTORY_PATIENCE - std::time::Duration::from_secs(1));
    page_drawn(&mut app, 2);
    assert!(app.saves_states.snapshots.report.is_none());
    assert!(app.saves_states.snapshots.report_for.is_none());
    let shown = render_backups(&context, &mut app);
    assert!(has_text(&shown, "taking unusually long"), "{shown:?}");
    assert!(has_text(&shown, "Try again"), "{shown:?}");
    // Try again sets the stuck read aside: a fresh one is started next, and
    // the old one's answer, if it ever comes, is not listed.
    read_again_now(&mut app);
    let panel = &app.saves_states.snapshots;
    assert!(panel.history_job.is_none() && panel.loaded_for.is_none());
    super::super::save_snapshots::history_received(
        &mut app,
        61,
        Ok((Default::default(), generation)),
    );
    assert!(app.saves_states.snapshots.report.is_none());
}

fn has_text(strings: &[String], wanted: &str) -> bool {
    strings.iter().any(|value| value.contains(wanted))
}

/// The last check before a Restore or Undo from the list: a list read for
/// another game (however it got there) starts nothing; it is dropped, read
/// again for the game shown, and the page says so.
#[test]
fn a_list_of_another_game_starts_no_restore_or_undo() {
    use super::super::save_snapshots::list_is_for_shown_game;
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let generation = app.saves_states.generation;
    let panel = &mut app.saves_states.snapshots;
    panel.wanted = Some((2, generation));
    panel.report = Some(Default::default());
    panel.report_for = Some((1, generation));
    panel.loaded_for = Some((1, generation));
    assert!(!list_is_for_shown_game(&mut app));
    let panel = &app.saves_states.snapshots;
    assert!(panel.report.is_none() && panel.report_for.is_none() && panel.loaded_for.is_none());
    let said = &panel.feedback.as_ref().expect("the page says why").1;
    assert!(said.contains("not read for the game shown now"), "{said}");
    // Its own list, read and not being read again: goes ahead.
    let panel = &mut app.saves_states.snapshots;
    panel.report = Some(Default::default());
    panel.report_for = Some((2, generation));
    assert!(list_is_for_shown_game(&mut app));
}
