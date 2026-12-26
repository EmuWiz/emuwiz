//! Blue game page: the SRAM restore journey through the real UI code. A
//! disposable synthetic cartridge/save only. Worker steps run through the
//! module's own functions with a fixed closure observer (never the live
//! process scan), and their outcomes are delivered as the backend would.
use super::super::save_snapshots::{self, snapshot_target};
use super::super::single_file_restore::{self as sfr, Dirs, Flow, Job, Outcome};
use super::*;
use archivefs_core::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};
use archivefs_core::{
    game_identity::{
        IdentityConfidence, IdentityEvidence, IdentityKind, IdentityProvenance, IdentityStatus,
    },
    sram_provenance::{Context, DirectoryIdentity, Object, OriginState, Scope, SramOrigin, Stamp},
};

struct Fixed(EmulatorQuiescence);
impl QuiescenceProvider for Fixed {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.0
    }
}
const CLOSED: Fixed = Fixed(EmulatorQuiescence::Closed);
const RUNNING: Fixed = Fixed(EmulatorQuiescence::Running);

struct World {
    dir: tempfile::TempDir,
    rom: std::path::PathBuf,
    save: std::path::PathBuf,
    record: PersistentStateRecord,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let rom = dir.path().join("games/Synthetic.gb");
        let save = dir.path().join("saves/Synthetic.srm");
        std::fs::create_dir_all(rom.parent().unwrap()).unwrap();
        std::fs::create_dir_all(save.parent().unwrap()).unwrap();
        std::fs::write(&rom, b"synthetic cartridge bytes").unwrap();
        std::fs::write(&save, b"CHECKPOINT-ONE").unwrap();
        let stamp = Stamp {
            device: 1,
            inode: 2,
            size: 8192,
            modified: 0,
            modified_ns: 0,
            changed: 0,
            changed_ns: 0,
            links: 1,
            mode: 0o100600,
            uid: 1,
        };
        let object = Object {
            path: rom.clone(),
            stamp,
            sha256: "synthetic-rom-digest".into(),
        };
        let identity = IdentityEvidence {
            kind: IdentityKind::LooseRomSha256,
            status: IdentityStatus::Verified,
            value: Some(object.sha256.clone()),
            confidence: IdentityConfidence::StructuredMetadata,
            provenance: IdentityProvenance {
                archive_path: rom.clone(),
                member_path: None,
                member_index: None,
                method: "fixture".into(),
            },
            diagnostic: "fixture".into(),
        };
        let mut record = state_record(PersistentStateType::NativeSave, StateEmulator::RetroArch);
        record.path = save.clone();
        record.sram_origin = Some(SramOrigin {
            state: OriginState::Associated,
            session: "session".into(),
            context: Context {
                cartridge: object.clone(),
                container: None,
                cartridge_identity: identity,
                core: object.clone(),
                executable: object.clone(),
                scope: Scope {
                    selected_executable: rom.clone(),
                    selected_core: rom.clone(),
                    configuration: object.clone(),
                    saves: dir.path().join("saves"),
                    saves_identity: DirectoryIdentity {
                        device: 1,
                        inode: 3,
                    },
                    profile: "Native/User".into(),
                    effective_settings: None,
                    also_installed: Vec::new(),
                },
            },
            artifact: object,
            explanation: "witness".into(),
            made_with_cheats: false,
            adopted: None,
            continues_adopted: None,
        });
        Self {
            dir,
            rom,
            save,
            record,
        }
    }

    fn game(&self) -> Game {
        let mut archive = archive(1, "Synthetic", Some("Game Boy"));
        archive.absolute_path = self.rom.clone();
        Game::from_archive(archive)
    }

    fn dirs(&self) -> Dirs {
        Dirs {
            backup_root: self.dir.path().join("restore-backups"),
            receipt_root: self.dir.path().join("restore-receipts"),
            record_root: self.dir.path().join("state-records"),
        }
    }

    fn root(&self) -> std::path::PathBuf {
        self.dir.path().join("snapshots")
    }

    /// A fresh app, as after a restart: history is read from disk.
    fn app(&self, context: &egui::Context) -> App {
        let mut app = fixture(context);
        app.library = Arc::new(Library::new(vec![{
            let mut archive = archive(1, "Synthetic", Some("Game Boy"));
            archive.absolute_path = self.rom.clone();
            archive
        }]));
        app.saves_states.inventory = Some(saves_inventory(vec![self.record.clone()]));
        app.saves_states
            .single_file
            .dirs_for_tests(Some(self.dirs()));
        let panel = &mut app.saves_states.snapshots;
        panel.root = Some(self.root());
        panel.root_resolved = true;
        self.reload_history(&mut app);
        app
    }

    fn reload_history(&self, app: &mut App) {
        let target = snapshot_target(&self.record, &self.game()).unwrap();
        let dirs = self.dirs();
        let report = save_snapshots::load_history(
            &self.root(),
            &[target],
            &CLOSED,
            Some((&dirs.receipt_root, &dirs.backup_root)),
        );
        let generation = app.saves_states.generation;
        app.saves_states.snapshots.report = Some(report);
        app.saves_states.snapshots.loaded_for = Some((1, generation));
        app.saves_states.snapshots.wanted = Some((1, generation));
        app.saves_states.snapshots.report_for = Some((1, generation));
        app.saves_states.snapshots.shown = Some(super::super::single_file_restore::ShownGame {
            root: self.root(),
            targets: vec![snapshot_target(&self.record, &self.game()).unwrap()],
            game_content: None,
            dirs: Some(dirs),
        });
    }
}

fn game_page(context: &egui::Context, app: &mut App) -> egui::FullOutput {
    context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 2400.0),
            )),
            ..Default::default()
        },
        |context| {
            egui::CentralPanel::default().show(context, |ui| {
                super::super::saves_states::show(app, ui, Some(1));
            });
        },
    )
}

fn shown(context: &egui::Context, app: &mut App) -> Vec<String> {
    text(&game_page(context, app))
}

fn has(strings: &[String], wanted: &str) -> bool {
    strings.iter().any(|value| value.contains(wanted))
}

/// A real pointer click on the visible label. No backend job is started by
/// the labels clicked here (Cancel).
fn click(context: &egui::Context, app: &mut App, label: &str) {
    let first = game_page(context, app);
    let point = text_bounds(&first, label)
        .first()
        .unwrap_or_else(|| panic!("{label} is visible: {:?}", text(&first)))
        .center();
    for pressed in [true, false] {
        let mut events = vec![egui::Event::PointerMoved(point)];
        events.push(egui::Event::PointerButton {
            pos: point,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        });
        let _ = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 2400.0),
                )),
                events,
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    super::super::saves_states::show(app, ui, Some(1));
                });
            },
        );
    }
}

/// Runs `job` as the game page does (bound to the game shown, read afresh
/// by the worker), after first showing it is refused, with nothing changed,
/// when another game is shown.
fn checked(app: &App, world: &World, job: Job, observer: &dyn QuiescenceProvider) -> Outcome {
    let this_game = app
        .saves_states
        .snapshots
        .shown
        .clone()
        .expect("the page shows a game");
    let other_save = world.dir.path().join("Another game.srm");
    if !other_save.exists() {
        std::fs::write(&other_save, b"another game").unwrap();
    }
    let mut other_record = world.record.clone();
    other_record.path = other_save;
    let other_game = sfr::ShownGame {
        targets: snapshot_target(&other_record, &world.game())
            .into_iter()
            .collect(),
        ..this_game
    };
    let files = || {
        let mut files: Vec<_> = walk(world.dir.path())
            .into_iter()
            .filter(|path| !path.starts_with(world.dir.path().join("restore-receipts")))
            .map(|path| (std::fs::read(&path).ok(), path))
            .collect();
        files.sort_by(|a, b| a.1.cmp(&b.1));
        files
    };
    let before = files();
    let refused = sfr::run_with(
        Job::Checked {
            shown: Some(Box::new(other_game)),
            job: Box::new(job.clone()),
        },
        observer,
    );
    let why = match &refused {
        Outcome::Prepared(result) => result.as_ref().err().cloned(),
        Outcome::Applied { result, .. } => result.as_ref().err().cloned(),
        Outcome::Undone { result, .. } => result.as_ref().err().cloned(),
        Outcome::UndoneKeepingNewer { result, .. } => result.as_ref().err().cloned(),
    }
    .expect("refused for another game");
    assert!(why.contains("does not belong to the game shown"), "{why}");
    assert!(before == files(), "nothing changed on a refusal");
    sfr::run_with(sfr::for_shown_game(app, job), observer)
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(walk(&path));
        } else {
            found.push(path);
        }
    }
    found
}

fn prepare(world: &World, app: &mut App, observer: &dyn QuiescenceProvider) {
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    let snapshot = app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save].entries
        [0]
    .snapshot
    .clone();
    let outcome = sfr::run_with(
        Job::Prepare {
            snapshot: Box::new(snapshot),
            target: Box::new(target),
            records: world.dirs().record_root,
            working_copy: None,
        },
        observer,
    );
    sfr::receive(app, 0, outcome);
}

