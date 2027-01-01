//! RetroArch launch-time cheats from the Playing Library: the chooser model and
//! the whole launch worker against a fake RetroArch and real (compiled) fake
//! cores, through the real isolated probe. No real RetroArch, ROM or user file
//! is involved.

use super::retroarch_cheats::{Choice, launch, unavailable_reason};
use archivefs_core::emulator_environment::retroarch::{
    DiscoveryEnvironment, ProfileKind, ProfileRef, ProfileScope,
};
use archivefs_core::game_identity::inspect_catalogued_game_identity;
use archivefs_core::launch::RetroArchLaunchRequest;
use archivefs_core::launch::cheat_runtime::CleanupOutcome;
use archivefs_core::launch::cheat_runtime_retroarch::RetroArchCheatLaunch;
use archivefs_core::launch::libretro_probe::{ProbeLauncher, run_probe_child};
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static NEXT: AtomicU64 = AtomicU64::new(0);

const CHT: &str = "cheats = 2\ncheat0_desc = \"Infinite Lives\"\ncheat0_code = \"8000AA00\"\ncheat0_enable = false\ncheat1_desc = \"Max Ammo\"\ncheat1_code = \"8000BB00\"\ncheat1_enable = false\n";

/// Re-runs this test binary as the isolated probe child.
pub(crate) struct TestProbe;

impl ProbeLauncher for TestProbe {
    fn child(&self) -> io::Result<(PathBuf, Vec<String>, Vec<(String, String)>)> {
        Ok((
            std::env::current_exe()?,
            vec![
                "--exact".into(),
                "launch_readiness_page::retroarch_cheats_tests::probe_child_entry".into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
            ],
            vec![("EMUWIZ_PROBE_CHILD".into(), "1".into())],
        ))
    }
}

/// Not a test normally; the probe child when started by [`TestProbe`].
#[test]
fn probe_child_entry() {
    if std::env::var_os("EMUWIZ_PROBE_CHILD").is_none() {
        return;
    }
    let arguments: Vec<String> = std::env::args()
        .rev()
        .take(9)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    run_probe_child(&arguments);
}

fn compile_core(path: &Path, source: &str) {
    let c = path.with_extension("c");
    fs::write(&c, source).unwrap();
    let status = Command::new("cc")
        .args(["-shared", "-fPIC", "-O0", "-o"])
        .arg(path)
        .arg(&c)
        .status()
        .expect("a C compiler (cc) is needed for the fake cores");
    assert!(status.success());
}

fn core_source(library_name: &str) -> String {
    format!(
        "struct info {{ const char *n, *v, *e; _Bool a, b; }};\nvoid retro_get_system_info(struct info *i) {{ i->n = \"{library_name}\"; i->v = \"1\"; i->e = \"md\"; }}\n"
    )
}

struct World {
    root: PathBuf,
    request: RetroArchLaunchRequest,
    environment: DiscoveryEnvironment,
}

impl World {
    fn new(library_name: &str) -> Self {
        Self::with_core(
            library_name,
            "genesis_plus_gx",
            "megadrive",
            None,
            "MegaDrive",
        )
    }

    /// The same fake RetroArch and compiled stub core, launching `content`
    /// (a ROM from elsewhere, e.g. the shared verified-game fixture) when
    /// given, otherwise a Mega Drive ROM of its own.
    fn with_core(
        library_name: &str,
        core_stem: &str,
        system: &str,
        content: Option<&Path>,
        platform: &str,
    ) -> Self {
        let root = std::env::temp_dir().join(format!(
            "emuwiz-gui-ra-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let write = |rel: &str, bytes: &[u8]| {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, bytes).unwrap();
            p
        };
        // Records its arguments and the temporary profile it was pointed at.
        // When `record.stderr` exists it prints that file on standard error
        // before exiting, to replay real RetroArch output.
        let script = write(
            "bin/retroarch",
            format!(
                "#!/bin/sh\\nrec=\"{rec}\"\\nmkdir -p \"$rec\"\\nprintf '%s\\\\n' \"$@\" > \"$rec/args.txt\"\\n\
                 while [ $# -gt 0 ]; do if [ \"$1\" = \"--config\" ]; then cp -r \"$(dirname \"$(dirname \"$2\")\")\" \"$rec/profile\"; fi; shift; done\\n\
                 if [ -e \"$rec.hold\" ]; then : > \"$rec.held\"; while [ -e \"$rec.hold\" ]; do sleep 0.01; done; fi\\n\
                 if [ -e \"$rec.stderr\" ]; then cat \"$rec.stderr\" >&2; fi\\nexit 0\\n",
                rec = root.join("record").display()
            )
            .replace("\\\\n", "\n")
            .replace("\\n", "\n")
            .as_bytes(),
        );
        archivefs_core::verified_game_fixture::compile_native_test_executable(
            &script,
            &fs::read_to_string(&script).unwrap(),
        )
        .unwrap();
        fs::create_dir_all(root.join("saves")).unwrap();
        fs::create_dir_all(root.join("states")).unwrap();
        fs::create_dir_all(root.join("cores")).unwrap();
        let cfg = format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\nvideo_driver = \"vulkan\"\ninput_player1_a = \"x\"\ncheat_database_path = \"/user/own/cheats\"\nconfig_save_on_exit = \"true\"\nsavefile_directory = \"{}\"\nsavestate_directory = \"{}\"\n",
            root.join("cores").display(),
            root.join("info").display(),
            root.join("saves").display(),
            root.join("states").display()
        );
        write("config/retroarch/retroarch.cfg", cfg.as_bytes());
        compile_core(
            &root.join("cores").join(format!("{core_stem}_libretro.so")),
            &core_source(library_name),
        );
        write(
            &format!("info/{core_stem}.info"),
            format!("systemname = \"{system}\"\n").as_bytes(),
        );
        let content = match content {
            Some(content) => content.to_path_buf(),
            None => write("content/game.md", b"synthetic mega drive rom bytes"),
        };
        let key = inspect_catalogued_game_identity(&content, Some(platform))
            .verified_loose_rom_sha256()
            .expect("verifiable loose rom")
            .to_string();
        let request = RetroArchLaunchRequest {
            launch_choice: None,
            selected_content_path: content,
            expected_platform_id: platform.into(),
            expected_game_key: key,
            profile: ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            core_stem: core_stem.into(),
            saturn_core_selection: None,
            expected_snapshot_evidence: None,
            expected_appimage_executable: None,
            expected_executable_binding: None,
            expected_configuration_file: None,
        };
        let environment = DiscoveryEnvironment {
            home: Some(root.clone().into_os_string()),
            xdg_config_home: Some(root.join("config").into_os_string()),
            path: Some(root.join("bin").into_os_string()),
            user_flatpak_root: root.join("user-flatpak"),
            system_flatpak_root: root.join("system-flatpak"),
            app_image_search_roots: Vec::new(),
            desktop_file_roots: Vec::new(),
            explicit_executables: Vec::new(),
        };
        Self {
            root,
            request,
            environment,
        }
    }

