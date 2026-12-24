//! Mods & Patches in a session where nothing has loaded the embedded host's
//! own library state (#489): the production start of every Blue session.

use super::*;
use crate::gui_v2::library::Game;
use archivefs_core::patch_manager::CheatRouteTarget;

/// A host in the library state production starts it with.
fn fresh(context: &egui::Context) -> NativeWorkflows {
    let mut workflows = NativeWorkflows::new(context.clone());
    workflows.app.state = LoadState::embedded_host();
    workflows
}

fn row(path: &Path, platform: &str) -> archivefs_core::PersistedArchive {
    archivefs_core::PersistedArchive {
        id: 1,
        source_folder_id: 1,
        relative_path: Path::new("sub").join(path.file_name().unwrap()),
        absolute_path: path.to_path_buf(),
        archive_kind: "direct_file".into(),
        display_name: "Synthetic".into(),
        normalized_name: "synthetic".into(),
        size_bytes: Some(4),
        modified_time_unix_seconds: None,
        platform: Some(platform.into()),
        platform_source: None,
        last_known_health: "unknown".into(),
        last_seen_at: String::new(),
        last_verified_missing_at: None,
        identity_report: None,
    }
}

/// A loose game file under `<root>/sub`, as the library records one.
fn game_file(root: &tempfile::TempDir, name: &str) -> PathBuf {
    let folder = root.path().join("sub");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(name);
    std::fs::write(&path, b"game").unwrap();
    path
}

fn frame(context: &egui::Context, workflows: &mut NativeWorkflows, game: &Game) -> String {
    frame_noting(context, workflows, game, &mut Activity::default())
}

fn frame_noting(
    context: &egui::Context,
    workflows: &mut NativeWorkflows,
    game: &Game,
    activity: &mut Activity,
) -> String {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1600.0, 4000.0),
        )),
        ..Default::default()
    };
    let output = context.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = workflows.show_cheats(ui, Some(game), activity);
        });
    });
    fn text(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(t) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| text(shape, out)),
            _ => {}
        }
    }
    let mut out = String::new();
    for shape in &output.shapes {
        text(&shape.shape, &mut out);
    }
    out
}

fn bound(workflows: &NativeWorkflows) -> &crate::CheatWorkflowState {
    workflows
        .app
        .cheat_workflow
        .as_ref()
        .expect("the Cheats tab must open the game")
}

#[test]
fn fresh_session_opens_the_game_without_loading_the_library() {
    let root = tempfile::tempdir().unwrap();
    let path = game_file(&root, "game.gba");
    let context = egui::Context::default();
    let mut workflows = fresh(&context);
    let game = Game::from_archive(row(&path, "Game Boy Advance"));

    let text = frame(&context, &mut workflows, &game);
    assert!(
        text.contains("On the bench: Synthetic · Nintendo Game Boy Advance"),
        "{text}"
    );
    assert!(!text.contains("Cheats are not ready"), "{text}");
    let workflow = bound(&workflows);
    assert_eq!(workflow.archive_path, path);
    assert_eq!(workflow.source_root, root.path());
    assert_eq!(workflow.size_bytes, Some(4));
    assert_eq!(workflow.platform.as_deref(), Some("Game Boy Advance"));
    // The identity is read from the file itself, never assumed.
    assert!(matches!(
        workflow.identity,
        crate::CheatStepResource::Loading { .. }
    ));
    // Opening the page walks no source folder.
    assert!(matches!(workflows.app.state, LoadState::Error(_)));

    // The same game is not rebuilt each frame, and the inspection settles.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while matches!(
        bound(&workflows).identity,
        crate::CheatStepResource::Loading { .. }
    ) {
        assert!(std::time::Instant::now() < deadline);
        workflows.app.poll_cheat_workflow(&context);
        frame(&context, &mut workflows, &game);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(matches!(
        bound(&workflows).identity,
        crate::CheatStepResource::Ready(_)
    ));
}