#[test]
fn sram_restore_and_undo_journey_through_the_game_page_including_restart() {
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    // A verified snapshot of the good save, then play on.
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    std::fs::write(&world.save, b"CHECKPOINT-TWO-LATER").unwrap();
    // Played on after the snapshot (whole-second timestamps).
    std::fs::File::options()
        .write(true)
        .open(&world.save)
        .unwrap()
        .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(120))
        .unwrap();
    let mut app = world.app(&context);

    // The snapshot is listed and Restore is offered as a preview, not a write.
    let strings = shown(&context, &mut app);
    for expected in ["Verified", "Preview restore", "Create snapshot"] {
        assert!(has(&strings, expected), "missing {expected}: {strings:?}");
    }
    assert!(!has(&strings, "Confirm restore"));

    // Preview names exactly what changes and offers Confirm / Cancel.
    prepare(&world, &mut app, &CLOSED);
    let strings = shown(&context, &mut app);
    for expected in [
        "Review this restore",
        "Synthetic.srm",
        "checksum verified",
        "Your current save: 20 bytes",
        "replaces this one file",
        "No other save is touched",
        "newer than this snapshot",
        "Confirm restore",
        "Cancel",
    ] {
        assert!(has(&strings, expected), "missing {expected}: {strings:?}");
    }
    assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-TWO-LATER");

    // Cancel is a real click and writes nothing.
    click(&context, &mut app, "Cancel");
    assert!(matches!(app.saves_states.single_file.flow, Flow::Idle));
    assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-TWO-LATER");
    assert!(!world.dirs().backup_root.exists());

    // Confirm (worker with the fixed observer): contents verified.
    prepare(&world, &mut app, &CLOSED);
    let Flow::Confirm(preview) = app.saves_states.single_file.flow.clone() else {
        panic!("preview expected")
    };
    let outcome = checked(
        &app,
        &world,
        Job::Apply {
            preview,
            dirs: world.dirs(),
        },
        &CLOSED,
    );
    sfr::receive(&mut app, 0, outcome);
    assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-ONE");
    let strings = shown(&context, &mut app);
    for expected in ["Save restored and verified", "Undo this restore"] {
        assert!(has(&strings, expected), "missing {expected}: {strings:?}");
    }

    // Restart: a fresh app finds the Undo from the journal alone.
    drop(app);
    let mut restarted = world.app(&context);
    let strings = shown(&context, &mut restarted);
    assert!(has(&strings, "Undo last restore"), "{strings:?}");
    let receipt = restarted
        .saves_states
        .snapshots
        .report
        .as_ref()
        .unwrap()
        .records[&world.save]
        .undoable
        .clone()
        .expect("undoable receipt after restart");

    // Undo (worker): original contents verified, and no Undo is offered again.
    let outcome = checked(
        &restarted,
        &world,
        Job::Undo {
            receipt,
            target: Box::new(target),
        },
        &CLOSED,
    );
    sfr::receive(&mut restarted, 0, outcome);
    assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-TWO-LATER");
    assert!(has(&shown(&context, &mut restarted), "Undo complete"));
    world.reload_history(&mut restarted);
    assert!(
        restarted
            .saves_states
            .snapshots
            .report
            .as_ref()
            .unwrap()
            .records[&world.save]
            .undoable
            .is_none(),
        "an undone restore is not offered for Undo again"
    );
}

#[test]
fn a_running_or_unknown_emulator_blocks_preview_confirm_restore_and_undo() {
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    std::fs::write(&world.save, b"CHECKPOINT-TWO-LATER").unwrap();
    let mut app = world.app(&context);

    // Preview while running: the reason is shown and Confirm is not offered.
    prepare(&world, &mut app, &RUNNING);
    let strings = shown(&context, &mut app);
    assert!(has(&strings, "Blocked:"), "{strings:?}");
    let Flow::Confirm(preview) = app.saves_states.single_file.flow.clone() else {
        panic!("preview expected")
    };
    assert!(!preview.preflight.ready());

    // Even a forced Apply is refused at the moment of the write.
    for state in [
        EmulatorQuiescence::Running,
        EmulatorQuiescence::Unknown,
        EmulatorQuiescence::CardInUse,
    ] {
        let outcome = sfr::run_with(
            Job::Apply {
                preview: preview.clone(),
                dirs: world.dirs(),
            },
            &Fixed(state),
        );
        let Outcome::Applied { result, .. } = outcome else {
            unreachable!()
        };
        assert!(result.is_err(), "{state:?}");
        assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-TWO-LATER");
    }

    // A restore that did happen cannot be undone while the emulator runs or is ambiguous.
    prepare(&world, &mut app, &CLOSED);
    let Flow::Confirm(ok) = app.saves_states.single_file.flow.clone() else {
        panic!()
    };
    let Outcome::Applied { result, .. } = sfr::run_with(
        Job::Apply {
            preview: ok,
            dirs: world.dirs(),
        },
        &CLOSED,
    ) else {
        unreachable!()
    };
    let (receipt, _) = result.unwrap();
    for state in [
        EmulatorQuiescence::Running,
        EmulatorQuiescence::Unknown,
        EmulatorQuiescence::CardInUse,
    ] {
        let outcome = sfr::run_with(
            Job::Undo {
                receipt: receipt.clone(),
                target: Box::new(target.clone()),
            },
            &Fixed(state),
        );
        let Outcome::Undone { result, .. } = outcome else {
            unreachable!()
        };
        assert!(result.is_err(), "{state:?}");
        assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-ONE");
    }
}

#[test]
fn only_witnessed_sram_of_this_game_is_offered_restore() {
    let world = World::new();
    let game = world.game();
    assert!(snapshot_target(&world.record, &game).is_ok());
    // Another cartridge's file, an unwitnessed save and a savestate never reach it.
    let mut other = game.clone();
    other.archive.absolute_path = "/games/other/Other.gb".into();
    assert!(snapshot_target(&world.record, &other).is_err());
    let mut plain = world.record.clone();
    plain.sram_origin = None;
    let plain_target = snapshot_target(&plain, &game);
    assert!(
        plain_target.is_err() || !sfr::restorable(&plain_target.unwrap()),
        "an unwitnessed file must never be typed as SRAM"
    );
    let mut state = world.record.clone();
    state.state_type = PersistentStateType::SaveState;
    let state_target = snapshot_target(&state, &game);
    assert!(state_target.is_err() || !sfr::restorable(&state_target.unwrap()));
}

// ---- Night Watch II regressions (uncommitted; FAIL on 571d4afb while the defects exist) ----

fn nw2_deliver(
    context: &egui::Context,
    app: &mut App,
    id: u64,
    outcome: Result<super::super::backend::Payload, String>,
) {
    let (sender, receiver) = std::sync::mpsc::channel();
    app.backend.rx = receiver;
    sender
        .send(super::super::backend::Event::Finished { id, outcome })
        .unwrap();
    app.poll(context);
}

/// NW2-B-03: a failed single-file restore must not be recorded as a success.
#[test]
fn nw2_b03_failed_single_file_restore_is_recorded_as_failed_in_activity() {
    let context = egui::Context::default();
    let world = World::new();
    let mut app = world.app(&context);
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    let id = app.activity.queue_with(
        "Restoring a save",
        Route::Section(Section::Activity),
        activity::CancelPolicy::SafeNow,
    );
    app.activity.start(id);
    app.saves_states.single_file.job = Some(id);
    nw2_deliver(
        &context,
        &mut app,
        id,
        Ok(super::super::backend::Payload::SingleFileRestore(Box::new(
            Outcome::Applied {
                target: Box::new(target),
                result: Err(
                    "The restore could not be reversed safely. Do not start the emulator.".into(),
                ),
                working_copy_of: None,
            },
        ))),
    );
    assert!(!app.activity.jobs[&id].active(), "job settled");
    assert_eq!(
        app.activity.failed(),
        1,
        "a failed restore was recorded as a success in Activity"
    );
}

/// NW2-B-04: a worker failure must release the single-file job slot.
#[test]
fn nw2_b04_worker_failure_releases_single_file_job() {
    let context = egui::Context::default();
    let world = World::new();
    let mut app = world.app(&context);
    let id = app.activity.queue_with(
        "Restoring a save",
        Route::Section(Section::Activity),
        activity::CancelPolicy::SafeNow,
    );
    app.activity.start(id);
    app.saves_states.single_file.job = Some(id);
    nw2_deliver(&context, &mut app, id, Err("worker stopped".into()));
    assert_eq!(
        app.saves_states.single_file.job, None,
        "Restore/Undo stay disabled until restart"
    );
}

/// NW2-B-03: a snapshot that was not created must reach Activity as a
/// failure; the inline feedback and the activity entry must agree.
#[test]
fn nw2_b03_failed_snapshot_creation_is_recorded_as_failed_in_activity() {
    let context = egui::Context::default();
    let world = World::new();
    let mut app = world.app(&context);
    let id = app.activity.queue_with(
        "Creating a save snapshot",
        Route::Section(Section::Activity),
        activity::CancelPolicy::SafeNow,
    );
    app.activity.start(id);
    app.saves_states.snapshots.create_job = Some(id);
    nw2_deliver(
        &context,
        &mut app,
        id,
        Ok(super::super::backend::Payload::SaveSnapshotCreated {
            result: Err("The emulator is running, so the snapshot was not created.".into()),
        }),
    );
    let job = &app.activity.jobs[&id];
    assert_eq!(job.phase, activity::Phase::Failed, "{}", job.summary);
    assert_eq!(app.activity.failed(), 1);
    assert_eq!(app.saves_states.snapshots.create_job, None);
    assert_eq!(
        app.saves_states.snapshots.feedback,
        Some((
            false,
            "The emulator is running, so the snapshot was not created.".to_string()
        ))
    );
    assert_eq!(app.activity.jobs[&id].technical, job.summary);
}