    fn cheat_file(&self, text: &str) -> PathBuf {
        let path = self.root.join("my-cheats").join("pick.cht");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn choice(&self, text: &str, ticked: &[&str]) -> Choice {
        let file = self.cheat_file(text);
        let mut choice = Choice::load(&self.request, &file).unwrap();
        for row in &mut choice.rows {
            if ticked.contains(&row.candidate.title.as_str()) {
                row.ticked = true;
                row.acknowledged = true;
            }
        }
        choice
    }

    fn launch(&self, choice: &Choice) -> Result<RetroArchCheatLaunch, String> {
        launch(&self.request, choice, &TestProbe, &self.environment)
    }

    fn args(&self) -> PathBuf {
        self.root.join("record/args.txt")
    }

    fn real_config(&self) -> PathBuf {
        self.root.join("config/retroarch/retroarch.cfg")
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn finish(launched: &mut RetroArchCheatLaunch) {
    let RetroArchCheatLaunch::WithCheats { session, .. } = launched else {
        panic!("expected a cheat launch");
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !session.is_finished() {
        session.poll();
        assert!(
            Instant::now() < deadline,
            "the fake RetroArch never finished"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn recorded_cheats(world: &World) -> String {
    fn walk(dir: &Path, out: &mut String) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "cht") {
                out.push_str(&fs::read_to_string(&path).unwrap_or_default());
            }
        }
    }
    let mut text = String::new();
    walk(&world.root.join("record/profile"), &mut text);
    text
}

// ---- Choices ----------------------------------------------------------

#[test]
fn nothing_is_ticked_and_a_weak_match_needs_review_before_it_can_launch() {
    let world = World::new("Genesis Plus GX");
    let mut choice = Choice::load(&world.request, &world.cheat_file(CHT)).unwrap();
    assert_eq!(choice.rows.len(), 2);
    assert_eq!(choice.ticked_count(), 0, "nothing is ticked by default");
    assert!(
        choice
            .selections()
            .unwrap_err()
            .contains("Tick at least one")
    );
    choice.rows[0].ticked = true;
    let error = choice.selections().unwrap_err();
    assert!(
        error.contains("not proven to belong to this game"),
        "{error}"
    );
    choice.rows[0].acknowledged = true;
    let selections = choice.selections().unwrap();
    assert_eq!(selections.len(), 1);
    assert!(selections[0].review_acknowledged);
}

#[test]
fn two_versions_of_a_cheat_require_an_explicit_choice() {
    let world = World::new("Genesis Plus GX");
    let text = "cheats = 2\ncheat0_desc = \"Infinite Lives\"\ncheat0_code = \"8000AA00\"\ncheat0_enable = false\ncheat1_desc = \"Infinite Lives\"\ncheat1_code = \"8000CC00\"\ncheat1_enable = false\n";
    let mut choice = Choice::load(&world.request, &world.cheat_file(text)).unwrap();
    let row = choice
        .rows
        .iter_mut()
        .find(|row| row.candidate.title == "Infinite Lives")
        .expect("the duplicated cheat is offered");
    row.ticked = true;
    row.acknowledged = true;
    if row.candidate.variants.len() > 1 || row.candidate.unresolved_conflict {
        let error = choice.selections().unwrap_err();
        assert!(error.contains("more than one version"), "{error}");
        choice.rows[0].variant = Some(0);
        assert!(choice.selections().unwrap()[0].variant_id.is_some());
    }
}

#[test]
fn files_that_are_not_cht_or_have_no_usable_cheat_are_refused() {
    let world = World::new("Genesis Plus GX");
    let other = world.root.join("my-cheats").join("notes.txt");
    fs::create_dir_all(other.parent().unwrap()).unwrap();
    fs::write(&other, CHT).unwrap();
    assert!(
        Choice::load(&world.request, &other)
            .unwrap_err()
            .contains(".cht")
    );
    let broken = world.cheat_file("cheats = 1\ncheat0_desc = \"No Code\"\ncheat0_enable = false\n");
    let loaded = Choice::load(&world.request, &broken);
    assert!(loaded.is_err() || loaded.unwrap().rows.is_empty());
    let linked = world.root.join("my-cheats").join("link.cht");
    symlink(&world.cheat_file(CHT), &linked).unwrap();
    assert!(Choice::load(&world.request, &linked).is_err());
}

#[test]
fn a_cheat_file_that_is_a_link_pipe_device_or_directory_is_refused_without_waiting() {
    let world = World::new("Genesis Plus GX");
    let dir = world.root.join("my-cheats");
    fs::create_dir_all(&dir).unwrap();
    let real = world.cheat_file(CHT);
    let link = dir.join("link.cht");
    symlink(&real, &link).unwrap();
    let pipe = dir.join("pipe.cht");
    assert!(
        Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success()
    );
    let device = dir.join("device.cht");
    symlink("/dev/zero", &device).unwrap();
    let folder = dir.join("folder.cht");
    fs::create_dir_all(&folder).unwrap();
    let started = Instant::now();
    for refused in [&link, &pipe, &device, &folder] {
        let error = Choice::load(&world.request, refused).unwrap_err();
        assert!(error.contains("cannot be used"), "{refused:?}: {error}");
    }
    assert!(started.elapsed() < Duration::from_secs(5));
    // A real file still loads.
    assert!(Choice::load(&world.request, &real).is_ok());
}

#[test]
fn a_choice_for_another_game_is_never_applied_and_unsupported_cases_are_explained() {
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let mut other = world.request.clone();
    other.core_stem = "another_core".into();
    assert!(!choice.matches(&other));
    let error = launch(&other, &choice, &TestProbe, &world.environment)
        .err()
        .unwrap();
    assert!(error.contains("different game"), "{error}");
    assert!(
        unavailable_reason(&world.request, true)
            .unwrap()
            .contains("multi-disc")
    );
    let mut flatpak = world.request.clone();
    flatpak.profile.profile_kind = ProfileKind::Flatpak;
    assert!(
        unavailable_reason(&flatpak, false).is_none(),
        "a Flatpak RetroArch takes cheats like any other"
    );
    assert!(unavailable_reason(&world.request, false).is_none());
}

// ---- Launching --------------------------------------------------------

#[test]
fn ticked_cheats_reach_retroarch_and_unticked_ones_do_not() {
    let world = World::new("Genesis Plus GX");
    let source = world.cheat_file(CHT);
    let rom = fs::read(&world.request.selected_content_path).unwrap();
    let config = fs::read(world.real_config()).unwrap();
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let mut launched = world.launch(&choice).expect("the launch should succeed");
    finish(&mut launched);
    let args = fs::read_to_string(world.args()).unwrap();
    assert!(args.contains("--config"), "{args}");
    let cheats = recorded_cheats(&world);
    assert!(cheats.contains("Infinite Lives"), "{cheats}");
    assert!(
        !cheats.contains("Max Ammo"),
        "unticked cheats must not be passed: {cheats}"
    );
    // Nothing the user owns was touched, and the temporary profile is gone.
    assert_eq!(fs::read_to_string(&source).unwrap(), CHT);
    assert_eq!(fs::read(&world.request.selected_content_path).unwrap(), rom);
    assert_eq!(fs::read(world.real_config()).unwrap(), config);
    let RetroArchCheatLaunch::WithCheats {
        session,
        activation,
        ..
    } = &launched
    else {
        unreachable!()
    };
    assert_eq!(session.receipt().cleanup, CleanupOutcome::Completed);
    let workspace = session.receipt().workspace_root.clone().unwrap();
    assert!(!workspace.exists(), "the temporary profile must be removed");
    let lines = super::retroarch_cheats::session_summary(session).join("\n");
    assert!(lines.contains("exited normally"), "{lines}");
    assert!(lines.contains("did not see the cheats work"), "{lines}");
    assert!(activation.label().contains("not verified"));
}

#[test]
fn a_cheat_file_changed_after_it_was_chosen_stops_the_launch_before_retroarch_starts() {
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    // Same size, different bytes: only the fingerprint can notice.
    fs::write(world.cheat_file(CHT), CHT.replace("8000AA00", "8000FF00")).unwrap();
    let error = world.launch(&choice).err().expect("must be refused");
    assert!(error.contains("RetroArch was not started"), "{error}");
    assert!(!world.args().exists(), "RetroArch must not have started");
}

#[test]
fn a_core_whose_name_cannot_be_confirmed_refuses_cheats_but_not_the_game() {
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let core = world.root.join("cores").join("genesis_plus_gx_libretro.so");
    // Not a libretro core at all.
    compile_core(&core, "int unrelated(void) { return 1; }\n");
    let error = world.launch(&choice).err().unwrap();
    assert!(
        error.contains("could not confirm this core's library name"),
        "{error}"
    );
    assert!(error.contains("still launches normally"), "{error}");
    // An unsafe name is refused too.
    compile_core(&core, &core_source("../escape"));
    assert!(
        world
            .launch(&choice)
            .err()
            .unwrap()
            .contains("could not confirm")
    );
    // And a missing core is a refused launch check.
    fs::remove_file(&core).unwrap();
    let error = world.launch(&choice).err().unwrap();
    assert!(
        error.contains("changed since it was last checked"),
        "{error}"
    );
    assert!(!world.args().exists());
}

#[test]
fn the_library_name_comes_from_the_core_and_names_the_cheat_folder() {
    let world = World::new("dolphin-emu");
    let choice = world.choice(CHT, &["Max Ammo"]);
    let mut launched = world.launch(&choice).unwrap();
    finish(&mut launched);
    let found = fs::read_dir(world.root.join("record/profile"))
        .map(|_| {
            fn find(dir: &Path) -> bool {
                fs::read_dir(dir).into_iter().flatten().flatten().any(|e| {
                    let p = e.path();
                    (p.is_dir() && (p.file_name().is_some_and(|n| n == "dolphin-emu") || find(&p)))
                })
            }
            find(&world.root.join("record/profile"))
        })
        .unwrap_or(false);
    assert!(
        found,
        "the cheat folder is named after the core's own library name"
    );
}

#[test]
fn an_override_that_defeats_a_pinned_setting_or_cannot_be_read_blocks_cheats() {
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let overrides = world.root.join("config/retroarch/config/Genesis Plus GX");
    fs::create_dir_all(&overrides).unwrap();
    let file = overrides.join("Genesis Plus GX.cfg");
    fs::write(&file, "savefile_directory = \"/elsewhere\"\n").unwrap();
    let error = world.launch(&choice).err().unwrap();
    assert!(error.contains("RetroArch was not started"), "{error}");
    assert!(!world.args().exists());
    // A linked override file is never followed and blocks cheats.
    fs::remove_file(&file).unwrap();
    let real = world.root.join("elsewhere.cfg");
    fs::write(&real, "video_scale = \"3\"\n").unwrap();
    symlink(&real, &file).unwrap();
    let error = world.launch(&choice).err().unwrap();
    assert!(error.contains("could not be checked safely"), "{error}");
    assert!(!world.args().exists());
}

#[test]
fn a_symlinked_settings_file_is_refused_naming_the_link_not_an_override() {
    // RetroArch discovery does not follow a symlinked retroarch.cfg (GNU Stow and
    // similar), for plain launches as well. The refusal must say so plainly.
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let target = world.root.join("dotfiles").join("retroarch.cfg");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::rename(world.real_config(), &target).unwrap();
    symlink(&target, world.real_config()).unwrap();
    for case in ["valid link inside home", "broken link", "link leaving home"] {
        match case {
            "broken link" => {
                fs::remove_file(world.real_config()).unwrap();
                symlink(world.root.join("nowhere.cfg"), world.real_config()).unwrap();
            }
            "link leaving home" => {
                let outside = tempfile::tempdir().unwrap();
                let escaped = outside.path().join("retroarch.cfg");
                fs::copy(&target, &escaped).unwrap();
                fs::remove_file(world.real_config()).unwrap();
                symlink(&escaped, world.real_config()).unwrap();
                let error = world.launch(&choice).err().expect(case);
                assert!(error.contains("symbolic link"), "{case}: {error}");
                continue;
            }
            _ => {}
        }
        let error = world.launch(&choice).err().expect(case);
        assert!(error.contains("symbolic link"), "{case}: {error}");
        assert!(error.contains("regular copy"), "{case}: {error}");
        assert!(!error.contains("override"), "{case}: {error}");
        assert!(
            !world.args().exists(),
            "{case}: RetroArch must not have started"
        );
    }
}

#[test]
fn an_absent_settings_file_says_how_to_create_or_restore_it() {
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    fs::remove_file(world.real_config()).unwrap();
    let error = world.launch(&choice).err().expect("must refuse");
    assert!(error.contains("RetroArch was not started"), "{error}");
    assert!(error.contains("retroarch.cfg"), "{error}");
    assert!(error.contains("not found"), "{error}");
    assert!(error.contains("restore a backup"), "{error}");
    assert!(error.contains("open RetroArch once"), "{error}");
    assert!(!error.contains("Preflight"), "no debug dump: {error}");
    assert!(!world.args().exists(), "RetroArch must not have started");
}

#[test]
fn a_missing_or_replaced_core_is_refused_in_plain_words_before_anything_starts() {
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    fs::remove_file(world.root.join("cores/genesis_plus_gx_libretro.so")).unwrap();
    let error = world.launch(&choice).err().expect("must refuse");
    assert!(error.contains("RetroArch was not started"), "{error}");
    assert!(!error.contains("({"), "no raw debug struct: {error}");
    assert!(
        error.contains("no longer available") || error.contains("changed since"),
        "{error}"
    );
    assert!(!world.args().exists(), "RetroArch must not have started");
}

#[test]
fn a_running_cheat_launch_says_the_process_started_but_cheats_are_not_confirmed() {
    let line = super::retroarch_cheats::activation_label();
    assert!(line.contains("Process started"), "{line}");
    assert!(line.contains("NOT confirmed"), "{line}");
}

#[test]
fn a_retroarch_that_cannot_start_is_reported_as_a_failure_and_leaves_nothing_behind() {
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let exe = world.root.join("bin/retroarch");
    archivefs_core::verified_game_fixture::compile_unstartable_native_test_executable(&exe)
        .unwrap();
    let error = world.launch(&choice).err().expect("must fail");
    assert!(error.contains("RetroArch was not started"), "{error}");
    assert!(error.contains("could not be started"), "{error}");
}

// ---- The shared launch state machine ------------------------------------

use super::{RetroArchLaunchDisplay, RetroArchLaunchState};
use std::sync::Arc;

fn state_for(world: &World, choice: Choice) -> RetroArchLaunchState {
    RetroArchLaunchState {
        cheats: Some(choice),
        probe: Some(Arc::new(TestProbe)),
        environment: Some(world.environment.clone()),
        ..Default::default()
    }
}

fn run_state(state: &mut RetroArchLaunchState) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        state.poll();
        if !state.is_active() {
            return;
        }
        assert!(Instant::now() < deadline, "the launch never finished");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_cheat_launch_runs_through_the_state_machine_and_reports_honestly() {
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let mut state = state_for(&world, choice);
    state.start_with_cheats(world.request.clone());
    assert!(state.is_active());
    run_state(&mut state);
    match state.display_for(&world.request) {
        RetroArchLaunchDisplay::Exited { success, .. } => assert!(success),
        other => panic!(
            "expected an exited launch, got a different display: {}",
            match other {
                RetroArchLaunchDisplay::Failed { detail, .. } => detail,
                _ => "other".into(),
            }
        ),
    }
    let lines = state.cheat_lines(&world.request).join("\n");
    assert!(lines.contains("did not see the cheats work"), "{lines}");
    assert!(
        !lines.to_lowercase().contains("cheats are active"),
        "{lines}"
    );
    assert!(recorded_cheats(&world).contains("Infinite Lives"));
    // Another game's request never shows this launch's lines.
    let mut other = world.request.clone();
    other.core_stem = "someone_else".into();
    assert!(state.cheat_lines(&other).is_empty());
}

/// Starts a cheat launch whose closed check answers "cannot tell" until
/// `closed` is set, and whose write-back only counts into `written`; returns
/// once the launch waits in the background for the close.
fn launch_waiting_for_close(
    world: &World,
    closed: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    written: &std::sync::Arc<std::sync::atomic::AtomicUsize>,
    before: impl FnOnce(&mut RetroArchLaunchState),
) -> RetroArchLaunchState {
    use archivefs_core::launch::cheat_runtime::EmulatorClosedCheck;
    use archivefs_core::launch::cheat_runtime_retroarch::RETROARCH_CLOSED_UNKNOWN;
    use std::sync::atomic::Ordering;
    let mut state = state_for(world, world.choice(CHT, &["Infinite Lives"]));
    state.start_with_cheats(world.request.clone());
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        state.poll();
        if let Some((_, super::RetroArchLaunchStage::RunningCheats { session, .. })) =
            state.tracked.as_mut()
        {
            let answer = closed.clone();
            session.wait_until_emulator_closed(move || {
                if answer.load(Ordering::SeqCst) {
                    EmulatorClosedCheck::Closed
                } else {
                    EmulatorClosedCheck::Unknown(RETROARCH_CLOSED_UNKNOWN.into())
                }
            });
            session.recheck_closed_at_once_for_test();
            let count = written.clone();
            session.after_exit(move || {
                count.fetch_add(1, Ordering::SeqCst);
                "written back".into()
            });
            break;
        }
        assert!(Instant::now() < deadline, "the launch never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    before(&mut state);
    while state.waiting_for_close().is_none() {
        state.poll();
        assert!(Instant::now() < deadline, "never waited for the close");
        std::thread::sleep(Duration::from_millis(10));
    }
    state
}

/// While the closed launch's kept folder is still being copied, after the
/// close was proven, no RetroArch start replaces it (the note of where the
/// files are would be lost); it is said why, and the note arrives (M1).
#[test]
fn no_retroarch_start_replaces_a_launch_still_copying_its_kept_folder() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let world = World::new("Genesis Plus GX");
    let closed = Arc::new(AtomicBool::new(false));
    let written = Arc::new(AtomicUsize::new(0));
    let mut state = launch_waiting_for_close(&world, &closed, &written, |_| {});
    let copy = match state.tracked.as_mut() {
        Some((_, super::RetroArchLaunchStage::ExitedCheats { session, .. })) => {
            session.hold_durable_copy_for_test()
        }
        _ => panic!("expected the launch to wait in its ended stage"),
    };
    closed.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(30);
    while written.load(Ordering::SeqCst) == 0 {
        state.poll();
        assert!(Instant::now() < deadline, "the close was never seen");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Closed, written back, but the copy still going: still held.
    let mut other = world.request.clone();
    other.core_stem = "someone_else".into();
    assert!(state.waiting_for_close().is_some());
    assert!(state.blocked_by_other_launch(&other));
    let hint = state.busy_hint();
    assert!(hint.contains("putting away"), "{hint}");
    state.start(other.clone(), None);
    assert!(state.waiting_for_close().is_some(), "the launch stays");
    // The copy ends: its note is kept, and RetroArch games start again.
    let note = archivefs_core::launch::cheat_runtime::kept_folder_note(&world.root.join("kept"));
    copy.send(note.clone()).unwrap();
    while state.waiting_for_close().is_some() {
        state.poll();
        assert!(Instant::now() < deadline, "the copy never ended");
        std::thread::sleep(Duration::from_millis(10));
    }
    let notes = state.cheat_notes_for_content(&world.request.selected_content_path);
    assert!(notes.iter().any(|n| n.text == note), "{notes:?}");
    assert!(!state.blocked_by_other_launch(&other));
}

/// A restart without a cheat that was asked for is dropped once the close
/// cannot be proven, and the player is told to press Play again: it never
/// starts later on top of another game (M2).
#[test]
fn a_restart_without_a_cheat_is_dropped_when_the_close_cannot_be_proven() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let world = World::new("Genesis Plus GX");
    let closed = Arc::new(AtomicBool::new(false));
    let written = Arc::new(AtomicUsize::new(0));
    let request = world.request.clone();
    let mut state = launch_waiting_for_close(&world, &closed, &written, |state| {
        state.restart = Some((
            request,
            super::library_cheats::RestartWithout {
                off: "lives".into(),
                keep: Vec::new(),
            },
        ));
    });
    assert!(state.restart.is_none(), "dropped");
    let notes = state.cheat_notes_for_content(&world.request.selected_content_path);
    assert!(
        notes.iter().any(|n| n.text == super::RESTART_DROPPED),
        "{notes:?}"
    );
    // Proven closed later: nothing starts on its own.
    closed.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(30);
    while state.waiting_for_close().is_some() {
        state.poll();
        assert!(Instant::now() < deadline, "the close was never seen");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!state.is_active(), "no restart on its own");
}

/// When EmuWiz cannot tell whether a launch's RetroArch has closed, the
/// launch keeps waiting in the background: other emulators are not held up
/// (the RetroArch launch is no longer active), every RetroArch start is
/// refused with the reason while the waiting session stays, and once the
/// close is proven the settings are written back once and RetroArch games
/// start again.
#[test]
fn a_launch_waiting_for_retroarch_to_close_holds_up_only_retroarch_games() {
    use archivefs_core::launch::cheat_runtime_retroarch::RETROARCH_CLOSED_UNKNOWN;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let world = World::new("Genesis Plus GX");
    let closed = Arc::new(AtomicBool::new(false));
    let written = Arc::new(AtomicUsize::new(0));
    let mut state = launch_waiting_for_close(&world, &closed, &written, |_| {});
    let deadline = Instant::now() + Duration::from_secs(30);

    // Other emulators: not held up.
    assert!(!state.is_active());
    // RetroArch games: held, with the reason.
    let mut other = world.request.clone();
    other.core_stem = "someone_else".into();
    assert!(state.blocked_by_other_launch(&other));
    let hint = state.busy_hint();
    assert!(hint.contains("still waiting for"), "{hint}");
    assert!(hint.contains("Close RetroArch"), "{hint}");
    state.start(other.clone(), None);
    state.start_with_cheats(world.request.clone());
    state.start_library_cheats(other.clone());
    assert!(
        state.waiting_for_close().is_some(),
        "the waiting session stays"
    );
    let notes = state.cheat_notes_for_content(&world.request.selected_content_path);
    assert!(
        notes
            .iter()
            .any(|note| note.text.starts_with(RETROARCH_CLOSED_UNKNOWN)),
        "{notes:?}"
    );
    assert_eq!(written.load(Ordering::SeqCst), 0, "never written blind");

    // Closed: written back once, and RetroArch games start again.
    closed.store(true, Ordering::SeqCst);
    while state.waiting_for_close().is_some() {
        state.poll();
        assert!(Instant::now() < deadline, "the close was never seen");
        std::thread::sleep(Duration::from_millis(10));
    }
    for _ in 0..5 {
        state.poll();
    }
    assert_eq!(written.load(Ordering::SeqCst), 1);
    assert!(!state.blocked_by_other_launch(&other));
}

#[test]
fn game_details_shows_where_a_kept_folder_is_for_this_game_only() {
    use archivefs_core::launch::cheat_runtime::{KEPT_FOLDER_NOTE_START, kept_folder_note};
    let world = World::new("Genesis Plus GX");
    let mut state = state_for(&world, world.choice(CHT, &["Infinite Lives"]));
    state.start_with_cheats(world.request.clone());
    run_state(&mut state);
    let content = world.request.selected_content_path.clone();
    let kept_notes = |state: &mut RetroArchLaunchState, content: &Path| {
        state
            .cheat_notes_for_content(content)
            .into_iter()
            .filter(|note| note.text.starts_with(KEPT_FOLDER_NOTE_START))
            .collect::<Vec<_>>()
    };
    // Nothing was kept: no note.
    assert!(kept_notes(&mut state, &content).is_empty());

    // The ended session kept a folder: its note, with the path, for this game.
    let kept = world.root.join("kept-cheats-example-system");
    match state.tracked.as_mut() {
        Some((_, super::RetroArchLaunchStage::ExitedCheats { session, .. })) => {
            session.note(kept_folder_note(&kept));
        }
        _ => panic!("expected an exited cheat launch"),
    }
    let notes = kept_notes(&mut state, &content);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].attention);
    assert!(
        notes[0].text.contains(&kept.display().to_string()),
        "{}",
        notes[0].text
    );
    // Never for another game.
    assert!(kept_notes(&mut state, &world.root.join("another-game.md")).is_empty());
}

#[test]
fn a_cheat_launch_through_a_launcher_is_refused_and_keeps_normal_cleanup() {
    // The fixture RetroArch is a small program that execs a shell, so what is
    // running is not the launched file and Stop must not touch it.
    let world = World::new("Genesis Plus GX");
    let hold = world.root.join("record.hold");
    let held = world.root.join("record.held");
    fs::write(&hold, b"").unwrap();
    let settings = fs::read(world.real_config()).unwrap();
    let game = fs::read(&world.request.selected_content_path).unwrap();
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let mut state = state_for(&world, choice);
    state.start_with_cheats(world.request.clone());
    let deadline = Instant::now() + Duration::from_secs(30);
    while !held.exists()
        || !matches!(
            state.display_for(&world.request),
            RetroArchLaunchDisplay::Running { .. }
        )
    {
        state.poll();
        assert!(Instant::now() < deadline, "the launch never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(matches!(
        state.stop_for_test(),
        Some(archivefs_core::launch::process_spawn::GracefulStopOutcome::Refused(_))
    ));
    state.poll();
    assert!(state.is_active(), "a refusal must not end the launch");
    fs::remove_file(&hold).unwrap();
    run_state(&mut state);
    match state.display_for(&world.request) {
        RetroArchLaunchDisplay::Exited { success, .. } => assert!(success),
        _ => panic!("expected an exited launch"),
    }
    assert_eq!(
        state.smoke_receipt().unwrap().cleanup,
        CleanupOutcome::Completed
    );
    assert_eq!(fs::read(world.real_config()).unwrap(), settings);
    assert_eq!(
        fs::read(&world.request.selected_content_path).unwrap(),
        game
    );
}

#[test]
fn a_refused_cheat_launch_is_shown_as_not_started_with_the_reason() {
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    fs::write(world.cheat_file(CHT), CHT.replace("8000AA00", "8000FF00")).unwrap();
    let mut state = state_for(&world, choice);
    state.start_with_cheats(world.request.clone());
    run_state(&mut state);
    match state.display_for(&world.request) {
        RetroArchLaunchDisplay::Failed { message, detail } => {
            assert!(message.contains("not started"), "{message}");
            assert!(detail.contains("RetroArch was not started"), "{detail}");
        }
        _ => panic!("a refused cheat launch must be shown as a failure"),
    }
    assert!(state.failure_detail().is_some());
    assert!(!world.args().exists(), "RetroArch must not have started");
}

/// RetroArch saves its cheat file in its own layout when a game closes. The
/// launch then stops, and the file is offered again as it is now: nothing
/// ticked, no review carried over.
#[test]
fn a_changed_cheat_file_is_read_again_with_nothing_ticked() {
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let rewritten = "cheat0_code = \"8000AA00\"\ncheat0_desc = \"Infinite Lives\"\ncheat0_enable = \"false\"\ncheat0_handler = \"0\"\ncheats = \"1\"\n";
    fs::write(world.cheat_file(CHT), rewritten).unwrap();
    let mut state = state_for(&world, choice);
    state.start_with_cheats(world.request.clone());
    run_state(&mut state);
    let detail = state.failure_detail().expect("a refused launch");
    assert!(detail.contains("changed since you chose it"), "{detail}");
    let again = state.cheats.as_ref().expect("the file is offered again");
    assert_eq!(again.rows.len(), 1);
    assert!(
        again
            .rows
            .iter()
            .all(|row| !row.ticked && !row.acknowledged)
    );
    assert_eq!(
        state.cheats_message.as_deref(),
        Some(super::retroarch_cheats::READ_AGAIN)
    );
    assert!(!world.args().exists(), "RetroArch must not have started");
}

/// What the player chose, or cleared, while the launch was being refused
/// stays, whether or not the changed file could be read again.
#[test]
fn a_choice_made_while_the_launch_is_refused_is_never_replaced() {
    for now in [
        CHT.replace("8000AA00", "8000FF00"),
        "not a cheat file".into(),
    ] {
        let world = World::new("Genesis Plus GX");
        let refused = world.choice(CHT, &["Infinite Lives"]);
        let own = world.root.join("my-cheats/other.cht");
        fs::write(&own, CHT).unwrap();
        let mut other = Choice::load(&world.request, &own).unwrap();
        other.rows[1].ticked = true;
        let mut other_game = refused.clone();
        other_game.content = world.root.join("content/another.md");
        for newer in [Some(other), Some(other_game), None] {
            fs::write(world.cheat_file(CHT), &now).unwrap();
            let mut state = state_for(&world, refused.clone());
            state.start_with_cheats(world.request.clone());
            state.cheats = newer.clone();
            run_state(&mut state);
            let detail = state.failure_detail().expect("a refused launch");
            assert!(detail.contains("changed since you chose it"), "{detail}");
            assert_eq!(state.cheats_message, None);
            match (&state.cheats, &newer) {
                (Some(kept), Some(newer)) => {
                    assert!(kept.same_file_as(newer));
                    assert_eq!(kept.ticked_count(), newer.ticked_count());
                }
                (None, None) => {}
                _ => panic!("the newer choice was replaced"),
            }
        }
    }
}

/// The cheat file RetroArch opens for the game on the card is found in the
/// folder named after the core's own name, and only there.
#[test]
fn the_cheats_already_in_retroarch_are_found_where_retroarch_reads_them() {
    use super::retroarch_cheat_sets::look_in_retroarch;
    let world = World::new("Genesis Plus GX");
    let named = |core: &Path| {
        assert!(core.ends_with("genesis_plus_gx_libretro.so"), "{core:?}");
        Ok("Genesis Plus GX".to_string())
    };
    let look = || look_in_retroarch(&world.request, world.environment.clone(), &named).found;
    let cheats = world.root.join("cheats");
    let config = fs::read_to_string(world.real_config()).unwrap();
    fs::write(
        world.real_config(),
        config.replace("/user/own/cheats", &cheats.to_string_lossy()),
    )
    .unwrap();
    let why = look().expect_err("the cheat folder is not there");
    assert!(why.contains("is not there"), "{why}");
    // A folder named after the core's file is not one RetroArch reads.
    let put = |folder: &str| {
        fs::create_dir_all(cheats.join(folder)).unwrap();
        fs::write(cheats.join(folder).join("game.cht"), CHT).unwrap();
    };
    put("genesis_plus_gx");
    assert!(look().unwrap().is_none());
    put("Genesis Plus GX");
    let found = look().unwrap().expect("the file RetroArch opens");
    assert_eq!(found.file, cheats.join("Genesis Plus GX/game.cht"));
    assert_eq!(found.rows.len(), 2);
    assert!(
        found
            .rows
            .iter()
            .all(|row| !row.ticked && !row.acknowledged)
    );
    assert!(found.matches(&world.request));
    assert_eq!(fs::read_to_string(&found.file).unwrap(), CHT);
    // Another core of the same RetroArch is not answered with this one's file.
    let mut other = world.request.clone();
    other.core_stem = "picodrive".into();
    let none = look_in_retroarch(&other, world.environment.clone(), &named).found;
    assert!(none.is_err());
}

// ---- Shared verified-game fixture ---------------------------------------

/// The fixture's ROM - discovered, scanned and DAT-verified through the
/// production pipeline - is handed to RetroArch with the selected cheat.
/// The fake RetroArch records the exact arguments and the temporary
/// profile it was given.
#[test]
fn a_verified_fixture_game_reaches_retroarch_with_core_config_and_selected_cheat() {
    let fixture = crate::gui_v2::verified_game_fixture::VerifiedGame::new();
    let platform = fixture
        .verified_platform()
        .expect("a verified game with a scanned platform");
    let world = World::with_core(
        "Snes9x",
        "snes9x",
        "Super Nintendo Entertainment System",
        Some(&fixture.rom),
        &platform,
    );
    let rom = fs::read(&fixture.rom).unwrap();
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let cheat_path = world.root.join("my-cheats").join("pick.cht");
    // The selection the launch is bound to: this ROM, this core, this file.
    assert_eq!(choice.file, cheat_path);
    assert_eq!(choice.content, fixture.rom);
    assert_eq!(choice.core_stem, "snes9x");
    let mut launched = world.launch(&choice).expect("the launch should start");
    finish(&mut launched);

    let args: Vec<String> = fs::read_to_string(world.args())
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let core = world.root.join("cores").join("snes9x_libretro.so");
    let at = |flag: &str| args.iter().position(|arg| arg == flag);
    let core_at = at("-L").expect("a core argument");
    assert_eq!(Path::new(&args[core_at + 1]), core, "{args:?}");
    let config_at = at("--config").expect("a config argument");
    let config = Path::new(&args[config_at + 1]);
    assert!(
        !config.starts_with(world.root.join("config")),
        "RetroArch must get a temporary profile, not the user's: {args:?}"
    );
    // Exactly: --verbose -L <core> <content> --config <temporary profile>.
    // `--verbose` is how a managed launch gets RetroArch to say why it
    // failed; it is an argument for this run only and changes no setting.
    assert_eq!(
        args.first().map(String::as_str),
        Some("--verbose"),
        "{args:?}"
    );
    assert_eq!(args.len(), 6, "{args:?}");
    assert_eq!(
        Path::new(&args[core_at + 2]),
        fixture.rom.as_path(),
        "the verified ROM is the content: {args:?}"
    );
    // The temporary profile RetroArch saw carries the ticked cheat only.
    let cheats = recorded_cheats(&world);
    assert!(cheats.contains("Infinite Lives"), "{cheats}");
    assert!(!cheats.contains("Max Ammo"), "{cheats}");
    let RetroArchCheatLaunch::WithCheats { session, .. } = &launched else {
        unreachable!()
    };
    assert_eq!(session.receipt().cleanup, CleanupOutcome::Completed);
    // Nothing the user owns changed.
    assert_eq!(fs::read(&fixture.rom).unwrap(), rom);
    assert_eq!(fs::read_to_string(&cheat_path).unwrap(), CHT);
}

/// A cheat launch takes its save check from the output as captured, before
/// any of it is let go of, exactly like a plain launch.
#[cfg(target_os = "linux")]
#[test]
fn a_cheat_launch_that_exits_normally_after_a_failed_save_warns_about_the_save() {
    use super::SaveCheck;
    use super::save_check_tests::{SRAM_FAILED, SRAM_OK, rendered};

    let kept_output = |state: &mut RetroArchLaunchState| match state.tracked.as_mut() {
        Some((_, super::RetroArchLaunchStage::ExitedCheats { session, .. })) => session
            .process_mut()
            .and_then(|process| process.poll())
            .map_or(0, |report| report.stderr.len()),
        _ => panic!("expected an exited cheat launch"),
    };

    // Real RetroArch 1.21.0 output: the save folder was read-only, exit 0.
    let world = World::new("Genesis Plus GX");
    fs::write(world.root.join("record.stderr"), SRAM_FAILED).unwrap();
    let mut state = state_for(&world, world.choice(CHT, &["Infinite Lives"]));
    state.start_with_cheats(world.request.clone());
    run_state(&mut state);
    assert!(state.smoke_receipt().is_some(), "this was a cheat launch");
    for _ in 0..3 {
        let display = state.display_for(&world.request);
        let RetroArchLaunchDisplay::Exited { success, saves, .. } = &display else {
            panic!("expected an exited launch");
        };
        assert!(success);
        assert!(matches!(saves, SaveCheck::WriteFailed { .. }), "{saves:?}");
        let text = rendered(&display);
        assert!(
            text.contains("Your progress may not have been saved"),
            "{text}"
        );
        assert!(!text.contains("RetroArch closed normally."), "{text}");
    }
    assert!(
        kept_output(&mut state) > 0,
        "a save problem keeps its details"
    );

    // The same route with a save that was written: no warning, and only then
    // is the capture let go of.
    let world = World::new("Genesis Plus GX");
    fs::write(world.root.join("record.stderr"), SRAM_OK).unwrap();
    let mut state = state_for(&world, world.choice(CHT, &["Infinite Lives"]));
    state.start_with_cheats(world.request.clone());
    run_state(&mut state);
    let display = state.display_for(&world.request);
    let RetroArchLaunchDisplay::Exited { saves, .. } = &display else {
        panic!("expected an exited launch");
    };
    assert!(
        matches!(saves, SaveCheck::NoFailureDetected { .. }),
        "{saves:?}"
    );
    assert_eq!(kept_output(&mut state), 0);
}

#[test]
fn an_ended_play_hands_its_build_core_and_game_on_so_its_new_states_become_verified() {
    use archivefs_core::save_library::state_origin::{self, RetroArchRun};
    use archivefs_core::save_snapshots::StateCompatibility;
    use std::sync::{Arc, Mutex};
    let world = World::new("Genesis Plus GX");
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let mut state = state_for(&world, choice);
    let runs: Arc<Mutex<Vec<RetroArchRun>>> = Arc::default();
    let seen = runs.clone();
    state.record_states_with(Arc::new(move |run| seen.lock().unwrap().push(run)));
    // RetroArch and the core were installed before this run started: a
    // change at or after the launch second means nothing is recorded.
    std::thread::sleep(Duration::from_millis(1100));
    state.start_with_cheats(world.request.clone());
    run_state(&mut state);
    let runs = runs.lock().unwrap().clone();
    let [run] = runs.as_slice() else {
        panic!("one ended run, got {}", runs.len())
    };
    assert!(run.made_with_cheats);
    assert_eq!(
        run.game_key.as_deref(),
        Some(world.request.expected_game_key.as_str())
    );
    assert!(run.arguments.iter().any(|a| a == "-L"));
    // A state RetroArch wrote during that run is recorded for that build,
    // core and game, and then restores as Verified; one from before is not.
    let states = world.root.join("states");
    let before = states.join("game.state1");
    fs::write(&before, b"older").unwrap();
    fs::File::options()
        .write(true)
        .open(&before)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(run.launched_unix_seconds - 600))
        .unwrap();
    let written = states.join("game.state2");
    fs::write(&written, b"made during the run").unwrap();
    let records = world.root.join("state-records");
    let now = run.launched_unix_seconds + 5;
    assert_eq!(
        state_origin::record_retroarch_run(&records, run, &states, now).unwrap(),
        1
    );
    let recorded = state_origin::recorded_for_sha(&records, &{
        use sha2::Digest;
        sha2::Sha256::digest(b"made during the run")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    })
    .unwrap();
    let installed = state_origin::as_installed_now(&recorded).unwrap();
    assert_eq!(
        state_origin::compatibility_of_path(&records, &written, Some(&installed)),
        StateCompatibility::Verified
    );
    assert!(matches!(
        state_origin::compatibility_of_path(&records, &before, Some(&installed)),
        StateCompatibility::Unknown(_)
    ));
}

/// A fake process table: `comm` running, or only a shell.
fn processes(
    world: &World,
    name: &str,
    comm: &str,
) -> archivefs_core::memory_card_inventory::restore_guard::ProcScanQuiescence {
    let root = world.root.join(name);
    let p = root.join("10");
    fs::create_dir_all(p.join("fd")).unwrap();
    fs::write(p.join("comm"), format!("{comm}\n")).unwrap();
    fs::write(p.join("cmdline"), format!("/usr/bin/{comm}\0")).unwrap();
    fs::write(p.join("status"), "State:\tS (sleeping)\n").unwrap();
    archivefs_core::memory_card_inventory::restore_guard::ProcScanQuiescence::with_root(root)
}

/// The Play-with-cheats flow with the real protection step, over this test's
/// own snapshot folder and process table; locations as the Saves page names
/// them for a remembered RetroArch profile.
fn launch_protecting(
    world: &World,
    choice: &Choice,
    observer: &archivefs_core::memory_card_inventory::restore_guard::ProcScanQuiescence,
) -> Result<RetroArchCheatLaunch, String> {
    use archivefs_core::save_library::storage::Guard;
    use archivefs_core::save_snapshots::{SaveArtifactType, SaveLocation, SaveProvenance};
    let snapshots = world.root.join("snapshots");
    let locate = |path: &Path, kind: SaveArtifactType| -> Result<SaveLocation, String> {
        Ok(SaveLocation {
            path: path.to_path_buf(),
            emulator: Some("RetroArch".into()),
            profile: Some("retroarch-native".into()),
            artifact_type: kind,
            provenance: SaveProvenance::ConfiguredPath,
        })
    };
    super::retroarch_cheats::launch_protected(
        &world.request,
        choice,
        &TestProbe,
        &world.environment,
        &|request, command, facts, core, overrides| {
            super::retroarch_cheats::protect_saves_in(
                request,
                command,
                facts,
                core,
                overrides,
                &snapshots,
                &Guard::default(),
                observer,
                &locate,
            )
        },
    )
}

#[test]
fn play_with_cheats_keeps_the_saves_first_and_leaves_them_as_they_were() {
    let world = World::new("Genesis Plus GX");
    let save = world.root.join("saves/game.srm");
    let state = world.root.join("states/game.state1");
    fs::write(&save, b"hard mode, level 4").unwrap();
    fs::write(&state, b"state before cheats").unwrap();
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let closed = processes(&world, "proc-closed", "bash");
    let mut launched = launch_protecting(&world, &choice, &closed).expect("launch");
    finish(&mut launched);
    // RetroArch started, after both were kept as verified pre-cheat snapshots
    // of this game; the saves themselves were only read.
    assert!(world.args().exists());
    let listing =
        archivefs_core::save_snapshots::history::list_snapshots(&world.root.join("snapshots"));
    assert_eq!(listing.snapshots.len(), 2, "{:?}", listing.warnings);
    let identity = format!("LooseRomSha256:{}", world.request.expected_game_key);
    for snapshot in &listing.snapshots {
        assert!(archivefs_core::save_library::pre_cheat::is_pre_cheat(
            snapshot
        ));
        assert_eq!(
            snapshot.manifest.game_identity.as_deref(),
            Some(identity.as_str())
        );
        archivefs_core::save_snapshots::verify_snapshot(snapshot).unwrap();
    }
    assert_eq!(fs::read(&save).unwrap(), b"hard mode, level 4");
    assert_eq!(fs::read(&state).unwrap(), b"state before cheats");
}

#[test]
fn when_the_saves_cannot_be_kept_the_game_is_not_started_with_cheats() {
    let world = World::new("Genesis Plus GX");
    let save = world.root.join("saves/game.srm");
    fs::write(&save, b"hard mode, level 4").unwrap();
    let choice = world.choice(CHT, &["Infinite Lives"]);
    // A RetroArch is already running: nothing can be kept, so nothing starts.
    let running = processes(&world, "proc-running", "retroarch");
    let error = launch_protecting(&world, &choice, &running)
        .err()
        .expect("must be refused");
    assert!(
        error.contains(super::retroarch_cheats::PROTECTION_FAILED)
            && error.contains("You can play without cheats"),
        "{error}"
    );
    assert!(!world.args().exists(), "RetroArch must not have started");
    assert!(!world.root.join("snapshots").exists());
    assert_eq!(fs::read(&save).unwrap(), b"hard mode, level 4");
}

#[test]
fn a_linked_save_is_not_left_out_and_the_game_is_not_started_with_cheats() {
    let world = World::new("Genesis Plus GX");
    let real = world.root.join("saves/other.bin");
    fs::write(&real, b"hard mode, level 4").unwrap();
    symlink(&real, world.root.join("saves/game.srm")).unwrap();
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let closed = processes(&world, "proc-closed", "bash");
    let error = launch_protecting(&world, &choice, &closed)
        .err()
        .expect("must be refused");
    assert!(
        error.contains(super::retroarch_cheats::PROTECTION_FAILED) && error.contains("link"),
        "{error}"
    );
    assert!(!world.args().exists(), "RetroArch must not have started");
    assert_eq!(fs::read(&real).unwrap(), b"hard mode, level 4");
}

#[test]
fn a_save_kept_beside_the_game_is_backed_up_before_play_with_cheats() {
    let world = World::new("Genesis Plus GX");
    let mut config = fs::read_to_string(world.real_config()).unwrap();
    config.push_str("savefiles_in_content_dir = \"true\"\n");
    fs::write(world.real_config(), config).unwrap();
    let beside = world
        .request
        .selected_content_path
        .with_file_name("game.srm");
    fs::write(&beside, b"hard mode, level 4").unwrap();
    let choice = world.choice(CHT, &["Infinite Lives"]);
    let closed = processes(&world, "proc-closed", "bash");
    let mut launched = launch_protecting(&world, &choice, &closed).expect("launch");
    finish(&mut launched);
    let listing =
        archivefs_core::save_snapshots::history::list_snapshots(&world.root.join("snapshots"));
    assert!(
        listing
            .snapshots
            .iter()
            .any(|s| s.manifest.original_save_path == beside),
        "{:?}",
        listing.snapshots
    );
    assert_eq!(fs::read(&beside).unwrap(), b"hard mode, level 4");
    // Reachable afterwards: listed under the game it was kept for.
    // Kept under the launch's key, and found by the Saves page from the
    // catalogue's names alone.
    let key = archivefs_core::save_library::pre_cheat::game_key_of_content(
        &world.request.selected_content_path,
    )
    .unwrap();
    let backups = archivefs_core::save_library::pre_cheat::backups_for_game(
        &world.root.join("snapshots"),
        &key,
    );
    assert!(
        backups
            .iter()
            .any(|s| s.manifest.original_save_path == beside)
    );
}

const GAMBATTE_STYLE: &str = "cheats = 2\ncheat0_desc = \"Infinite Health\"\ncheat0_code = \"8000AA00\"\ncheat0_enable = true\ncheat1_desc = \"Max Ammo\"\ncheat1_code = \"8000BB00\"\ncheat1_enable = false\n";

#[test]
fn a_plain_play_uses_exactly_the_cheats_switched_on_in_the_file_emuwiz_wrote() {
    use super::installed_cheats::{Offer, offer_from};
    use archivefs_core::patch_manager::WrittenCht;
    let world = World::new("Genesis Plus GX");
    let file = world.cheat_file(GAMBATTE_STYLE);
    match offer_from(&world.request, WrittenCht::Ours(file.clone())) {
        Offer::Use { choice, note } => {
            // Only the switched-on one, reviewed by switching it on.
            let ticked: Vec<_> = choice
                .rows
                .iter()
                .filter(|r| r.ticked)
                .map(|r| (r.candidate.title.as_str(), r.acknowledged))
                .collect();
            assert_eq!(ticked, [("Infinite Health", true)]);
            assert!(
                note.starts_with("Started with 1 cheat on: Infinite Health"),
                "{note}"
            );
            assert!(choice.selections().is_ok());
        }
        other => panic!("{other:?}"),
    }
    // A changed file with a cheat on is not used, and says so; with none on it is silent.
    let changed = |file: &Path| {
        WrittenCht::Unusable {
        file: file.to_path_buf(),
        why: "this game's cheat file has changed since EmuWiz wrote it, so EmuWiz will not decide for it".into(),
    }
    };
    match offer_from(&world.request, changed(&file)) {
        Offer::Ordinary(why) => assert!(why.contains("changed since EmuWiz wrote it"), "{why}"),
        other => panic!("{other:?}"),
    }
    // Nothing switched on: an ordinary Play with nothing to say.
    let off = world.cheat_file(CHT);
    assert!(matches!(
        offer_from(&world.request, WrittenCht::Ours(off.clone())),
        Offer::Nothing
    ));
    assert!(matches!(
        offer_from(&world.request, WrittenCht::None),
        Offer::Nothing
    ));
    assert!(matches!(
        offer_from(&world.request, changed(&off)),
        Offer::Nothing
    ));
}

#[test]
fn a_linked_disc_sheet_stays_on_the_ordinary_route_with_the_reason() {
    use super::installed_cheats::{Offer, offer_from};
    use archivefs_core::patch_manager::WrittenCht;
    let real = World::new("Genesis Plus GX");
    let dir = real.root.join("linked");
    fs::create_dir_all(&dir).unwrap();
    let target = dir.join("real.cue");
    fs::write(&target, "FILE \"a.bin\" BINARY\n").unwrap();
    let link = dir.join("game.cue");
    symlink(&target, &link).unwrap();
    assert!(archivefs_core::launch::linked_media::is_linked_descriptor(
        &link
    ));
    let mut request = real.request.clone();
    request.selected_content_path = link;
    let file = real.cheat_file(GAMBATTE_STYLE);
    match offer_from(&request, WrittenCht::Ours(file)) {
        Offer::Ordinary(why) => assert!(why.contains("disc sheet is a link"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_file_of_an_earlier_version_asks_on_the_game_page_and_is_not_used_by_this_play() {
    use super::installed_cheats::{
        CardButton, InstalledState, Offer, PlayUse, card_words, offer_from,
    };
    use archivefs_core::patch_manager::WrittenCht;
    let world = World::new("Genesis Plus GX");
    let file = world.cheat_file(GAMBATTE_STYLE);
    match offer_from(&world.request, WrittenCht::Ask(file.clone())) {
        Offer::Ordinary(why) => assert!(why.contains("not as EmuWiz left it"), "{why}"),
        other => panic!("{other:?}"),
    }
    let earlier = InstalledState {
        written: WrittenCht::Ask(file.clone()),
        on: vec!["Infinite Health".into()],
        note: None,
        play: PlayUse::Uses,
    };
    let (words, button) = card_words(&earlier).unwrap();
    assert!(
        words.contains("1 cheat (Infinite Health) is in this game's cheat file")
            && words.ends_with("Use it for this game?"),
        "{words}"
    );
    assert_eq!(button, CardButton::UseForThisGame);
    let ours = InstalledState {
        written: WrittenCht::Ours(file),
        on: vec!["Infinite Health".into(), "Max Ammo".into()],
        note: None,
        play: PlayUse::Uses,
    };
    let (words, button) = card_words(&ours).unwrap();
    assert!(
        words.contains("2 cheats on: Infinite Health, Max Ammo"),
        "{words}"
    );
    assert_eq!(button, CardButton::PlayWithoutCheats);
    // Nothing switched on: the page says nothing.
    assert!(
        card_words(&InstalledState {
            written: WrittenCht::None,
            on: Vec::new(),
            note: None,
            play: PlayUse::Uses,
        })
        .is_none()
    );
}

#[test]
fn saying_the_cheats_are_for_this_game_takes_away_why_the_last_play_left_them_out() {
    let world = World::new("Genesis Plus GX");
    let content = world.request.selected_content_path.clone();
    let mut state = super::RetroArchLaunchState::default();
    let (_keep, receiver) = std::sync::mpsc::channel();
    state.tracked = Some((
        super::RetroArchLaunchKey::from_request(&world.request),
        super::RetroArchLaunchStage::Starting { receiver },
    ));
    state.note_not_used(&world.request, "left out".into());
    assert_eq!(state.cheat_notes_for_content(&content).len(), 1);
    // Another game's answer changes nothing here.
    state.forget_not_used(&world.root.join("Other.gg"));
    assert_eq!(state.cheat_notes_for_content(&content).len(), 1);
    state.forget_not_used(&content);
    assert!(state.cheat_notes_for_content(&content).is_empty());
}

/// Owner: "when EmuWiz displays a cheat as Off, it must actually be off."
#[test]
fn a_retroarch_that_switches_cheats_on_itself_is_never_promised_to_play_without_them() {
    use super::installed_cheats::{
        CardButton, InstalledState, MAY_START_ANYWAY, Offer, PlayUse, card_words, offer_from,
    };
    use archivefs_core::patch_manager::WrittenCht;
    let world = World::new("Genesis Plus GX");
    let file = world.cheat_file(GAMBATTE_STYLE);
    let mut request = world.request.clone();
    let settings = world.root.join("own.cfg");
    request.expected_configuration_file = Some(settings.clone());
    let said =
        |request: &RetroArchLaunchRequest| match offer_from(request, WrittenCht::Ask(file.clone()))
        {
            Offer::Ordinary(why) => why,
            other => panic!("{other:?}"),
        };
    fs::write(&settings, "apply_cheats_after_load = \"false\"\n").unwrap();
    assert!(said(&request).contains("this Play does not use it"));
    fs::write(&settings, "apply_cheats_after_load = \"true\"\n").unwrap();
    assert_eq!(said(&request), MAY_START_ANYWAY);
    let (words, button) = card_words(&InstalledState {
        written: WrittenCht::Ours(file),
        on: vec!["Infinite Health".into()],
        note: None,
        play: PlayUse::ByItself,
    })
    .unwrap();
    assert!(words.contains("switch it off under Cheats"), "{words}");
    assert_eq!(button, CardButton::None);
}

#[test]
fn a_refused_start_never_says_started_with_cheats() {
    let world = World::new("Genesis Plus GX");
    let content = world.request.selected_content_path.clone();
    let choice = world.choice(CHT, &["Infinite Lives"]);
    // The file changes after it was read: the launch refuses.
    fs::write(world.cheat_file(CHT), CHT.replace("8000AA00", "8000FF00")).unwrap();
    let mut state = state_for(&world, choice.clone());
    state.start_installed_cheats(
        world.request.clone(),
        choice,
        "Started with 1 cheat on: Infinite Lives.".into(),
    );
    assert!(state.cheat_notes_for_content(&content).is_empty());
    run_state(&mut state);
    assert!(state.failure_detail().is_some());
    assert!(state.cheat_notes_for_content(&content).is_empty());
    assert!(!world.args().exists(), "RetroArch must not have started");
}

#[test]
fn a_game_in_a_zip_says_before_play_that_its_cheats_are_not_started_yet() {
    use super::installed_cheats::{CardButton, PlayUse, card_words, state};
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let game = root.join("Game.zip");
    fs::write(&game, b"zip bytes").unwrap();
    let file = root.join("Game.cht");
    fs::write(
        &file,
        "cheats = 1\ncheat0_desc = \"Infinite Lives\"\ncheat0_code = \"AAAA\"\ncheat0_enable = true\n",
    )
    .unwrap();
    // Cheats & Mods wrote the file for this game.
    archivefs_core::patch_manager::record_tie(&root.join("data"), &game, &file).unwrap();
    let found = state(&game, &root.join("data"));
    let (words, button) = card_words(&found).expect("the card says something");
    assert!(
        words.contains("1 cheat (Infinite Lives) is saved"),
        "{words}"
    );
    assert!(words.contains("ZIP"), "{words}");
    assert_eq!(button, CardButton::None);
    // A loose game whose Play would leave them out never reads "1 cheat on".
    let game = root.join("Game.gb");
    fs::write(&game, b"game").unwrap();
    archivefs_core::patch_manager::record_tie(&root.join("data"), &game, &file).unwrap();
    let mut found = state(&game, &root.join("data"));
    let words = |found: &_| card_words(found);
    let (on, button) = words(&found).unwrap();
    assert!(on.starts_with("1 cheat on: Infinite Lives"), "{on}");
    assert_eq!(button, CardButton::PlayWithoutCheats);
    found.play = PlayUse::Ordinary("Play starts another emulator.".into());
    assert_eq!(
        words(&found),
        Some(("Play starts another emulator.".into(), CardButton::None))
    );
    found.play = PlayUse::NotReady;
    assert_eq!(words(&found), None);
}