/// Reached from the Cheats centre, never through Game details: the page itself
/// makes this game the one the readiness checks belong to, so Play's pick for
/// it can be read, and a pick that is not there yet is "not checked", never a
/// guess from RetroArch's settings file.
#[test]
fn the_cheats_page_selects_its_game_and_waits_for_play() {
    let root = tempfile::tempdir().unwrap();
    let first = game_file(&root, "first.chd");
    let second = game_file(&root, "second.chd");
    let context = egui::Context::default();
    let mut workflows = fresh(&context);
    assert!(workflows.selected.is_none());
    let game = Game::from_archive(row(&first, "PlayStation"));
    frame(&context, &mut workflows, &game);
    assert_eq!(workflows.selected.as_deref(), Some(first.as_path()));
    assert_eq!(
        workflows.app.archive_context.focused.as_deref(),
        Some(first.as_path())
    );
    // Nothing has said which RetroArch and core Play uses yet.
    assert_eq!(
        workflows.app.cheat_play_pick(&first),
        crate::cheats_mods::play_pick::PlayPick::NotChecked
    );
    // Another game takes the selection with it.
    let other = Game::from_archive(row(&second, "PlayStation"));
    frame(&context, &mut workflows, &other);
    assert_eq!(workflows.selected.as_deref(), Some(second.as_path()));
}

/// The same route, a loose ROM and one RetroArch with two cores where Play
/// prefers one: once the checks have finished the pick is that core, and the
/// other core is refused.
#[test]
fn the_cheats_page_takes_the_core_play_prefers() {
    use archivefs_core::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
    use archivefs_core::launch::{
        CandidatePreference, FirmwareReadiness, LaunchReadiness, LaunchTarget,
    };
    let candidate = |core: &str, preference| {
        let mut c = crate::gui_v2::launch_readiness_summary::tests::candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![],
            preference,
            Some("/roms/first.chd"),
        );
        c.target = LaunchTarget::RetroArchCore {
            profile: ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            core_stem: core.into(),
            platform_id: "PSX",
        };
        c
    };
    let root = tempfile::tempdir().unwrap();
    let first = game_file(&root, "first.chd");
    let context = egui::Context::default();
    let mut workflows = fresh(&context);
    workflows.shown_input_for_test =
        Some(crate::gui_v2::launch_readiness_summary::tests::plan(vec![
            candidate("swanstation", CandidatePreference::Remembered),
            candidate("pcsx_rearmed", CandidatePreference::Undetermined),
        ]));
    let game = Game::from_archive(row(&first, "PlayStation"));
    frame(&context, &mut workflows, &game);
    let pick = workflows.app.cheat_play_pick(&first);
    assert_eq!(pick.core(), Some("swanstation"), "{pick:?}");
    // The planner was given this game's own library row and identity, not
    // the previous game's.
    assert_eq!(
        workflows
            .app
            .catalogued_platform_hint
            .as_ref()
            .map(|(path, system)| (path.as_path(), system.as_str())),
        Some((first.as_path(), "PlayStation"))
    );
    assert!(workflows.catalogue_identity_report.is_none());
    let second = game_file(&root, "second.chd");
    let mut other = row(&second, "PlayStation 2");
    other.id = 2;
    other.identity_report = None;
    frame(&context, &mut workflows, &Game::from_archive(other));
    assert_eq!(
        workflows
            .app
            .catalogued_platform_hint
            .as_ref()
            .map(|(path, system)| (path.as_path(), system.as_str())),
        Some((second.as_path(), "PlayStation 2"))
    );
}