/// NW2-B-04: after a worker failure, a stale Confirm is dropped and the
/// person is told inline that the step did not finish.
#[test]
fn nw2_b04_worker_failure_drops_stale_confirm_and_explains_inline() {
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    let mut app = world.app(&context);
    prepare(&world, &mut app, &CLOSED);
    assert!(matches!(
        app.saves_states.single_file.flow,
        Flow::Confirm(_)
    ));
    let id = app.activity.queue_with(
        "Restoring a save",
        Route::Section(Section::Activity),
        activity::CancelPolicy::SafeNow,
    );
    app.activity.start(id);
    app.saves_states.single_file.job = Some(id);
    nw2_deliver(
        &context,
        &mut app,
        id,
        Err("The background operation stopped unexpectedly.".into()),
    );
    assert_eq!(app.saves_states.single_file.job, None);
    assert!(matches!(app.saves_states.single_file.flow, Flow::Idle));
    let (path, ok, message) = app.saves_states.single_file.feedback.clone().unwrap();
    assert_eq!(path, world.save);
    assert!(!ok);
    assert!(message.starts_with("The step did not finish."), "{message}");
    assert!(message.contains("stopped unexpectedly"), "{message}");
    assert_eq!(app.saves_states.snapshots.loaded_for, None);
    assert_eq!(app.activity.failed(), 1);
}

/// Review of NW2-B-03: a restore or Undo that a program may have opened
/// during the write is amber inline ("check the save") and must be "Needs
/// attention" in Activity too, with the same message.
#[test]
fn nw2_b03_restore_or_undo_opened_during_the_write_is_recorded_as_needing_attention() {
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    // Played on after the snapshot, so there is something to restore.
    std::fs::write(&world.save, b"CHECKPOINT-TWO-LATER").unwrap();
    let mut app = world.app(&context);
    prepare(&world, &mut app, &CLOSED);
    let Flow::Confirm(preview) = app.saves_states.single_file.flow.clone() else {
        panic!("preview expected")
    };
    let Outcome::Applied { target, result, .. } = sfr::run_with(
        Job::Apply {
            preview,
            dirs: world.dirs(),
        },
        &CLOSED,
    ) else {
        unreachable!()
    };
    let (receipt, _) = result.unwrap();

    for (undo, expected) in [
        (false, "a program may have opened it during the restore"),
        (true, "a program may have opened it meanwhile"),
    ] {
        let id = app.activity.queue_with(
            "Restoring a save",
            Route::Section(Section::Activity),
            activity::CancelPolicy::SafeNow,
        );
        app.activity.start(id);
        app.saves_states.single_file.job = Some(id);
        let outcome = if undo {
            Outcome::Undone {
                receipt: receipt.clone(),
                target: target.clone(),
                result: Ok(true),
                damaged: None,
            }
        } else {
            Outcome::Applied {
                target: target.clone(),
                result: Ok((receipt.clone(), true)),
                working_copy_of: None,
            }
        };
        nw2_deliver(
            &context,
            &mut app,
            id,
            Ok(super::super::backend::Payload::SingleFileRestore(Box::new(
                outcome,
            ))),
        );
        let job = &app.activity.jobs[&id];
        assert_eq!(job.phase, activity::Phase::Failed, "{}", job.summary);
        assert!(job.summary.contains(expected), "{}", job.summary);
        let (_, ok, inline) = app.saves_states.single_file.feedback.clone().unwrap();
        assert!(!ok);
        assert_eq!(inline, job.summary);
        assert!(
            matches!(
                app.saves_states.single_file.flow,
                Flow::Done {
                    opened_during: true,
                    ..
                }
            ),
            "Undo stays reachable"
        );
    }
    assert_eq!(app.activity.failed(), 2);
}

/// Undo after the game was played since the restore (owner decision
/// 2026-12-06): the page offers it by name with an explanation, never as the
/// plain Undo; Cancel writes nothing; Confirm keeps the newer progress in a
/// verified backup and puts back the save from before the restore.
#[test]
fn undo_after_play_is_explained_cancellable_and_keeps_the_newer_progress() {
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    std::fs::write(&world.save, b"CHECKPOINT-TWO-LATER").unwrap();
    let mut app = world.app(&context);
    prepare(&world, &mut app, &CLOSED);
    let Flow::Confirm(preview) = app.saves_states.single_file.flow.clone() else {
        panic!("preview expected")
    };
    let outcome = checked(
        &app,
        &world,
        Job::Apply {
            preview,
            dirs: world.dirs(),
        },
        &CLOSED,
    );
    sfr::receive(&mut app, 0, outcome);
    assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-ONE");

    // The game is played: the plain Undo is no longer offered, the explained
    // one is.
    std::fs::write(&world.save, b"PLAYED-AFTER-THE-RESTORE").unwrap();
    // The page is still open on the restore it just did: its plain Undo and
    // "restored" message give way to the explained Undo once the history is
    // read again.
    world.reload_history(&mut app);
    let strings = shown(&context, &mut app);
    assert!(has(&strings, "Undo last restore\u{2026}"), "{strings:?}");
    assert!(!has(&strings, "Undo this restore"), "{strings:?}");
    assert!(!has(&strings, "Save restored and verified"), "{strings:?}");
    // And the same after a restart.
    let mut app = world.app(&context);
    let strings = shown(&context, &mut app);
    assert!(has(&strings, "Undo last restore\u{2026}"), "{strings:?}");
    let record = &app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save];
    assert!(record.undoable.is_none(), "the plain Undo would refuse");
    let receipt = record.played_since.clone().expect("played-since receipt");

    // Review step: what is replaced, and that the newer progress is kept first.
    click(&context, &mut app, "Undo last restore\u{2026}");
    let strings = shown(&context, &mut app);
    for expected in [
        "Undo this restore and replace the progress made since?",
        "You have played this game since the restore",
        "verified backup",
        "Undo and keep my newer progress",
        "Cancel",
    ] {
        assert!(has(&strings, expected), "missing {expected}: {strings:?}");
    }
    // Cancel writes nothing.
    click(&context, &mut app, "Cancel");
    assert!(matches!(app.saves_states.single_file.flow, Flow::Idle));
    assert_eq!(
        std::fs::read(&world.save).unwrap(),
        b"PLAYED-AFTER-THE-RESTORE"
    );

    // A running emulator refuses, and nothing is changed or kept.
    let backups_before = std::fs::read_dir(world.dirs().backup_root).unwrap().count();
    let outcome = sfr::run_with(
        Job::UndoKeepingNewer {
            receipt: receipt.clone(),
            target: Box::new(target.clone()),
            dirs: world.dirs(),
        },
        &RUNNING,
    );
    let Outcome::UndoneKeepingNewer { result, .. } = outcome else {
        unreachable!()
    };
    assert!(result.is_err());
    assert_eq!(
        std::fs::read(&world.save).unwrap(),
        b"PLAYED-AFTER-THE-RESTORE"
    );
    assert_eq!(
        std::fs::read_dir(world.dirs().backup_root).unwrap().count(),
        backups_before
    );

    // Confirmed with the emulator closed: the save from before the restore is
    // back, and the newer progress is kept where the message says.
    let outcome = checked(
        &app,
        &world,
        Job::UndoKeepingNewer {
            receipt,
            target: Box::new(target),
            dirs: world.dirs(),
        },
        &CLOSED,
    );
    sfr::receive(&mut app, 0, outcome);
    assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-TWO-LATER");
    let strings = shown(&context, &mut app);
    for expected in [
        "Undo complete",
        "progress you made since the restore is kept",
    ] {
        assert!(has(&strings, expected), "missing {expected}: {strings:?}");
    }
    fn files_named(dir: &std::path::Path, name: &str, found: &mut Vec<Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap().filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                files_named(&path, name, found);
            } else if path.file_name().is_some_and(|n| n == name) {
                found.push(std::fs::read(&path).unwrap());
            }
        }
    }
    let mut kept = Vec::new();
    files_named(&world.dirs().backup_root, "Synthetic.srm", &mut kept);
    assert!(
        kept.iter()
            .any(|bytes| bytes == b"PLAYED-AFTER-THE-RESTORE"),
        "the newer progress is among the verified backups"
    );
    // Neither Undo is offered again for the undone restore.
    world.reload_history(&mut app);
    let record = &app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save];
    assert!(record.undoable.is_none() && record.played_since.is_none());
}

