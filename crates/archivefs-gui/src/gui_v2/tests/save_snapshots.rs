//! Blue game-page save snapshots: selection, missing saves, incompatible
//! profiles, stale snapshots, closure refusal and the supported create action.
use super::super::save_snapshots::{
    PRE_CHEAT_BADGE, RESTORE_UNAVAILABLE, RecordSnapshots, SnapshotReport, SnapshotTarget,
    closure_message, create, ensure_history, freshness_label, load_history, restore_button_text,
    snapshot_target,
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

/// One game's history read hanging on its drive never keeps another game's
/// history away: opening game 2 asks for its own read at once, and game 1's
/// answer arriving late is never shown for game 2.
#[test]
fn a_hanging_history_read_for_one_game_never_keeps_another_games_history_away() {
    use super::backend::{Backend, Command, Event, Payload};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    let panel = &mut app.saves_states.snapshots;
    panel.root = Some(std::env::temp_dir().join("emuwiz-history-fixture-root"));
    panel.root_resolved = true;
    let target = || {
        vec![target_for(
            Path::new("/fixture/Mcd001.ps2"),
            StateEmulator::Pcsx2,
        )]
    };
    ensure_history(&mut app, 1, target(), None);
    let first = app
        .saves_states
        .snapshots
        .history_job
        .expect("game 1 is read");
    // Game 1 again while its read hangs: not asked twice.
    ensure_history(&mut app, 1, target(), None);
    ensure_history(&mut app, 2, target(), None);
    let second = app
        .saves_states
        .snapshots
        .history_job
        .expect("game 2 is read");
    assert_ne!(first, second, "game 2 does not wait for game 1");
    let asked = seen
        .try_iter()
        .filter(|(_, command)| matches!(command, Command::SaveSnapshotHistory { .. }))
        .count();
    assert_eq!(asked, 2);
    let generation = app.saves_states.generation;
    answers
        .send(Event::Finished {
            id: first,
            outcome: Ok(Payload::SaveSnapshotHistory {
                report: SnapshotReport::default(),
                generation,
            }),
        })
        .unwrap();
    app.poll(&context);
    let panel = &app.saves_states.snapshots;
    assert!(panel.report.is_none(), "game 1's answer is not shown");
    assert_eq!(panel.loaded_for, Some((2, generation)));
    assert_eq!(panel.history_job, Some(second));
    answers
        .send(Event::Finished {
            id: second,
            outcome: Ok(Payload::SaveSnapshotHistory {
                report: SnapshotReport::default(),
                generation,
            }),
        })
        .unwrap();
    app.poll(&context);
    assert!(app.saves_states.snapshots.report.is_some());
}

/// Review C, B1: another game's kept saves are never listed (with Restore
/// and Undo) on this game's page, while this game's read hangs or after it
/// failed. The failure is said, with Try again.
#[test]
fn another_games_kept_saves_are_never_shown_while_this_games_read_hangs_or_fails() {
    use super::backend::{Backend, Event};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let (requests, _seen) = std::sync::mpsc::channel();
    let (answers, events) = std::sync::mpsc::channel();
    app.backend = Backend::with_channels(requests, events);
    let generation = app.saves_states.generation;
    let panel = &mut app.saves_states.snapshots;
    panel.root = Some(std::env::temp_dir().join("emuwiz-history-fixture-root"));
    panel.root_resolved = true;
    panel.loaded_for = Some((1, generation));
    panel.report = Some(SnapshotReport::default());
    panel.report_game = Some(1);
    let target = vec![target_for(
        Path::new("/fixture/Mcd001.ps2"),
        StateEmulator::Pcsx2,
    )];
    ensure_history(&mut app, 2, target, None);
    let panel = &app.saves_states.snapshots;
    let job = panel.history_job.expect("game 2 is read");
    assert!(panel.report.is_none(), "game 1's list is gone at once");
    answers
        .send(Event::Finished {
            id: job,
            outcome: Err("The drive did not answer.".into()),
        })
        .unwrap();
    app.poll(&context);
    let panel = &app.saves_states.snapshots;
    assert!(panel.report.is_none(), "nor after game 2's read failed");
    assert_eq!(panel.history_job, None);
    assert_eq!(
        panel.history_failed.as_deref(),
        Some("The drive did not answer.")
    );
}