#[test]
fn fresh_session_follows_another_game_an_emulator_choice_and_a_system_change() {
    let root = tempfile::tempdir().unwrap();
    let first = game_file(&root, "first.chd");
    let second = game_file(&root, "second.gba");
    let context = egui::Context::default();
    let mut workflows = fresh(&context);

    let game = Game::from_archive(row(&first, "PlayStation"));
    frame(&context, &mut workflows, &game);
    assert_eq!(bound(&workflows).archive_path, first);

    // Choosing an emulator rebuilds the workflow for the same game.
    let target = CheatRouteTarget::standalone("duckstation");
    workflows
        .app
        .choose_cheat_emulator(&context, Some(target.clone()));
    assert_eq!(bound(&workflows).archive_path, first);
    assert_eq!(bound(&workflows).routing.selected_emulator, Some(target));

    // A corrected system discards what was built for the old one.
    let corrected = Game::from_archive(row(&first, "PlayStation 2"));
    frame(&context, &mut workflows, &corrected);
    assert_eq!(bound(&workflows).platform.as_deref(), Some("PlayStation 2"));

    let other = Game::from_archive(row(&second, "Game Boy Advance"));
    let text = frame(&context, &mut workflows, &other);
    assert_eq!(bound(&workflows).archive_path, second);
    assert!(text.contains("Game Boy Advance"), "{text}");
}

#[test]
fn a_missing_game_is_explained_and_never_bound() {
    let root = tempfile::tempdir().unwrap();
    let path = game_file(&root, "game.gba");
    let context = egui::Context::default();
    let mut workflows = fresh(&context);
    let present = Game::from_archive(row(&path, "Game Boy Advance"));
    frame(&context, &mut workflows, &present);
    assert!(workflows.app.cheat_workflow.is_some());

    // The library now knows the file is gone.
    let mut gone = row(&path, "Game Boy Advance");
    gone.last_verified_missing_at = Some("2026-11-29".into());
    let gone = Game::from_archive(gone);
    for _ in 0..2 {
        let text = frame(&context, &mut workflows, &gone);
        assert!(text.contains("This game's file is missing"), "{text}");
        assert!(workflows.app.cheat_workflow.is_none());
    }
}

/// Puts a running task in one adapter of a workflow; it ends when the
/// returned sender is dropped.
type Running = fn(&mut crate::CheatWorkflowState) -> Box<dyn std::any::Any>;

#[test]
fn another_games_running_task_is_kept_and_never_shown_as_this_games() {
    macro_rules! running {
        ($field:ident, $state:ty) => {
            (
                stringify!($field),
                (|workflow| {
                    let (state, sender) = <$state>::running_fixture();
                    workflow.$field = state;
                    sender
                }) as Running,
            )
        };
    }
    let adapters = [
        running!(melonds, crate::cheats_mods::melonds::MelonDsPageState),
        running!(mgba, crate::cheats_mods::mgba::MgbaPageState),
        running!(flycast, crate::cheats_mods::flycast::FlycastPageState),
        running!(rpcs3, crate::cheats_mods::rpcs3::Rpcs3PageState),
        running!(ppsspp, crate::cheats_mods::ppsspp::State),
    ];
    for (adapter, start) in adapters {
        let root = tempfile::tempdir().unwrap();
        let first = game_file(&root, "first.gba");
        let second = game_file(&root, "second.gba");
        let context = egui::Context::default();
        let mut workflows = fresh(&context);
        frame(
            &context,
            &mut workflows,
            &Game::from_archive(row(&first, "Game Boy Advance")),
        );
        let task = start(workflows.app.cheat_workflow.as_mut().unwrap());

        let other = Game::from_archive(row(&second, "Game Boy Advance"));
        for _ in 0..2 {
            let text = frame(&context, &mut workflows, &other);
            assert!(
                text.contains("is still being worked on"),
                "{adapter}: {text}"
            );
            assert!(!text.contains("On the bench"), "{adapter}: {text}");
            assert_eq!(bound(&workflows).archive_path, first, "{adapter}");
        }

        // Once it finishes, this game opens without going back to the first.
        drop(task);
        let mut activity = Activity::default();
        let text = frame_noting(&context, &mut workflows, &other, &mut activity);
        assert_eq!(activity.jobs.len(), 1, "{adapter}: its end is noted");
        assert_eq!(bound(&workflows).archive_path, second, "{adapter}");
        assert!(text.contains("On the bench"), "{adapter}: {text}");
    }
}