/// Owner 2026-12-06: a multi-disc save carried over at Play shows its Undo
/// on the Saves page, as after a restart (read from disk), and Undo there
/// takes the copy away while the disc-named original stays.
#[test]
fn a_carried_multi_disc_save_has_its_undo_on_the_saves_page() {
    use archivefs_core::launch::multidisc_saves::{CarryRoots, carry_over, check_disc_saves};
    use archivefs_core::memory_card_inventory::restore_guard::CardWriteLease;
    struct LeaseClosed;
    impl QuiescenceProvider for LeaseClosed {
        fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
            EmulatorQuiescence::Closed
        }
        fn observe_under_card_lease(
            &self,
            _: &DirectorySaveBinding,
            _: &CardWriteLease,
        ) -> EmulatorQuiescence {
            EmulatorQuiescence::Closed
        }
        fn observe_missing_target(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
            EmulatorQuiescence::Closed
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let saves = dir.path().join("saves");
    std::fs::create_dir_all(&saves).unwrap();
    let original = saves.join("Quest (Disc 1).srm");
    std::fs::write(&original, b"disc one progress").unwrap();
    let discs = vec![
        dir.path().join("Quest (Disc 1).cue"),
        dir.path().join("Quest (Disc 2).cue"),
    ];
    let check = check_disc_saves(
        &saves,
        &dir.path().join("cache/feed.m3u"),
        &discs,
        &[],
        &dir.path().join("answers.json"),
    );
    let dirs = Dirs {
        backup_root: dir.path().join("restore-backups"),
        receipt_root: dir.path().join("restore-receipts"),
        record_root: dir.path().join("state-records"),
    };
    let roots = CarryRoots {
        snapshots: dir.path().join("snapshots"),
        backups: dirs.backup_root.clone(),
        receipts: dirs.receipt_root.clone(),
    };
    carry_over(
        &check,
        &check.offered[0],
        &roots,
        "quest",
        &LeaseClosed,
        1_790_000_000,
    )
    .unwrap();

    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dirs_again = dirs.clone();
    app.saves_states.single_file.dirs_for_tests(Some(dirs));
    let page = |app: &mut App| {
        text(&context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1280.0, 2400.0),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    super::super::saves_states::show(app, ui, None);
                });
            },
        ))
    };
    let strings = page(&mut app);
    assert!(
        has(&strings, "Multi-disc saves carried over"),
        "{strings:?}"
    );
    assert!(has(&strings, "feed.srm"), "{strings:?}");
    assert!(has(&strings, "Undo carry-over"), "{strings:?}");
    // Undo, as the button's job runs it.
    let receipt = sfr::carried_receipts(
        &dir.path().join("restore-receipts"),
        &dir.path().join("restore-backups"),
    )
    .remove(0);
    // On a game page: listed only on the page of the game whose save place
    // it was carried onto, and its Undo checked against that game.
    let carried_target = sfr::carried_target_for_tests(&receipt);
    let this_game = sfr::ShownGame {
        root: dir.path().join("snapshots"),
        targets: vec![carried_target.clone()],
        game_content: None,
        dirs: Some(dirs_again.clone()),
    };
    let mut elsewhere = carried_target.clone();
    elsewhere.location.path = saves.join("Another game.srm");
    let other_game = sfr::ShownGame {
        targets: vec![elsewhere],
        ..this_game.clone()
    };
    let game_page = |app: &mut App| {
        text(&context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                sfr::show_carried(ui, app, Some(7));
            });
        }))
    };
    let generation = app.saves_states.generation;
    app.saves_states.snapshots.wanted = Some((7, generation));
    app.saves_states.snapshots.shown = Some(other_game.clone());
    assert!(!has(&game_page(&mut app), "Undo carry-over"));
    app.saves_states.snapshots.shown = Some(this_game.clone());
    assert!(has(&game_page(&mut app), "Undo carry-over"));
    // Shown for another game number than the page's: nothing listed.
    app.saves_states.snapshots.wanted = Some((8, generation));
    assert!(!has(&game_page(&mut app), "Undo carry-over"));
    let job = Job::Undo {
        target: Box::new(carried_target),
        receipt: Box::new(receipt),
    };
    let refused = sfr::run_with(
        Job::Checked {
            shown: Some(Box::new(other_game)),
            job: Box::new(job.clone()),
        },
        &LeaseClosed,
    );
    assert!(
        matches!(&refused, Outcome::Undone { result: Err(why), .. } if why.contains("does not belong")),
        "refused for another game"
    );
    assert!(check.target.exists(), "nothing taken away on a refusal");
    let outcome = sfr::run_with(
        Job::Checked {
            shown: Some(Box::new(this_game)),
            job: Box::new(job),
        },
        &LeaseClosed,
    );
    assert!(
        matches!(&outcome, Outcome::Undone { result: Ok(_), .. }),
        "undone"
    );
    assert!(!check.target.exists(), "the copy is taken away");
    assert_eq!(std::fs::read(&original).unwrap(), b"disc one progress");
}

#[test]
fn a_save_on_a_drive_emuwiz_cannot_watch_explains_before_any_preview_and_offers_a_copy() {
    // Owner 2026-12-22: on a network or special drive the write is refused
    // whatever the person does, so the page says so before a preview, never
    // asks them to close the emulator, and offers the local copy instead.
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    let mut app = world.app(&context);
    app.saves_states
        .snapshots
        .report
        .as_mut()
        .unwrap()
        .records
        .get_mut(&world.save)
        .unwrap()
        .unwatchable = Some(archivefs_core::save_storage_guard::UnwatchableSave {
        filesystem: "NFS".into(),
        cannot_copy: None,
    });
    let strings = shown(&context, &mut app);
    for expected in [
        "EmuWiz can't change saves in this folder.",
        "Copy the save to a drive in this computer first",
        "Copy this save to this computer",
        "Advanced details",
        // Beside the switched-off restore, not only in its hover.
        save_snapshots::RESTORE_NOT_OFFERED_HERE,
    ] {
        assert!(has(&strings, expected), "missing {expected}: {strings:?}");
    }
    assert!(
        !strings
            .iter()
            .any(|line| line.to_lowercase().contains("close it")),
        "{strings:?}"
    );
    // The button itself is shown (not just the help sentence naming it).
    let output = game_page(&context, &mut app);
    assert!(
        !super::text_bounds(&output, "Preview restore…").is_empty(),
        "{strings:?}"
    );
    // The disabled Preview restore starts nothing.
    click(&context, &mut app, "Preview restore…");
    assert!(app.saves_states.single_file.job.is_none());
    assert!(matches!(app.saves_states.single_file.flow, Flow::Idle));
    assert!(!has(&shown(&context, &mut app), "Review this restore"));
}

#[test]
fn on_a_drive_emuwiz_cannot_watch_a_checked_copy_can_still_be_made_and_is_named_apart() {
    // Owner 2026-12-22: keep safe backups wherever the save can be read, and
    // tell a readable, unchanged copy apart from a backup made while the
    // emulator was closed.
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    let mut app = world.app(&context);
    let records = &mut app.saves_states.snapshots.report.as_mut().unwrap().records;
    let record = records.get_mut(&world.save).unwrap();
    record.unwatchable = Some(archivefs_core::save_storage_guard::UnwatchableSave {
        filesystem: "NFS".into(),
        cannot_copy: None,
    });
    record.emulator_use = Some(archivefs_core::save_snapshots::EmulatorUseStatus::Unknown);
    let mut checked = record.entries[0].clone();
    checked.snapshot.manifest.made_while_unsure = true;
    checked.snapshot.storage_path = checked.snapshot.storage_path.with_extension("checked");
    record.entries.insert(0, checked);

    let strings = shown(&context, &mut app);
    for expected in [
        archivefs_core::save_snapshots::CHECKED_COPY,
        archivefs_core::save_snapshots::SAFE_BACKUP,
        "EmuWiz read the save twice and both readings matched",
        "EmuWiz never removes checked copies by itself.",
        "Checked copies folder:",
    ] {
        assert!(has(&strings, expected), "missing {expected}: {strings:?}");
    }
    // Create snapshot is offered and starts a job.
    click(&context, &mut app, "Create snapshot");
    assert!(app.saves_states.snapshots.create_job.is_some());
}

#[test]
fn a_finished_local_copy_is_shown_with_where_it_is_and_that_the_game_uses_the_original() {
    let context = egui::Context::default();
    let world = World::new();
    let mut app = world.app(&context);
    let copy = archivefs_core::save_storage_guard::LocalCopy {
        path: world.dir.path().join("copies/Synthetic.srm"),
        sha256: "ab".repeat(32),
        bytes: 14,
    };
    app.saves_states.snapshots.local_copy.job = Some(7);
    let (message, ok) =
        save_snapshots::local_copy_received(&mut app, 7, world.save.clone(), Ok(copy.clone()));
    assert!(ok);
    assert!(message.contains(&copy.path.display().to_string()));
    assert!(message.contains("but the game still uses the original save at"));
    assert!(message.contains("copy the working copy over the original"));
    assert!(app.saves_states.snapshots.local_copy.job.is_none());
    let (message, ok) = save_snapshots::local_copy_received(
        &mut app,
        8,
        world.save.clone(),
        Err(archivefs_core::save_storage_guard::CopyStopped::OriginalChanged),
    );
    assert!(!ok);
    assert!(message.starts_with("No copy was made"));
}

#[test]
fn a_backup_goes_into_the_working_copy_and_back_and_the_original_is_never_touched() {
    // Owner 2026-12-22: the verified copy on this computer is genuinely
    // usable: a backup can be restored into it (and undone) under the normal
    // rules, the page tells the copy and the original apart, and nothing is
    // ever written to the save the game uses.
    use archivefs_core::save_storage_guard::{
        LocalCopy, record_working_copy, working_copy_root_beside,
    };
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    std::fs::write(&world.save, b"CHECKPOINT-TWO-LATER").unwrap();
    let local = world.dir.path().join("this-computer");
    std::fs::create_dir(&local).unwrap();
    let copy_path = local.join("Synthetic.srm");
    std::fs::write(&copy_path, b"CHECKPOINT-TWO-LATER").unwrap();
    let record = record_working_copy(
        &working_copy_root_beside(&world.root()),
        &world.save,
        &LocalCopy {
            path: copy_path.clone(),
            sha256: String::new(),
            bytes: 20,
        },
    )
    .unwrap();
    let mut app = world.app(&context);
    let strings = shown(&context, &mut app);
    for expected in [
        "Working copy on this computer",
        "but the game still uses the original save at",
        "copy the working copy over the original",
        "Restore into the working copy",
        "Open the copy in Save Editor",
    ] {
        assert!(has(&strings, expected), "missing {expected}: {strings:?}");
    }

    // Preview into the copy names the copy and the untouched original.
    let snapshot = app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save].entries
        [0]
    .snapshot
    .clone();
    let on_copy = save_snapshots::copy_target(&target, &record);
    let outcome = checked(
        &app,
        &world,
        Job::Prepare {
            snapshot: Box::new(snapshot.clone()),
            target: Box::new(on_copy.clone()),
            records: world.dirs().record_root,
            working_copy: Some(Box::new(record.clone())),
        },
        &CLOSED,
    );
    sfr::receive(&mut app, 0, outcome);
    let Flow::Confirm(preview) = app.saves_states.single_file.flow.clone() else {
        panic!(
            "preview expected: {:?}",
            app.saves_states.single_file.feedback
        )
    };
    let strings = shown(&context, &mut app);
    for expected in ["Working copy:", "which is not changed", "Confirm restore"] {
        assert!(has(&strings, expected), "missing {expected}: {strings:?}");
    }
    let outcome = checked(
        &app,
        &world,
        Job::Apply {
            preview,
            dirs: world.dirs(),
        },
        &CLOSED,
    );
    let (message, ok) = sfr::receive(&mut app, 0, outcome);
    assert!(ok, "{message}");
    assert!(
        message.starts_with("Working copy restored and verified"),
        "{message}"
    );
    assert!(message.contains("was not changed"), "{message}");
    assert_eq!(std::fs::read(&copy_path).unwrap(), b"CHECKPOINT-ONE");
    assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-TWO-LATER");

    // Its Undo is offered on the copy, and puts the copy back.
    world.reload_history(&mut app);
    let entry = app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save]
        .working_copies[0]
        .clone();
    assert!(
        app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save]
            .undoable
            .is_none(),
        "the original has no restore to undo"
    );
    let receipt = entry.undoable.expect("undo of the restore into the copy");
    let outcome = checked(
        &app,
        &world,
        Job::Undo {
            receipt,
            target: Box::new(on_copy),
        },
        &CLOSED,
    );
    sfr::receive(&mut app, 0, outcome);
    assert_eq!(std::fs::read(&copy_path).unwrap(), b"CHECKPOINT-TWO-LATER");
    assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-TWO-LATER");

    // A backup never goes into a file that is not that save's working copy.
    let stranger = archivefs_core::save_storage_guard::WorkingCopy {
        original: world.dir.path().join("saves/Other.srm"),
        ..record.clone()
    };
    let outcome = sfr::run_with(
        Job::Prepare {
            snapshot: Box::new(snapshot),
            target: Box::new(save_snapshots::copy_target(&target, &record)),
            records: world.dirs().record_root,
            working_copy: Some(Box::new(stranger)),
        },
        &CLOSED,
    );
    assert!(matches!(outcome, Outcome::Prepared(Err(_))));
}

#[test]
fn a_save_emuwiz_cannot_copy_yet_says_so_instead_of_offering_nothing() {
    let context = egui::Context::default();
    let world = World::new();
    let mut app = world.app(&context);
    app.saves_states
        .snapshots
        .report
        .as_mut()
        .unwrap()
        .records
        .get_mut(&world.save)
        .unwrap()
        .unwatchable = Some(archivefs_core::save_storage_guard::UnwatchableSave {
        filesystem: "NFS".into(),
        cannot_copy: Some(archivefs_core::save_storage_guard::CANNOT_COPY_YET),
    });
    let strings = shown(&context, &mut app);
    assert!(
        has(
            &strings,
            "EmuWiz can't make a working copy of this save yet"
        ),
        "{strings:?}"
    );
    assert!(
        !has(&strings, "Copy this save to this computer"),
        "{strings:?}"
    );
    assert!(
        !has(&strings, "Copy the save to a drive in this computer first"),
        "a save that cannot be copied is not told to copy it: {strings:?}"
    );
}

#[test]
fn restoring_a_checked_copy_shows_its_limits_before_anything_is_confirmed() {
    // Owner 2026-12-22: matching readings show only that the contents were
    // the same at two moments. The review says so before Confirm restore.
    use archivefs_core::save_storage_guard::{
        LocalCopy, record_working_copy, working_copy_root_beside,
    };
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    let local = world.dir.path().join("this-computer");
    std::fs::create_dir(&local).unwrap();
    let copy_path = local.join("Synthetic.srm");
    std::fs::write(&copy_path, b"CHECKPOINT-TWO-LATER").unwrap();
    let record = record_working_copy(
        &working_copy_root_beside(&world.root()),
        &world.save,
        &LocalCopy {
            path: copy_path.clone(),
            sha256: String::new(),
            bytes: 20,
        },
    )
    .unwrap();
    let mut app = world.app(&context);
    let mut snapshot = app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save]
        .entries[0]
        .snapshot
        .clone();
    snapshot.manifest.made_while_unsure = true;
    let outcome = sfr::run_with(
        Job::Prepare {
            snapshot: Box::new(snapshot),
            target: Box::new(save_snapshots::copy_target(&target, &record)),
            records: world.dirs().record_root,
            working_copy: Some(Box::new(record)),
        },
        &CLOSED,
    );
    sfr::receive(&mut app, 0, outcome);
    assert!(matches!(
        app.saves_states.single_file.flow,
        Flow::Confirm(_)
    ));
    let strings = shown(&context, &mut app);
    for expected in [
        archivefs_core::save_snapshots::CHECKED_COPY,
        "only that the contents were the same at those two moments",
        "Confirm restore",
    ] {
        assert!(has(&strings, expected), "missing {expected}: {strings:?}");
    }
    let limits = strings
        .iter()
        .position(|line| line.contains("only that the contents were the same"))
        .unwrap();
    let confirm = strings
        .iter()
        .position(|line| line.contains("Confirm restore"))
        .unwrap();
    assert!(limits < confirm, "{strings:?}");
    // Nothing is written until the person confirms.
    assert_eq!(std::fs::read(&copy_path).unwrap(), b"CHECKPOINT-TWO-LATER");
}

/// Owner design 2026-12-02: an existing RetroArch save state listed under a
/// game only by its file name is backed up without identity (always Try
/// restore). Its backups panel must load through the page's own history job;
/// before dev.10.6 the page left it out of that job, so the panel said
/// "Snapshots have not been checked yet." for ever.
#[test]
fn a_save_state_listed_by_its_file_name_has_its_backups_checked_and_can_be_backed_up() {
    let context = egui::Context::default();
    let world = World::new();
    let state = world.dir.path().join("saves/Synthetic.state1");
    std::fs::write(&state, b"STATE-BYTES").unwrap();
    let mut record = state_record(PersistentStateType::SaveState, StateEmulator::RetroArch);
    record.path = state.clone();
    record.game_identity.clear();
    let mut app = world.app(&context);
    app.saves_states.inventory = Some(saves_inventory(vec![record.clone()]));
    app.saves_states.name_matches.insert(
        state.clone(),
        archivefs_core::save_library::state_names::FilenameMatch::Unique(1),
    );
    // As when the page first opens for this game: nothing loaded yet.
    app.saves_states.snapshots.report = None;
    app.saves_states.snapshots.loaded_for = None;

    let mut strings = Vec::new();
    for _ in 0..500 {
        strings = shown(&context, &mut app);
        app.poll(&context);
        if app.saves_states.snapshots.history_job.is_none()
            && app.saves_states.snapshots.report.is_some()
        {
            strings = shown(&context, &mut app);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let report = app
        .saves_states
        .snapshots
        .report
        .as_ref()
        .expect("history loaded");
    assert!(
        report.records.contains_key(&state),
        "the state's backups were checked: {strings:?}"
    );
    assert!(
        !has(&strings, "Snapshots have not been checked yet."),
        "{strings:?}"
    );
    assert!(
        has(&strings, "No snapshots of this save yet."),
        "{strings:?}"
    );
    assert!(has(&strings, "Create snapshot"), "{strings:?}");
}

/// An untied RetroArch battery save listed under the game by its file name.
fn untied_battery_save(world: &World, app: &mut App, unwatchable: bool) -> std::path::PathBuf {
    let save = world.dir.path().join("saves/Synthetic (Europe).srm");
    std::fs::write(&save, b"UNTIED-SAVE").unwrap();
    let mut record = state_record(PersistentStateType::NativeSave, StateEmulator::RetroArch);
    record.path = save.clone();
    record.game_identity.clear();
    record.sram_origin = None;
    let mut records = app.saves_states.inventory.as_ref().unwrap().records.clone();
    records.push(record);
    app.saves_states.inventory = Some(saves_inventory(records));
    app.saves_states.name_matches.insert(
        save.clone(),
        archivefs_core::save_library::state_names::FilenameMatch::Unique(1),
    );
    let reason = unwatchable.then(|| archivefs_core::save_storage_guard::UnwatchableSave {
        filesystem: "NFS".into(),
        cannot_copy: None,
    });
    let untied = &mut app.saves_states.snapshots.untied;
    untied.for_key = Some((1, app.saves_states.generation));
    untied.checked.insert(save.clone(), reason);
    save
}

fn count(strings: &[String], wanted: &str) -> usize {
    strings
        .iter()
        .filter(|value| value.contains(wanted))
        .count()
}

#[test]
fn an_untied_save_on_a_network_drive_gets_the_notice_and_a_copy_that_claims_no_owner() {
    use archivefs_core::save_storage_guard::{CANNOT_CHANGE_HERE, NOT_SURE_WHOSE};
    let context = egui::Context::default();
    let world = World::new();
    let mut app = world.app(&context);
    untied_battery_save(&world, &mut app, true);
    let strings = shown(&context, &mut app);
    assert_eq!(count(&strings, NOT_SURE_WHOSE), 1, "{strings:?}");
    assert!(has(&strings, &CANNOT_CHANGE_HERE[..40]), "{strings:?}");
    assert!(
        has(&strings, "Copy this save to this computer"),
        "{strings:?}"
    );
    // Never a snapshot or backup of the game for it, and no stuck panel.
    assert!(
        !has(&strings, "Snapshots have not been checked yet."),
        "{strings:?}"
    );
    assert_eq!(
        count(&strings, "Create snapshot"),
        1,
        "only the tied save's: {strings:?}"
    );
}

#[test]
fn an_untied_save_on_an_ordinary_drive_says_how_backups_start_and_offers_nothing_else() {
    use archivefs_core::save_storage_guard::{BACKUPS_START_WHEN_TRACKED, NOT_SURE_WHOSE};
    let context = egui::Context::default();
    let world = World::new();
    let mut app = world.app(&context);
    untied_battery_save(&world, &mut app, false);
    let strings = shown(&context, &mut app);
    assert!(
        has(&strings, &BACKUPS_START_WHEN_TRACKED[..60]),
        "{strings:?}"
    );
    assert!(!has(&strings, NOT_SURE_WHOSE), "{strings:?}");
    assert_eq!(
        count(&strings, "Copy this save to this computer"),
        0,
        "{strings:?}"
    );
    assert!(
        !has(&strings, "Snapshots have not been checked yet."),
        "{strings:?}"
    );
}

#[test]
fn a_tied_save_on_a_network_drive_still_gets_exactly_one_notice() {
    use archivefs_core::save_storage_guard::NOT_SURE_WHOSE;
    let context = egui::Context::default();
    let world = World::new();
    let mut app = world.app(&context);
    let reason = archivefs_core::save_storage_guard::UnwatchableSave {
        filesystem: "NFS".into(),
        cannot_copy: None,
    };
    let sentence = reason.sentence();
    let record = app
        .saves_states
        .snapshots
        .report
        .as_mut()
        .unwrap()
        .records
        .get_mut(&world.save)
        .unwrap();
    record.unwatchable = Some(reason);
    let strings = shown(&context, &mut app);
    assert_eq!(count(&strings, sentence), 1, "{strings:?}");
    assert!(!has(&strings, NOT_SURE_WHOSE), "{strings:?}");
    // With an untied save beside it: one notice each, the untied one marked.
    untied_battery_save(&world, &mut app, true);
    let strings = shown(&context, &mut app);
    assert_eq!(count(&strings, sentence), 2, "{strings:?}");
    assert_eq!(count(&strings, NOT_SURE_WHOSE), 1, "{strings:?}");
}

#[test]
fn a_copy_of_an_untied_save_is_made_on_the_worker_and_never_remembered_as_the_games() {
    use archivefs_core::save_storage_guard::{working_copies_of, working_copy_root_beside};
    let context = egui::Context::default();
    let world = World::new();
    let mut app = world.app(&context);
    let save = untied_battery_save(&world, &mut app, true);
    let folder = world.dir.path().join("this-computer");
    std::fs::create_dir(&folder).unwrap();
    app.start_save_local_copy(save.clone(), folder.clone(), false);
    for _ in 0..500 {
        app.poll(&context);
        if app.saves_states.snapshots.local_copy.job.is_none() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let copy = &app.saves_states.snapshots.local_copy;
    assert!(copy.untied);
    let Some(Ok(done)) = &copy.result else {
        panic!("copied: {:?}", copy.result);
    };
    assert_eq!(std::fs::read(&done.path).unwrap(), b"UNTIED-SAVE");
    assert_eq!(
        std::fs::read(&save).unwrap(),
        b"UNTIED-SAVE",
        "original only read"
    );
    assert!(
        working_copies_of(&working_copy_root_beside(&world.root()), &save).is_empty(),
        "no working copy is recorded for a save EmuWiz is not sure about"
    );
    let strings = shown(&context, &mut app);
    assert!(
        has(
            &strings,
            "EmuWiz isn't sure this save belongs to this game, so the copy is not kept"
        ),
        "{strings:?}"
    );
    assert!(has(&strings, "Open folder"), "{strings:?}");
    assert!(
        !has(&strings, "Working copy on this computer"),
        "{strings:?}"
    );
}

/// Reviewer A B1: a save STATE listed only by its file name is never treated
/// as certain on such a drive: it is said EmuWiz isn't sure, and its copy is
/// not remembered as the game's working copy.
#[test]
fn a_state_matched_by_name_on_a_network_drive_is_never_treated_as_certain() {
    use archivefs_core::save_storage_guard::NOT_SURE_WHOSE;
    let context = egui::Context::default();
    let world = World::new();
    let state = world.dir.path().join("saves/Synthetic.state1");
    std::fs::write(&state, b"STATE-BYTES").unwrap();
    let mut record = state_record(PersistentStateType::SaveState, StateEmulator::RetroArch);
    record.path = state.clone();
    record.game_identity.clear();
    let mut app = world.app(&context);
    app.saves_states.inventory = Some(saves_inventory(vec![record]));
    app.saves_states.name_matches.insert(
        state.clone(),
        archivefs_core::save_library::state_names::FilenameMatch::Unique(1),
    );
    app.saves_states
        .snapshots
        .report
        .as_mut()
        .unwrap()
        .records
        .insert(
            state.clone(),
            save_snapshots::RecordSnapshots {
                emulator_use: Some(archivefs_core::save_snapshots::EmulatorUseStatus::Unknown),
                unwatchable: Some(archivefs_core::save_storage_guard::UnwatchableSave {
                    filesystem: "NFS".into(),
                    cannot_copy: None,
                }),
                ..Default::default()
            },
        );
    let strings = shown(&context, &mut app);
    assert_eq!(count(&strings, NOT_SURE_WHOSE), 1, "{strings:?}");
    assert!(
        has(&strings, "Copy this save to this computer"),
        "{strings:?}"
    );
    // The copy it offers is the untied kind: the worker records no working
    // copy for it (a_copy_of_an_untied_save_is_made_on_the_worker_...).
    let target = save_snapshots::filename_target(
        &app.saves_states.inventory.as_ref().unwrap().records[0],
        &world.game(),
    );
    assert!(target.owner_unproven);
}

/// Reviewer A: the untied check never answering holds up nothing else: the
/// page still lists the tied save's backups, and says nothing about the
/// untied save's drive or backups until an answer comes.
#[test]
fn an_untied_check_that_never_answers_holds_up_nothing_and_claims_nothing() {
    use archivefs_core::save_storage_guard::{BACKUPS_START_WHEN_TRACKED, NOT_SURE_WHOSE};
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    let mut app = world.app(&context);
    let save = untied_battery_save(&world, &mut app, false);
    let untied = &mut app.saves_states.snapshots.untied;
    untied.checked.clear();
    untied.job = Some(9_999);
    let strings = shown(&context, &mut app);
    assert!(has(&strings, "Checking this save"), "{strings:?}");
    assert!(
        !has(&strings, &BACKUPS_START_WHEN_TRACKED[..60]),
        "{strings:?}"
    );
    assert!(!has(&strings, NOT_SURE_WHOSE), "{strings:?}");
    assert!(
        has(&strings, "Create snapshot"),
        "the tied save is unaffected: {strings:?}"
    );
    // On the real worker: a check stuck on its drive does not hold up the
    // history job sent after it.
    let hung = world.dir.path().join("saves/hang-forever.srm");
    std::fs::write(&hung, b"x").unwrap();
    app.saves_states.snapshots.untied.job = None;
    app.start_untied_check(vec![(StateEmulator::RetroArch, hung)], (1, 0));
    let stuck = app.saves_states.snapshots.untied.job;
    app.saves_states.snapshots.report = None;
    let shown_game = app.saves_states.snapshots.wanted.expect("a game is shown");
    app.start_snapshot_history(world.root(), vec![target], None, shown_game);
    for _ in 0..500 {
        app.poll(&context);
        if app.saves_states.snapshots.report.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let report = app.saves_states.snapshots.report.as_ref();
    let still_waiting = app.saves_states.snapshots.untied.job == stuck;
    save_snapshots::RELEASE_HUNG_CHECK.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(
        report.is_some_and(|report| report.records.contains_key(&world.save)),
        "the history came back while the drive check hung"
    );
    assert!(still_waiting, "the hung check had not answered");
    let _ = save;
}

/// Reviewer A: when backups taken before Play with cheats are listed for an
/// untied save, the page does not say it keeps none.
#[test]
fn an_untied_save_with_backups_kept_before_cheats_is_not_said_to_have_none() {
    use archivefs_core::save_storage_guard::{
        BACKUPS_START_WHEN_TRACKED, BACKUPS_START_WHEN_TRACKED_SOME_KEPT,
    };
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    let mut app = world.app(&context);
    let save = untied_battery_save(&world, &mut app, false);
    let report = app.saves_states.snapshots.report.as_mut().unwrap();
    let mut kept = report.records[&world.save].entries[0].snapshot.clone();
    kept.manifest.original_save_path = save.clone();
    report.pre_cheat.push((
        kept,
        archivefs_core::save_library::pre_cheat::BackupMatch::ByFileName,
    ));
    let strings = shown(&context, &mut app);
    assert!(
        has(&strings, &BACKUPS_START_WHEN_TRACKED_SOME_KEPT[..80]),
        "{strings:?}"
    );
    assert!(
        !has(&strings, &BACKUPS_START_WHEN_TRACKED[..80]),
        "{strings:?}"
    );
}

/// The owner's fourth line: before a Restore pressed on a game page, the
/// worker reads the shown game's backups afresh from the page's own game and
/// goes on only if exactly this backup is among them. A backup listed for
/// another game (a stale list) is refused and nothing changes; an unknown
/// shown game refuses too.
#[test]
fn a_restore_goes_ahead_only_for_a_backup_of_the_game_shown() {
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    let app = world.app(&context);
    let snapshot = app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save].entries
        [0]
    .snapshot
    .clone();
    let before = std::fs::read(&world.save).unwrap();
    let prepare = || Job::Prepare {
        snapshot: Box::new(snapshot.clone()),
        target: Box::new(target.clone()),
        records: world.dirs().record_root,
        working_copy: None,
    };
    let checked = |shown: Option<sfr::ShownGame>| Job::Checked {
        shown: shown.map(Box::new),
        job: Box::new(prepare()),
    };
    // The game shown is this save's game: it goes ahead.
    let this_game = app.saves_states.snapshots.shown.clone().unwrap();
    let Outcome::Prepared(result) = sfr::run_with(checked(Some(this_game.clone())), &CLOSED) else {
        panic!("a preview outcome");
    };
    assert!(result.is_ok(), "{:?}", result.err());
    // Another game shown (its own save places, none of them this one): the
    // backup does not belong to it.
    let other_save = world.dir.path().join("Another game.srm");
    std::fs::write(&other_save, b"another game").unwrap();
    let mut other_record = world.record.clone();
    other_record.path = other_save;
    let other_game = sfr::ShownGame {
        targets: snapshot_target(&other_record, &world.game())
            .into_iter()
            .collect(),
        ..this_game
    };
    let Outcome::Prepared(result) = sfr::run_with(checked(Some(other_game)), &CLOSED) else {
        panic!("a preview outcome");
    };
    let why = result.expect_err("refused");
    assert!(why.contains("does not belong to the game shown"), "{why}");
    // The game shown unknown: refused.
    let Outcome::Prepared(result) = sfr::run_with(checked(None), &CLOSED) else {
        panic!("a preview outcome");
    };
    assert!(result.is_err());
    assert_eq!(std::fs::read(&world.save).unwrap(), before);
}

/// A preview, restore or Undo still running when another game is shown:
/// its confirmation or result never opens on the new game's page (where
/// that game's own Undo would otherwise be hidden behind it).
#[test]
fn a_step_that_ends_after_a_switch_opens_nothing_on_the_new_page() {
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    let mut app = world.app(&context);
    let generation = app.saves_states.generation;
    // Started on this game's page; another game shown before it ends.
    app.saves_states.single_file.started_for = app.saves_states.snapshots.wanted;
    app.saves_states.snapshots.wanted = Some((2, generation));
    prepare(&world, &mut app, &CLOSED);
    assert!(matches!(app.saves_states.single_file.flow, Flow::Idle));
    // Still the same page: the confirmation opens as before.
    app.saves_states.snapshots.wanted = Some((1, generation));
    app.saves_states.single_file.started_for = Some((1, generation));
    prepare(&world, &mut app, &CLOSED);
    assert!(matches!(
        app.saves_states.single_file.flow,
        Flow::Confirm(_)
    ));
}

/// ORACLE B1: a restore checked against the game shown still counts as a
/// save change for the save list's own check (as the step it carries); a
/// checked preview does not.
#[test]
fn a_checked_restore_still_counts_as_a_save_change() {
    use super::super::backend::{Command, SaveChange};
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    let mut app = world.app(&context);
    prepare(&world, &mut app, &CLOSED);
    let Flow::Confirm(preview) = app.saves_states.single_file.flow.clone() else {
        panic!("preview expected")
    };
    let apply = sfr::for_shown_game(
        &app,
        Job::Apply {
            preview,
            dirs: world.dirs(),
        },
    );
    assert_eq!(
        Command::SingleFileRestore(Box::new(apply)).save_change(),
        SaveChange::WhileRunning
    );
    let snapshot = app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save].entries
        [0]
    .snapshot
    .clone();
    let preview_job = sfr::for_shown_game(
        &app,
        Job::Prepare {
            snapshot: Box::new(snapshot),
            target: Box::new(target),
            records: world.dirs().record_root,
            working_copy: None,
        },
    );
    assert_eq!(
        Command::SingleFileRestore(Box::new(preview_job)).save_change(),
        SaveChange::None
    );
}

/// ORACLE R2: one save of the game whose folder is gone does not stop the
/// game's healthy save being restored through the check; a step on the gone
/// save is refused with the reason it could not be read, not as another
/// game's.
#[test]
fn a_gone_save_folder_never_blocks_the_games_healthy_save() {
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    let app = world.app(&context);
    let snapshot = app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save].entries
        [0]
    .snapshot
    .clone();
    let mut gone = target.clone();
    gone.location.path = world
        .dir
        .path()
        .join("drive-taken-away/saves/Synthetic.srm");
    let mut shown = app.saves_states.snapshots.shown.clone().unwrap();
    shown.targets.push(gone.clone());
    let job = |target: &save_snapshots::SnapshotTarget| Job::Checked {
        shown: Some(Box::new(shown.clone())),
        job: Box::new(Job::Prepare {
            snapshot: Box::new(snapshot.clone()),
            target: Box::new(target.clone()),
            records: world.dirs().record_root,
            working_copy: None,
        }),
    };
    let Outcome::Prepared(result) = sfr::run_with(job(&target), &CLOSED) else {
        panic!("a preview outcome");
    };
    assert!(result.is_ok(), "{:?}", result.err());
    let Outcome::Prepared(result) = sfr::run_with(job(&gone), &CLOSED) else {
        panic!("a preview outcome");
    };
    let why = result.expect_err("refused");
    assert!(
        why.contains("could not be read just now") && why.contains("cannot be found"),
        "{why}"
    );
}

/// ORACLE 2 / owner "until the current game's history loads successfully":
/// while the game's own list is being read again, Confirm restore is off with
/// the reason beside it and starts nothing; a step from the list is refused
/// too. Once the read is in, the same press goes ahead.
#[test]
fn a_new_step_waits_while_the_games_own_list_is_read_again() {
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    std::fs::write(&world.save, b"CHECKPOINT-TWO-LATER").unwrap();
    let mut app = world.app(&context);
    prepare(&world, &mut app, &CLOSED);
    world.reload_history(&mut app);
    let wanted = app.saves_states.snapshots.wanted;
    app.saves_states.snapshots.history_job = Some(4_242);
    app.saves_states.snapshots.history_for = wanted;
    app.saves_states.snapshots.history_started = Some(std::time::Instant::now());
    let strings = shown(&context, &mut app);
    assert!(
        has(&strings, save_snapshots::READ_AGAIN_WAIT),
        "{strings:?}"
    );
    assert!(
        has(&strings, "Review this restore"),
        "the preview stays readable: {strings:?}"
    );
    click(&context, &mut app, "Confirm restore");
    assert!(
        app.saves_states.single_file.job.is_none(),
        "nothing started while the list is read again"
    );
    assert!(!save_snapshots::list_is_for_shown_game(&mut app));
    assert!(
        app.saves_states.snapshots.report.is_some(),
        "the list is not thrown away"
    );
    // The read is in: the same press goes ahead.
    app.saves_states.snapshots.history_job = None;
    app.saves_states.snapshots.history_for = None;
    let strings = shown(&context, &mut app);
    assert!(
        !has(&strings, save_snapshots::READ_AGAIN_WAIT),
        "{strings:?}"
    );
    click(&context, &mut app, "Confirm restore");
    assert!(
        app.saves_states.single_file.job.is_some(),
        "the restore starts once the list is in"
    );
}

/// Stale Undo (owner 2026-12-24, "Game B can never restore Game A's
/// backups"; ORACLE's list): the worker itself refuses, directly before
/// anything is written, an Undo of game A's restore asked for game B's save
/// or for another game at the same place. Both saves stay byte-for-byte as
/// they were. A silent save folder refuses the Undo too, with the reason.
#[test]
fn an_undo_of_another_games_restore_or_on_a_silent_folder_changes_nothing() {
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    std::fs::write(&world.save, b"CHECKPOINT-TWO-LATER").unwrap();
    let mut app = world.app(&context);
    prepare(&world, &mut app, &CLOSED);
    let Flow::Confirm(preview) = app.saves_states.single_file.flow.clone() else {
        panic!("preview expected")
    };
    let outcome = checked(
        &app,
        &world,
        Job::Apply {
            preview,
            dirs: world.dirs(),
        },
        &CLOSED,
    );
    sfr::receive(&mut app, 0, outcome);
    assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-ONE");
    world.reload_history(&mut app);
    let receipt = app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save]
        .undoable
        .clone()
        .expect("game A's restore can be undone");

    // Game B's save, beside A's.
    let other = world.dir.path().join("saves/Other game.srm");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(&other, b"GAME-B-PROGRESS").unwrap();
    let mut game_b = target.clone();
    game_b.location.path = other.clone();
    game_b.game_identity = format!("LooseRomSha256:{}", "b".repeat(64));
    // The same place, recorded for another game.
    let mut same_place_other_game = target.clone();
    same_place_other_game.game_identity = format!("LooseRomSha256:{}", "c".repeat(64));
    for wrong in [game_b, same_place_other_game] {
        let Outcome::Undone { result, .. } = sfr::run_with(
            Job::Undo {
                receipt: receipt.clone(),
                target: Box::new(wrong),
            },
            &CLOSED,
        ) else {
            panic!("an Undo outcome")
        };
        let why = result.expect_err("refused");
        assert!(
            why.contains("another save or another game") && why.contains("Nothing was changed"),
            "{why}"
        );
        assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-ONE");
        assert_eq!(std::fs::read(&other).unwrap(), b"GAME-B-PROGRESS");
    }

    // A's own save folder stops answering: its Undo is refused with why.
    save_snapshots::tests_folder_not_answering(world.save.parent().unwrap());
    let outcome = checked(
        &app,
        &world,
        Job::Undo {
            receipt: receipt.clone(),
            target: Box::new(target.clone()),
        },
        &CLOSED,
    );
    let Outcome::Undone { result, .. } = outcome else {
        panic!("an Undo outcome")
    };
    let why = result.expect_err("refused while the folder is silent");
    assert!(why.contains("not answering"), "{why}");
    assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-ONE");
    assert_eq!(std::fs::read(&other).unwrap(), b"GAME-B-PROGRESS");
}

/// Backups taken before cheats (PANTHEON / ORACLE: covered by name): game
/// A's pre-cheat backup asked for on game B's page is refused by the worker
/// from B's own fresh read, and nothing is written. (The worker's per-game
/// check already refused this before the stale-Undo change; this test keeps
/// it so. Their Undo goes through the same check as every Undo above.)
#[test]
fn game_bs_page_never_restores_game_as_backup_taken_before_cheats() {
    use archivefs_core::save_snapshots::{
        SaveLocation, SaveProvenance, SaveSnapshotRequest, create_snapshot,
    };
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    std::fs::write(&world.save, b"GAME-A-BEFORE-CHEATS").unwrap();
    let pre_cheat = create_snapshot(&SaveSnapshotRequest {
        location: SaveLocation {
            path: world.save.clone(),
            emulator: Some("RetroArch".into()),
            profile: None,
            artifact_type: target.location.artifact_type,
            provenance: SaveProvenance::EmulatorProfile,
        },
        game_identity: Some(target.game_identity.clone()),
        platform: None,
        storage_root: world.root(),
        available_space_bytes: None,
        snapshot_id: Some("pre-cheat-1-0".into()),
        now_unix_seconds: Some(1),
        emulator_use: archivefs_core::save_snapshots::EmulatorUseStatus::NotDetected,
    })
    .unwrap();
    std::fs::write(&world.save, b"GAME-A-PLAYED-WITH-CHEATS").unwrap();
    let other = world.dir.path().join("saves/Other game.srm");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(&other, b"GAME-B-PROGRESS").unwrap();
    let mut game_b = target.clone();
    game_b.location.path = other.clone();
    game_b.game_identity = format!("LooseRomSha256:{}", "b".repeat(64));
    let shown_b = sfr::ShownGame {
        root: world.root(),
        targets: vec![game_b],
        game_content: None,
        dirs: Some(world.dirs()),
    };
    let Outcome::Prepared(result) = sfr::run_with(
        Job::Checked {
            shown: Some(Box::new(shown_b)),
            job: Box::new(Job::Prepare {
                snapshot: Box::new(pre_cheat.clone()),
                target: Box::new(save_snapshots::backup_target(&pre_cheat)),
                records: world.dirs().record_root,
                working_copy: None,
            }),
        },
        &CLOSED,
    ) else {
        panic!("a preview outcome")
    };
    let why = result.expect_err("refused");
    assert!(why.contains("does not belong to the game shown"), "{why}");
    assert_eq!(
        std::fs::read(&world.save).unwrap(),
        b"GAME-A-PLAYED-WITH-CHEATS"
    );
    assert_eq!(std::fs::read(&other).unwrap(), b"GAME-B-PROGRESS");
}

/// Owner 2026-12-24: a damaged restore record of this save refuses its Undo
/// with the record named; the page offers to set it aside, which (after
/// confirmation) moves it beside, deletes nothing, and lets Undo be judged
/// afresh. History lists it with Put it back.
#[test]
fn a_damaged_record_of_this_save_is_named_and_can_be_set_aside_from_the_page() {
    use sha2::{Digest, Sha256};
    let context = egui::Context::default();
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    std::fs::write(&world.save, b"CHECKPOINT-TWO-LATER").unwrap();
    let mut app = world.app(&context);
    prepare(&world, &mut app, &CLOSED);
    let Flow::Confirm(preview) = app.saves_states.single_file.flow.clone() else {
        panic!("preview expected")
    };
    let outcome = checked(
        &app,
        &world,
        Job::Apply {
            preview,
            dirs: world.dirs(),
        },
        &CLOSED,
    );
    sfr::receive(&mut app, 0, outcome);
    world.reload_history(&mut app);
    let receipt = app.saves_states.snapshots.report.as_ref().unwrap().records[&world.save]
        .undoable
        .clone()
        .expect("undoable");
    // A record named for this save, later than this restore, cut off.
    let token: String = Sha256::digest(world.save.to_string_lossy().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>()[..12]
        .to_string();
    let damaged = world.dirs().receipt_root.join(format!(
        "save-restore-{}-{token}.json",
        receipt.applied_unix_seconds + 1
    ));
    std::fs::write(&damaged, b"{\"transaction_id\":").unwrap();
    let outcome = checked(
        &app,
        &world,
        Job::Undo {
            receipt: receipt.clone(),
            target: Box::new(target.clone()),
        },
        &CLOSED,
    );
    sfr::receive(&mut app, 0, outcome);
    assert_eq!(
        std::fs::read(&world.save).unwrap(),
        b"CHECKPOINT-ONE",
        "nothing changed"
    );
    let strings = shown(&context, &mut app);
    let name = damaged.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        has(&strings, &name) && has(&strings, "is damaged"),
        "{strings:?}"
    );
    click(&context, &mut app, sfr::SET_ASIDE_OFFER);
    let strings = shown(&context, &mut app);
    assert!(
        has(&strings, "no longer tell"),
        "the confirmation says what is lost: {strings:?}"
    );
    assert!(damaged.exists(), "nothing moved before the confirmation");
    click(&context, &mut app, "Set it aside");
    assert!(!damaged.exists());
    let kept = world
        .dirs()
        .receipt_root
        .join(archivefs_core::save_snapshots::SET_ASIDE_FOLDER)
        .join(&name);
    assert_eq!(
        std::fs::read(&kept).unwrap(),
        b"{\"transaction_id\":",
        "kept, not deleted"
    );
    assert_eq!(
        archivefs_core::save_snapshots::set_aside_restore_records(&world.dirs().receipt_root),
        vec![kept]
    );
    // Undo is judged afresh: it goes ahead now.
    let outcome = checked(
        &app,
        &world,
        Job::Undo {
            receipt,
            target: Box::new(target),
        },
        &CLOSED,
    );
    let Outcome::Undone { result, .. } = outcome else {
        panic!("an Undo outcome")
    };
    result.expect("undone once the record is set aside");
    assert_eq!(std::fs::read(&world.save).unwrap(), b"CHECKPOINT-TWO-LATER");
}

/// Owner 2026-12-24 / review: each write first looks afresh at the save's
/// drive and at the backup's, and is refused at once, nothing changed, while
/// one does not answer. (A drive that really hangs cannot be made in a test
/// container: the place is made to act as one.)
#[test]
fn writes_to_a_save_or_backup_on_a_silent_drive_are_refused_and_change_nothing() {
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    // A snapshot while everything answers, and a restore prepared from it.
    save_snapshots::create(&world.root(), &target, &CLOSED).unwrap();
    std::fs::write(&world.save, b"CHECKPOINT-TWO").unwrap();
    let snapshot =
        save_snapshots::history_report(&world.root(), std::slice::from_ref(&target), None, &CLOSED)
            .records[&world.save]
            .entries[0]
            .snapshot
            .clone();
    let Outcome::Prepared(Ok(preview)) = sfr::run_with(
        Job::Prepare {
            snapshot: Box::new(snapshot),
            target: Box::new(target.clone()),
            records: world.dirs().record_root,
            working_copy: None,
        },
        &CLOSED,
    ) else {
        panic!("prepared");
    };
    let backups_before = walk(&world.root());
    // The save's drive stops answering.
    archivefs_core::bounded_paths::pretend_not_answering_for_tests(world.save.parent().unwrap());
    // Backup (snapshot).
    let why = save_snapshots::create(&world.root(), &target, &CLOSED).unwrap_err();
    assert!(
        why.contains("not answering, so nothing was changed"),
        "{why}"
    );
    assert_eq!(walk(&world.root()), backups_before, "no backup made");
    // Restore.
    let Outcome::Applied { result, .. } = sfr::run_with(
        Job::Apply {
            preview,
            dirs: world.dirs(),
        },
        &CLOSED,
    ) else {
        panic!("applied");
    };
    assert!(result.unwrap_err().contains("not answering"));
    assert!(!world.dirs().backup_root.exists(), "nothing written");
    // Confirming a save as the game's (it backs the save up first).
    let why = super::super::save_tracking::run(super::super::save_tracking::Job::Confirm {
        session: "a-session".into(),
        save: world.save.clone(),
    })
    .unwrap_err();
    assert!(why.contains("not answering"), "{why}");
    assert_eq!(
        std::fs::read(&world.save).unwrap(),
        b"CHECKPOINT-TWO",
        "save as it was"
    );
}

/// The backup's own drive is looked at too.
#[test]
fn a_backup_to_a_silent_drive_is_refused() {
    let world = World::new();
    let target = snapshot_target(&world.record, &world.game()).unwrap();
    archivefs_core::bounded_paths::pretend_not_answering_for_tests(&world.root());
    let why = save_snapshots::create(&world.root(), &target, &CLOSED).unwrap_err();
    assert!(why.contains("not answering"), "{why}");
    assert!(!world.root().exists());
}
