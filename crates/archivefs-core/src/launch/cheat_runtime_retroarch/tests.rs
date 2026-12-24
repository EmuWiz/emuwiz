//! RetroArch adapter tests. Real preflight, real discovery, real planner and a
//! real spawn of a fake `retroarch` script that records what it was handed.
//! The real RetroArch install and the real user config are never involved.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::*;
use crate::emulator_environment::HostReadOnlyFilesystem;
use crate::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
use crate::game_identity::inspect_catalogued_game_identity;
use crate::launch::cheat_launch_plan::{CheatLaunchFormat, CheatVariant};
use crate::launch::cheat_runtime::{CheatRuntimeStage, CleanupOutcome, RuntimeEffect};
use crate::patch_manager::{
    CheatApplicabilityInput, CheatApplicabilityState, CheatParseEvidence, CheatPlatform,
    CheatSourceReference, assess_cheat_applicability, parse_cht_text,
};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn unique(label: &str) -> String {
    format!(
        "{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

struct World {
    root: PathBuf,
    request: RetroArchLaunchRequest,
    environment: DiscoveryEnvironment,
    /// Whether the player's own RetroArch is open is answered from a process
    /// list of this world: on the real one another test's stand-in named
    /// `retroarch` rightly delays saving the settings.
    settings_list: Option<OwnProcessList>,
    /// The same for whether a launch's RetroArch has closed, for each launch
    /// folder (see [`World::own_folder_list`]).
    folder_lists: std::cell::RefCell<Vec<OwnProcessList>>,
}

impl World {
    fn new(label: &str, with_save_dirs: bool) -> Self {
        let mut world = Self::new_in(
            &std::env::temp_dir(),
            label,
            with_save_dirs,
            b"synthetic mega drive rom bytes",
        );
        let list = OwnProcessList::new(&world, "for-settings", world.real_config());
        world.settings_list = Some(list);
        world
    }

    /// Whether the RetroArch of the launch in `folder` has closed is answered
    /// from a process list of this world too; returns that list. A list the
    /// test registered for this folder before goes first.
    fn own_folder_list(&self, folder: PathBuf) -> PathBuf {
        let own = OwnProcessList::new(self, &unique("for-folder"), folder);
        let list = own.list.clone();
        self.folder_lists.borrow_mut().push(own);
        list
    }

    /// `base` lets a real-RetroArch probe place the whole fixture somewhere a
    /// Flatpak can see (the host `/tmp` is private to it).
    fn new_in(base: &std::path::Path, label: &str, with_save_dirs: bool, rom: &[u8]) -> Self {
        let root = base.join(format!("emuwiz-ra-runtime-{}", unique(label)));
        let _ = fs::remove_dir_all(&root);
        let write = |rel: &str, bytes: &[u8]| {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, bytes).unwrap();
            p
        };
        // The fake emulator copies the scratch profile it was pointed at, and
        // its own argv, into a record directory, then exits.
        let script = write(
            "bin/retroarch",
            format!(
                "#!/bin/sh\nrec=\"{rec}\"\nmkdir -p \"$rec\"\nprintf '%s\\n' \"$@\" > \"$rec/args.txt\"\n\
                 while [ $# -gt 0 ]; do if [ \"$1\" = \"--config\" ]; then cp -r \"$(dirname \"$(dirname \"$2\")\")\" \"$rec/profile\"; fi; shift; done\nexit 0\n",
                rec = root.join("record").display()
            )
            .as_bytes(),
        );
        let body = fs::read_to_string(&script).unwrap();
        fs::write(root.join("fixture-retroarch-body.sh"), &body).unwrap();
        crate::verified_game_fixture::compile_native_test_executable(&script, &body).unwrap();
        fs::create_dir_all(root.join("saves")).unwrap();
        fs::create_dir_all(root.join("states")).unwrap();
        let mut cfg = format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\nvideo_driver = \"vulkan\"\ninput_player1_a = \"x\"\ncheat_database_path = \"/user/own/cheats\"\nconfig_save_on_exit = \"true\"\n",
            root.join("cores").display(),
            root.join("info").display()
        );
        if with_save_dirs {
            cfg.push_str(&format!(
                "savefile_directory = \"{}\"\nsavestate_directory = \"{}\"\n",
                root.join("saves").display(),
                root.join("states").display()
            ));
        }
        write("config/retroarch/retroarch.cfg", cfg.as_bytes());
        write("cores/genesis_plus_gx_libretro.so", b"stub core");
        write("info/genesis_plus_gx.info", b"systemname = \"megadrive\"\n");
        let content = write("content/game.md", rom);
        let key = inspect_catalogued_game_identity(&content, Some("MegaDrive"))
            .verified_loose_rom_sha256()
            .expect("verifiable loose rom")
            .to_string();
        let request = RetroArchLaunchRequest {
            launch_choice: None,
            selected_content_path: content,
            expected_platform_id: "MegaDrive".into(),
            expected_game_key: key,
            profile: ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            core_stem: "genesis_plus_gx".into(),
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
            settings_list: None,
            folder_lists: std::cell::RefCell::default(),
        }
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

fn selection() -> RetroArchCheatSelection {
    let parsed = parse_cht_text(
        "cheat0_desc = \"Infinite Lives\"\ncheat0_code = \"8000AA00\"\ncheat0_enable = false\n\
         cheat1_desc = \"Max Ammo\"\ncheat1_code = \"8000BB00\"\ncheat1_enable = false\n",
    )
    .unwrap();
    let mut report = assess_cheat_applicability(&CheatApplicabilityInput {
        game: Default::default(),
        association: Default::default(),
        document: parsed.reconciliation_entries(
            "game",
            true,
            CheatPlatform::GameCube,
            "local",
            "a.cht",
        )[0]
        .document
        .clone(),
        parsing: CheatParseEvidence::Valid,
        native_cht: Some(parsed.entries[0].clone()),
        route: None,
        reconciliation: None,
    });
    report.state = CheatApplicabilityState::ExactGameMatch;
    report.blockers.clear();
    let candidate = |id: &str, entry: usize| CheatCandidate {
        logical_id: id.into(),
        title: id.into(),
        unresolved_conflict: false,
        variants: vec![CheatVariant {
            variant_id: "v1".into(),
            source: CheatSourceReference {
                provider: "local".into(),
                source_id: format!("{id}.cht"),
                source_path: None,
                source_sha256: None,
                entry_index: None,
            },
            format: CheatLaunchFormat::RetroArchCht,
            applicability: report.clone(),
            entry: Some(parsed.entries[entry].clone()),
        }],
    };
    RetroArchCheatSelection {
        additional_sources: Vec::new(),
        start_from_snapshot: false,
        pre_cheat_snapshots: Vec::new(),
        gb_bank1_after_check: Vec::new(),
        live: Vec::new(),
        expected_core: None,
        expected_executable: None,
        candidates: vec![candidate("lives", 0), candidate("ammo", 1)],
        selections: vec![CheatLaunchSelection {
            logical_id: "lives".into(),
            variant_id: None,
            review_acknowledged: false,
        }],
        core_library_name: "Genesis Plus GX".into(),
        effective_overrides: vec![],
    }
}

#[test]
fn picture_styles_need_no_save_folders_but_save_protection_still_does() {
    // A RetroArch with no explicit save / save-state folders: the folders
    // save protection needs are unresolved, but a picture style only needs the
    // settings file, so it must still be found (review thread on #783).
    let world = World::new("display-only", false);
    let command = preflight_retroarch_cheat_launch(
        &world.request,
        &HostReadOnlyFilesystem,
        &world.environment,
    )
    .unwrap();
    assert!(real_retroarch_folders(&command, &HostReadOnlyFilesystem, &world.environment).is_err());
    let (config, _shaders) =
        real_retroarch_display_folders(&command, &HostReadOnlyFilesystem, &world.environment)
            .unwrap();
    assert_eq!(config, world.real_config());
}

#[test]
fn selected_installation_drives_plain_and_cheat_launches_and_protected_save_paths() {
    let mut world = World::new("selected-installation", true);
    let second = world.root.join("second/retroarch");
    fs::create_dir_all(second.parent().unwrap()).unwrap();
    crate::verified_game_fixture::compile_native_test_executable(
        &second,
        &fs::read_to_string(world.root.join("fixture-retroarch-body.sh")).unwrap(),
    )
    .unwrap();
    let wrapper = world.root.join("flatpak-wrapper/retroarch");
    fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
    fs::write(
        &wrapper,
        "#!/bin/sh\nexec flatpak run org.libretro.RetroArch \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    world.environment.path = Some(
        std::env::join_paths([
            world.root.join("bin"),
            world.root.join("second"),
            world.root.join("flatpak-wrapper"),
        ])
        .unwrap(),
    );
    world.environment.explicit_executables = vec![second.clone()];
    world.request.expected_executable_binding = Some(
        crate::launch::execution::RetroArchExecutableBinding::capture(second.clone()).unwrap(),
    );
    let config_before = fs::read(world.real_config()).unwrap();
    let command = preflight_retroarch_cheat_launch(
        &world.request,
        &HostReadOnlyFilesystem,
        &world.environment,
    )
    .unwrap();
    assert_eq!(command.executable, second);
    let facts = retroarch_facts(
        &command,
        &HostReadOnlyFilesystem,
        &world.environment,
        &selection(),
        planned_workspace(&unique("selected-facts")),
    )
    .unwrap();
    assert_eq!(facts.real_config_path, Some(world.real_config()));
    assert_eq!(facts.real_save_directory, Some(world.root.join("saves")));
    assert_eq!(facts.real_state_directory, Some(world.root.join("states")));
    let id = unique("selected-cheats");
    let mut launched = launch(&world, &selection(), &id).unwrap();
    wait_finished(&mut launched);
    assert!(world.root.join("record/args.txt").is_file());
    assert_eq!(fs::read(world.real_config()).unwrap(), config_before);
    assert_eq!(
        fs::read_to_string(wrapper).unwrap(),
        "#!/bin/sh\nexec flatpak run org.libretro.RetroArch \"$@\"\n"
    );
}

#[test]
fn selected_shared_settings_appimage_uses_one_temporary_config_for_cheats() {
    let mut world = World::new("selected-appimage", true);
    let appimage = world.root.join("Applications/RetroArch.AppImage");
    fs::create_dir_all(appimage.parent().unwrap()).unwrap();
    fs::copy(world.root.join("bin/retroarch"), &appimage).unwrap();
    fs::create_dir_all(world.root.join("desktop")).unwrap();
    fs::write(
        world.root.join("desktop/retroarch.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName=RetroArch\nExec={}\n",
            appimage.display()
        ),
    )
    .unwrap();
    world.environment.app_image_search_roots = vec![world.root.join("Applications")];
    world.environment.desktop_file_roots = vec![world.root.join("desktop")];
    world.environment.explicit_executables = vec![appimage.clone()];
    world.request.profile.profile_kind = ProfileKind::AppImage;
    world.request.expected_appimage_executable = Some(appimage.clone());
    let config_before = fs::read(world.real_config()).unwrap();
    let plain = preflight_retroarch_cheat_launch(
        &world.request,
        &HostReadOnlyFilesystem,
        &world.environment,
    )
    .unwrap();
    assert_eq!(plain.executable, appimage);
    assert_eq!(
        &plain.arguments[..2],
        &[
            OsString::from("--config"),
            world.real_config().into_os_string()
        ]
    );
    let alternate = world.root.join("alternate/retroarch.cfg");
    fs::create_dir_all(alternate.parent().unwrap()).unwrap();
    fs::write(&alternate, &config_before).unwrap();
    let desktop = world.root.join("desktop/retroarch.desktop");
    let desktop_before = fs::read(&desktop).unwrap();
    fs::write(
        &desktop,
        format!(
            "[Desktop Entry]\nType=Application\nName=RetroArch\nExec={} --config {}\n",
            plain.executable.display(),
            alternate.display()
        ),
    )
    .unwrap();
    assert!(
        retroarch_facts(
            &plain,
            &HostReadOnlyFilesystem,
            &world.environment,
            &selection(),
            planned_workspace(&unique("config-drift"))
        )
        .unwrap_err()
        .contains("settings scope changed")
    );
    world.request.expected_configuration_file = Some(world.real_config());
    assert_eq!(
        preflight_retroarch_cheat_launch(
            &world.request,
            &HostReadOnlyFilesystem,
            &world.environment
        )
        .unwrap_err()
        .kind,
        crate::launch::LaunchPreflightErrorKind::ExecutableSelectionStale
    );
    fs::write(desktop, desktop_before).unwrap();
    let mut launched = launch(&world, &selection(), &unique("selected-appimage-cheats")).unwrap();
    wait_finished(&mut launched);
    let args = fs::read_to_string(world.root.join("record/args.txt")).unwrap();
    let args: Vec<_> = args.lines().collect();
    assert_eq!(args.iter().filter(|arg| **arg == "--config").count(), 1);
    assert_eq!(args[args.len() - 2], "--config");
    assert_ne!(PathBuf::from(args[args.len() - 1]), world.real_config());
    assert_eq!(fs::read(world.real_config()).unwrap(), config_before);
}

fn launch(
    world: &World,
    cheats: &RetroArchCheatSelection,
    id: &str,
) -> Result<RetroArchCheatLaunch, RetroArchCheatLaunchError> {
    if world.settings_list.is_some() {
        world.own_folder_list(workspace(id));
    }
    preflight_and_launch_retroarch_with_cheats(
        &world.request,
        &HostReadOnlyFilesystem,
        &world.environment,
        cheats,
        id,
    )
}

/// The folder of a launch made by [`launch`]: in EmuWiz's data folder, and
/// in the temporary one only when that is unknown.
fn workspace(id: &str) -> PathBuf {
    approved_retroarch_data_launch_root()
        .unwrap_or_else(|| CheatRuntimeRoots::default().approved_root)
        .join(workspace_name(id))
}

/// A folder in the temporary root, for the planner asked directly.
fn planned_workspace(id: &str) -> PathBuf {
    CheatRuntimeRoots::default()
        .approved_root
        .join(workspace_name(id))
}

fn wait_finished(launch: &mut RetroArchCheatLaunch) {
    let RetroArchCheatLaunch::WithCheats { session, .. } = launch else {
        panic!("no session")
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !session.is_finished() {
        session.poll();
        assert!(Instant::now() < deadline, "fake emulator never finished");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn no_selection_is_the_plain_canonical_launch_with_no_runtime_material() {
    let world = World::new("plain", true);
    let id = unique("plain");
    let mut cheats = selection();
    cheats.selections.clear();
    match launch(&world, &cheats, &id).unwrap() {
        RetroArchCheatLaunch::Plain(mut process) => {
            let deadline = Instant::now() + Duration::from_secs(20);
            while process.poll().is_none() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        RetroArchCheatLaunch::WithCheats { .. } => panic!("no cheats were selected"),
    }
    assert!(!workspace(&id).exists());
    let args = fs::read_to_string(world.root.join("record/args.txt")).unwrap();
    assert!(!args.contains("--config"), "{args}");
}

#[test]
fn a_selected_cheat_launches_retroarch_with_a_prepared_scratch_config_and_cleans_up() {
    let world = World::new("happy", true);
    let id = unique("happy");
    let real_before = fs::read(world.real_config()).unwrap();
    let rom_before = fs::read(&world.request.selected_content_path).unwrap();
    let mut launched = launch(&world, &selection(), &id).unwrap();
    wait_finished(&mut launched);
    let receipt = receipt_of(&launched).unwrap().clone();

    // The canonical argv comes first; the prepared config is appended.
    let args = fs::read_to_string(world.root.join("record/args.txt")).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    // Detailed logging is asked for at spawn, directly before the core flag.
    assert_eq!(lines[0], "--verbose");
    assert_eq!(lines[1], "-L");
    let at = lines
        .iter()
        .position(|l| *l == "--config")
        .expect("--config handed over");
    assert!(lines[at + 1].contains(&workspace_name(&id)), "{args}");

    // What RetroArch was pointed at: the user's settings, the generated pins,
    // and only the selected cheat.
    let profile = world.root.join("record/profile");
    let cfg = fs::read_to_string(profile.join("profile/retroarch.cfg")).unwrap();
    assert!(
        cfg.contains("video_driver = \"vulkan\""),
        "user settings are inherited"
    );
    assert!(cfg.contains("input_player1_a = \"x\""));
    // Stage B: this person saves settings on exit, so the copy does too
    // (what changed is written back after RetroArch exits); exactly once.
    assert_eq!(cfg.matches("config_save_on_exit = ").count(), 1, "{cfg}");
    assert!(cfg.contains("config_save_on_exit = \"true\""));
    assert!(
        !cfg.contains("/user/own/cheats"),
        "the user's cheat path is replaced"
    );
    assert!(cfg.contains(&world.root.join("saves").display().to_string()));
    let mut cht = String::new();
    fn collect(dir: &std::path::Path, out: &mut String) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                collect(&p, out)
            } else if p.extension().is_some_and(|x| x == "cht") {
                out.push_str(&fs::read_to_string(p).unwrap());
            }
        }
    }
    collect(&profile, &mut cht);
    assert!(
        cht.contains("Infinite Lives") && !cht.contains("Max Ammo"),
        "{cht}"
    );

    // Truthful receipt: handed over, effect unknown, cleaned up.
    assert_eq!(receipt.runtime_effect, RuntimeEffect::Unknown);
    assert!(
        receipt
            .stages
            .contains(&CheatRuntimeStage::PassedToEmulator)
    );
    assert!(receipt.stages.contains(&CheatRuntimeStage::ProcessStarted));
    assert!(
        receipt
            .stages
            .contains(&CheatRuntimeStage::RuntimeEffectUnknown)
    );
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed);
    assert!(!workspace(&id).exists());
    assert!(!receipt.has_violation());

    // Nothing of the user's was written.
    assert_eq!(fs::read(world.real_config()).unwrap(), real_before);
    assert_eq!(
        fs::read(&world.request.selected_content_path).unwrap(),
        rom_before
    );
    assert_eq!(fs::read_dir(world.root.join("saves")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(world.root.join("states")).unwrap().count(), 0);
}

#[test]
fn unresolved_save_directories_fail_closed_before_anything_is_created() {
    let world = World::new("nosaves", false);
    let id = unique("nosaves");
    match launch(&world, &selection(), &id) {
        Err(RetroArchCheatLaunchError::Facts(why)) => {
            assert!(why.contains("not resolved"), "{why}")
        }
        other => panic!("{:?}", other.err()),
    }
    assert!(!workspace(&id).exists());
    assert!(!world.root.join("record").exists(), "nothing was started");
}

#[test]
fn the_canonical_preflight_still_gates_cheat_launches() {
    let mut world = World::new("gate", true);
    world.request.expected_game_key = "0".repeat(64);
    let id = unique("gate");
    assert!(matches!(
        launch(&world, &selection(), &id),
        Err(RetroArchCheatLaunchError::Preflight(_))
    ));
    assert!(!workspace(&id).exists());
    assert!(!world.root.join("record").exists());
}

#[test]
fn a_selection_the_planner_blocks_creates_and_starts_nothing() {
    let world = World::new("blocked", true);
    let id = unique("blocked");
    let mut cheats = selection();
    cheats.selections[0].logical_id = "does-not-exist".into();
    assert!(matches!(
        launch(&world, &cheats, &id),
        Err(RetroArchCheatLaunchError::Cheats(_))
    ));
    assert!(!workspace(&id).exists());
    assert!(!world.root.join("record").exists());
}

#[test]
fn an_unusable_launch_id_is_refused() {
    let world = World::new("badid", true);
    assert!(launch(&world, &selection(), "../escape").is_err());
    assert!(!world.root.join("record").exists());
}

#[test]
fn the_scratch_config_keeps_user_settings_but_the_launch_owns_its_keys() {
    let seed = "# comment\n#include \"/elsewhere.cfg\"\nvideo_driver = \"gl\"\n\
                config_save_on_exit = \"true\"\ncheat_database_path = \"/user/cheats\"\n\
                savefile_directory = \"/user/saves\"\napply_cheats_after_load = \"false\"\n";
    let generated = "apply_cheats_after_load = \"true\"\ncheat_database_path = \"/scratch\"\n";
    let (text, kept) = compose_base_config(Some(seed), generated);
    assert!(text.contains("video_driver = \"gl\""));
    assert!(!text.contains("#include") && !text.contains("/elsewhere.cfg"));
    assert!(!text.contains("/user/cheats") && !text.contains("\"false\""));
    assert!(
        text.trim_end()
            .ends_with("cheat_database_path = \"/scratch\"")
    );
    assert_eq!(
        kept, 1,
        "only video_driver survives; the rest is owned by the launch"
    );
    // Deterministic, and no seed is fine.
    assert_eq!(
        compose_base_config(Some(seed), generated),
        compose_base_config(Some(seed), generated)
    );
    assert_eq!(compose_base_config(None, generated).1, 0);
}

// ---- argv ordering (verified against real RetroArch 1.22.2) ---------------

#[test]
fn the_prepared_config_is_the_final_pair_after_the_content_argument() {
    let world = World::new("argv-order", true);
    let id = unique("argv-order");
    let mut launched = launch(&world, &selection(), &id).unwrap();
    wait_finished(&mut launched);
    let args = fs::read_to_string(world.root.join("record/args.txt")).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    let content = world.request.selected_content_path.display().to_string();
    let content_at = lines
        .iter()
        .position(|l| *l == content)
        .expect("content argument");
    // Detailed logging is asked for at spawn, directly before the core flag.
    assert_eq!(lines[0], "--verbose");
    assert_eq!(lines[1], "-L");
    assert_eq!(lines[content_at + 1], "--config");
    assert_eq!(
        lines.len(),
        content_at + 3,
        "nothing follows the config: {args}"
    );
}

// ---- Flatpak: every resource the spawned process opens --------------------

const APP: &str = "org.libretro.RetroArch";

/// A world whose fake `retroarch` is classified as `flatpak run <app>` (the
/// real flatpak is never run) and a Flatpak layout rooted inside the world, so
/// "home" is the world itself and `/tmp` reservations do not apply to it.
struct FlatpakWorld {
    // The lower sandbox/resource executor is tested independently of discovery.
    // Production preflight now refuses script installs before this boundary.
    prepared: crate::launch::RetroArchCommand,
    world: World,
    host: FlatpakHost,
    roots: CheatRuntimeRoots,
}

impl FlatpakWorld {
    fn new(label: &str, sandbox_line: &str) -> Self {
        let world = World::new(label, true);
        let script = world.root.join("bin/retroarch");
        let prepared = preflight_retroarch_cheat_launch(
            &world.request,
            &HostReadOnlyFilesystem,
            &world.environment,
        )
        .unwrap();
        let body = fs::read_to_string(world.root.join("fixture-retroarch-body.sh")).unwrap();
        let body = body.replacen("#!/bin/sh\n", &format!("#!/bin/sh\n# {sandbox_line}\n"), 1);
        fs::write(&script, body).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let home = world.root.clone();
        let host = FlatpakHost {
            xdg_data_home: home.join(".local/share"),
            xdg_cache_home: home.join(".cache"),
            xdg_config_home: home.join(".config"),
            system_flatpak_root: home.join("system-flatpak"),
            home,
        };
        // The planner only accepts EmuWiz's own approved roots, so the workspace
        // root is the real EmuWiz data launch root (unique ids, cleaned up).
        let roots = CheatRuntimeRoots {
            approved_root: approved_retroarch_data_launch_root().expect("EmuWiz data dir"),
        };
        Self {
            prepared,
            world,
            host,
            roots,
        }
    }

    /// Grants the workspace root plus `extra` (a `;`-separated list).
    fn grant_data(&self, extra: &str) {
        let data = self.roots.approved_root.display();
        self.grant(&format!("{data};{extra}"));
    }

    fn grant(&self, filesystems: &str) {
        let dir = self
            .host
            .xdg_data_home
            .join("flatpak/app")
            .join(APP)
            .join("current/active");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("metadata"),
            format!("[Application]\nname={APP}\n\n[Context]\nfilesystems={filesystems};\n"),
        )
        .unwrap();
    }

    fn launch(&self, id: &str) -> Result<RetroArchCheatLaunch, RetroArchCheatLaunchError> {
        self.world.own_folder_list(self.workspace(id));
        launch_prepared_command(
            &self.world.request,
            self.prepared.clone(),
            &HostReadOnlyFilesystem,
            &self.world.environment,
            &selection(),
            &self.roots,
            id,
            Some(&self.host),
        )
    }

    fn workspace(&self, id: &str) -> PathBuf {
        self.roots.approved_root.join(workspace_name(id))
    }
}

const FLATPAK_RUN: &str = "exec flatpak run org.libretro.RetroArch \"$@\"";

#[test]
fn a_flatpak_cheat_launch_proceeds_only_when_every_resource_is_proven_reachable() {
    let f = FlatpakWorld::new("fp-ok", FLATPAK_RUN);
    f.grant_data("home");
    let id = unique("fp-ok");
    let mut launched = f.launch(&id).expect("every resource is reachable");
    wait_finished(&mut launched);
    let receipt = receipt_of(&launched).unwrap();
    // The workspace was the EmuWiz data root, not the host /tmp.
    assert!(
        receipt
            .workspace_root
            .as_ref()
            .unwrap()
            .starts_with(&f.roots.approved_root)
    );
    assert!(
        !receipt
            .workspace_root
            .as_ref()
            .unwrap()
            .starts_with(std::env::temp_dir().join("emuwiz"))
    );
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed);
    assert!(!f.workspace(&id).exists());
}

#[test]
fn a_flatpak_cheat_launch_names_the_first_resource_it_cannot_prove() {
    let f = FlatpakWorld::new("fp-each", FLATPAK_RUN);
    let r = f.world.root.display().to_string();
    let steps: [(&str, &'static str); 4] = [
        ("", "game content"),
        ("~/content:ro", "emulator core"),
        ("~/content:ro;~/cores:ro", "save directory"),
        ("~/content:ro;~/cores:ro;~/saves", "save-state directory"),
    ];
    for (grants, expected) in steps {
        f.grant_data(grants);
        let id = unique("fp-each");
        match f.launch(&id) {
            Err(RetroArchCheatLaunchError::Sandbox(RetroArchRootError::ResourceNotVisible {
                resource,
                path,
            })) => {
                assert_eq!(resource, expected, "{grants}");
                assert!(path.starts_with(&r), "{path:?}");
            }
            other => panic!("{grants}: {:?}", other.err()),
        }
        assert!(!f.workspace(&id).exists(), "nothing was created");
        assert!(!f.world.root.join("record").exists(), "nothing was started");
    }
    // With the last grant added every resource is reachable.
    f.grant_data("~/content:ro;~/cores:ro;~/saves;~/states");
    let id = unique("fp-each");
    let mut launched = f.launch(&id).expect("now provable");
    wait_finished(&mut launched);
}

#[test]
fn content_in_the_host_tmp_is_refused_even_when_the_app_has_host_access() {
    // Fake home elsewhere, so the world (under the host /tmp) is not "home".
    let home = tempfile::tempdir().unwrap();
    let mut f = FlatpakWorld::new("fp-tmp", FLATPAK_RUN);
    f.host = FlatpakHost {
        xdg_data_home: home.path().join(".local/share"),
        xdg_cache_home: home.path().join(".cache"),
        xdg_config_home: home.path().join(".config"),
        system_flatpak_root: home.path().join("system-flatpak"),
        home: home.path().to_path_buf(),
    };
    f.grant_data("host");
    let id = unique("fp-tmp");
    match f.launch(&id) {
        Err(RetroArchCheatLaunchError::Sandbox(RetroArchRootError::ResourceNotVisible {
            resource,
            ..
        })) => assert_eq!(resource, "game content"),
        other => panic!("{:?}", other.err()),
    }
    // The ROM was neither copied nor moved.
    assert!(f.world.request.selected_content_path.is_file());
    assert!(!f.workspace(&id).exists());
    assert!(!f.world.root.join("record").exists());
}

#[test]
fn unknown_sandboxes_and_unreadable_flatpak_permissions_fail_closed() {
    let unknown = FlatpakWorld::new("fp-unknown", "exec bwrap --dev-bind / / retroarch \"$@\"");
    let id = unique("fp-unknown");
    assert!(matches!(
        unknown.launch(&id),
        Err(RetroArchCheatLaunchError::Sandbox(
            RetroArchRootError::SandboxUnknown
        ))
    ));
    assert!(!unknown.world.root.join("record").exists());

    let no_metadata = FlatpakWorld::new("fp-nometa", FLATPAK_RUN);
    let id = unique("fp-nometa");
    assert!(matches!(
        no_metadata.launch(&id),
        Err(RetroArchCheatLaunchError::Sandbox(
            RetroArchRootError::FlatpakPermissionsUnavailable(_)
        ))
    ));
    assert!(!no_metadata.workspace(&id).exists());
}

#[test]
fn a_flatpak_launch_without_cheats_is_unchanged_and_needs_no_proof() {
    let f = FlatpakWorld::new("fp-plain", FLATPAK_RUN);
    // No Flatpak metadata at all: a plain launch never consults it.
    assert!(
        preflight_retroarch_cheat_launch(
            &f.world.request,
            &HostReadOnlyFilesystem,
            &f.world.environment
        )
        .is_err(),
        "production installation discovery refuses unresolved script wrappers"
    );
    let mut none = selection();
    none.selections.clear();
    let launched = launch_prepared_command(
        &f.world.request,
        f.prepared.clone(),
        &HostReadOnlyFilesystem,
        &f.world.environment,
        &none,
        &f.roots,
        "plain",
        Some(&f.host),
    )
    .unwrap();
    assert!(matches!(launched, RetroArchCheatLaunch::Plain(_)));
    assert!(!f.workspace("plain").exists(), "no workspace was created");
}

// ---- real Flatpak RetroArch (not part of the normal run) -------------------

/// A minimal, synthetic (not copyrighted) Mega Drive image: a valid vector
/// table and header over zero padding, enough for the core to start running.
fn synthetic_mega_drive_rom() -> Vec<u8> {
    let mut rom = vec![0_u8; 128 * 1024];
    rom[0..4].copy_from_slice(&0x00FF_0000_u32.to_be_bytes()); // initial SP
    rom[4..8].copy_from_slice(&0x0000_0200_u32.to_be_bytes()); // initial PC
    rom[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
    rom[0x120..0x130].copy_from_slice(b"EMUWIZ TEST ROM ");
    rom[0x200..0x204].copy_from_slice(&[0x60, 0xFE, 0x4E, 0x71]); // bra.s self
    rom
}

/// `REAL_RETROARCH_CORE=<core.so> REAL_RETROARCH_OUT=<dir>
/// REAL_RETROARCH_FIXTURE_BASE=<dir under $HOME> [REAL_RETROARCH_USER_CFG=<retroarch.cfg>]
/// xvfb-run -a cargo test ... -- --ignored real_flatpak`.
///
/// The production entry point launches the *real* Flatpak RetroArch (a wrapper
/// the classifier sees as `flatpak run`; it only swaps the stub core for the
/// real one and adds logging). Resource visibility is proven against the real
/// installed app's permissions and the real EmuWiz data root; no `TMPDIR`.
#[test]
#[ignore]
fn real_flatpak_retroarch_cheat_launch_end_to_end() {
    use sha2::{Digest, Sha256};
    let core = std::env::var("REAL_RETROARCH_CORE").expect("REAL_RETROARCH_CORE");
    let out = PathBuf::from(std::env::var("REAL_RETROARCH_OUT").expect("REAL_RETROARCH_OUT"));
    let base = PathBuf::from(
        std::env::var("REAL_RETROARCH_FIXTURE_BASE").expect("REAL_RETROARCH_FIXTURE_BASE"),
    );
    fs::create_dir_all(&out).unwrap();
    fs::create_dir_all(&base).unwrap();
    let hash = |path: &std::path::Path| -> String {
        Sha256::digest(fs::read(path).unwrap_or_default())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let user_cfg = std::env::var_os("REAL_RETROARCH_USER_CFG").map(PathBuf::from);
    let user_before = user_cfg.as_deref().map(hash);

    let world = World::new_in(&base, "real-fp", true, &synthetic_mega_drive_rom());
    let log = out.join("retroarch.log");
    let script = world.root.join("bin/retroarch");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n# flatpak run org.libretro.RetroArch\n\
             prev=\"\"\nfor a in \"$@\"; do shift\n  if [ \"$prev\" = \"-L\" ]; then set -- \"$@\" '{core}'; else set -- \"$@\" \"$a\"; fi\n  prev=\"$a\"\ndone\n\
             printf '%s\\n' \"$@\" > '{argv}'\n\
             exec timeout 20 flatpak run org.libretro.RetroArch --verbose --log-file '{log}' \"$@\"\n",
            argv = out.join("argv").display(),
            log = log.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

    let content_before = fs::read(&world.request.selected_content_path).unwrap();
    let fixture_cfg_before = fs::read(world.real_config()).unwrap();
    let id = unique("real-fp");
    let mut launched = preflight_and_launch_retroarch_with_cheats(
        &world.request,
        &HostReadOnlyFilesystem,
        &world.environment,
        &selection(),
        &id,
    )
    .expect("the production entry point launches the real Flatpak RetroArch");
    let RetroArchCheatLaunch::WithCheats { session, .. } = &mut launched else {
        panic!("a cheat session")
    };
    let workspace_root = session.receipt().workspace_root.clone().unwrap();
    fs::write(out.join("workspace"), workspace_root.display().to_string()).unwrap();
    let cheat_files: Vec<_> = walk(&workspace_root)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "cht"))
        .collect();
    fs::write(
        out.join("cheat-files"),
        cheat_files
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    assert_eq!(cheat_files.len(), 1, "one selected-only cheat file");
    let deadline = Instant::now() + Duration::from_secs(60);
    while !session.is_finished() {
        session.poll();
        assert!(Instant::now() < deadline, "RetroArch never finished");
        std::thread::sleep(Duration::from_millis(100));
    }
    let receipt = session.receipt().clone();
    fs::write(
        out.join("receipt.json"),
        serde_json::to_string_pretty(&receipt).unwrap(),
    )
    .unwrap();

    let text = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        !text.contains("Config not found"),
        "config invisible:\n{text}"
    );
    assert!(
        !text.contains("Could not read content file"),
        "content invisible:\n{text}"
    );
    assert!(
        !text.contains("\"savefile_directory\" is not a directory")
            && !text.contains("\"savestate_directory\" is not a directory"),
        "save/state directories invisible:\n{text}"
    );
    assert!(
        text.contains("Loading content file"),
        "RetroArch never reached the content:\n{text}"
    );
    // L6: RetroArch's own log says it loaded the generated cheat file.
    let loaded = format!(
        "Load game-specific cheatfile: \"{}\"",
        cheat_files[0].display()
    );
    assert!(
        text.contains(&loaded) && text.contains("[Cheats] Applying cheat changes"),
        "RetroArch did not load the generated cheat file:\n{text}"
    );
    assert_eq!(
        fs::read(&world.request.selected_content_path).unwrap(),
        content_before
    );
    assert_eq!(fs::read(world.real_config()).unwrap(), fixture_cfg_before);
    if let (Some(path), Some(before)) = (user_cfg.as_deref(), user_before) {
        assert_eq!(hash(path), before, "the user's retroarch.cfg changed");
    }
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed, "{receipt:?}");
    assert!(!workspace_root.exists(), "the workspace is removed");
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
    }
    out
}

// ---- Hand-off truthfulness ------------------------------------------------

/// A genuine ELF whose dynamic interpreter is deliberately nonexistent, so
/// exec fails with ENOENT rather than execvp's ENOEXEC shell fallback.
fn make_unstartable(world: &World) {
    crate::verified_game_fixture::compile_unstartable_native_test_executable(
        &world.root.join("bin/retroarch"),
    )
    .unwrap();
}

#[test]
fn a_retroarch_that_cannot_be_started_is_not_reported_as_launched_with_cheats() {
    let world = World::new("nostart", true);
    make_unstartable(&world);
    let id = unique("nostart");
    match launch(&world, &selection(), &id) {
        Ok(RetroArchCheatLaunch::WithCheats { .. }) => {
            panic!("REPRODUCED: a failed spawn was reported as a cheat launch")
        }
        Ok(RetroArchCheatLaunch::Plain(_)) => panic!("cheats were selected"),
        Err(RetroArchCheatLaunchError::HandoffFailed { failure, receipt }) => {
            assert!(
                matches!(failure, RetroArchHandoffFailure::SpawnFailed { .. }),
                "{failure:?}"
            );
            assert!(matches!(
                receipt.handoff,
                HandoffOutcome::SpawnFailed { .. }
            ));
            assert!(receipt.process.is_none(), "no process was started");
            assert_eq!(receipt.runtime_effect, RuntimeEffect::Unknown);
        }
        Err(other) => panic!("unexpected error: {other:?}"),
    }
    assert!(
        !workspace(&id).exists(),
        "the prepared workspace is cleaned up"
    );
    // The user's own files are untouched.
    assert!(world.real_config().exists());
}

#[test]
fn a_successful_handoff_says_only_that_cheats_were_prepared_not_that_they_work() {
    let world = World::new("handoff", true);
    let id = unique("handoff");
    let mut launched = launch(&world, &selection(), &id).unwrap();
    {
        let RetroArchCheatLaunch::WithCheats {
            session,
            activation,
            ..
        } = &launched
        else {
            panic!("cheats were selected");
        };
        assert!(matches!(
            session.receipt().handoff,
            HandoffOutcome::PassedToEmulator
        ));
        assert!(session.receipt().process.is_some());
        assert_eq!(
            *activation,
            RetroArchCheatActivation::PreparedActivationNotVerified
        );
        assert!(activation.label().contains("not verified"));
    }
    wait_finished(&mut launched);
    assert!(!workspace(&id).exists());
}

#[test]
fn a_core_other_than_the_confirmed_one_refuses_the_cheat_launch_before_anything_is_created() {
    let world = World::new("othercore", true);
    let id = unique("othercore");
    let mut cheats = selection();
    cheats.expected_core = Some(world.root.join("cores/some_other_libretro.so"));
    match launch(&world, &cheats, &id) {
        Err(RetroArchCheatLaunchError::Facts(why)) => {
            assert!(
                why.contains("not the one whose name was confirmed"),
                "{why}"
            );
        }
        Err(other) => panic!("unexpected error: {other:?}"),
        Ok(_) => panic!("a different core must not launch with cheats"),
    }
    assert!(!workspace(&id).exists(), "nothing is created");
    assert!(
        !world.root.join("record/args.txt").exists(),
        "RetroArch must not start"
    );
    // The right core is accepted.
    let mut cheats = selection();
    cheats.expected_core = Some(world.root.join("cores/genesis_plus_gx_libretro.so"));
    let id = unique("rightcore");
    let mut launched = launch(&world, &cheats, &id).expect("the confirmed core launches");
    wait_finished(&mut launched);
}

// ---- Settings inheritance never silently falls back to defaults ------------

fn assert_refused_before_anything_starts(world: &World, id: &str) {
    match launch(world, &selection(), id) {
        Err(_) => {}
        Ok(_) => panic!("a cheat launch must not start without the user's settings"),
    }
    assert!(!workspace(id).exists(), "nothing is created");
    assert!(
        !world.root.join("record/args.txt").exists(),
        "RetroArch must not start"
    );
}

#[test]
fn a_symlinked_settings_file_refuses_the_cheat_launch_before_anything_is_created() {
    let world = World::new("linkcfg", true);
    let real = world.real_config();
    let target = world.root.join("dotfiles/retroarch.cfg");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::rename(&real, &target).unwrap();
    std::os::unix::fs::symlink(&target, &real).unwrap();
    assert_refused_before_anything_starts(&world, &unique("linkcfg"));
}

#[test]
fn an_oversize_or_non_text_settings_file_refuses_the_cheat_launch() {
    let world = World::new("badcfg", true);
    let real = world.real_config();
    let original = fs::read(&real).unwrap();
    let mut huge = original.clone();
    huge.extend(std::iter::repeat_n(
        b'#',
        (MAX_SEED_CONFIG_BYTES as usize) + 10,
    ));
    fs::write(&real, &huge).unwrap();
    assert_refused_before_anything_starts(&world, &unique("hugecfg"));
    let mut binary = original;
    binary.extend_from_slice(&[0xff, 0xfe, b'\n']);
    fs::write(&real, &binary).unwrap();
    assert_refused_before_anything_starts(&world, &unique("binarycfg"));
}

#[test]
fn every_unusable_settings_file_is_reported_as_unusable_never_as_absent() {
    let world = World::new("seedkinds", true);
    let real = world.real_config();
    let (text, outcome) = read_seed_config(&real);
    assert!(text.is_some() && matches!(outcome, SeedOutcome::Seeded { .. }));
    // Swapped for a link after validation: not followed, not seeded.
    let other = world.root.join("other.cfg");
    fs::write(&other, "video_driver = \"gl\"\n").unwrap();
    fs::remove_file(&real).unwrap();
    std::os::unix::fs::symlink(&other, &real).unwrap();
    assert!(matches!(
        read_seed_config(&real),
        (None, SeedOutcome::Unusable { .. })
    ));
    // Swapped for a pipe: refused promptly rather than waited on.
    fs::remove_file(&real).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&real)
            .status()
            .unwrap()
            .success()
    );
    let started = std::time::Instant::now();
    assert!(matches!(
        read_seed_config(&real),
        (None, SeedOutcome::Unusable { .. })
    ));
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    // A genuinely absent file is the only "no settings" case.
    fs::remove_file(&real).unwrap();
    assert!(matches!(
        read_seed_config(&real),
        (None, SeedOutcome::NoRealConfig)
    ));
}

#[test]
fn a_settings_file_that_vanishes_before_the_launch_refuses_instead_of_using_defaults() {
    let world = World::new("vanished", true);
    fs::remove_file(world.real_config()).unwrap();
    assert_refused_before_anything_starts(&world, &unique("vanished"));
}

#[test]
fn snapshot_trainer_mode_refuses_a_script_frontend_before_materialising() {
    let world = World::new("snapshot-wrapper", true);
    let mut cheats = selection();
    cheats.start_from_snapshot = true;
    let command = preflight_retroarch_cheat_launch(
        &world.request,
        &HostReadOnlyFilesystem,
        &world.environment,
    )
    .unwrap();
    // Current preflight rejects scripts itself. Replace the native fixture
    // after preflight to retain coverage of the trainer's final wrapper gate.
    fs::write(&command.executable, b"#!/bin/sh\nexit 0\n").unwrap();
    let id = unique("snapshot-wrapper");
    let result = launch_prepared_command(
        &world.request,
        command,
        &HostReadOnlyFilesystem,
        &world.environment,
        &cheats,
        &CheatRuntimeRoots::default(),
        &id,
        None,
    );
    assert!(
        matches!(result, Err(RetroArchCheatLaunchError::Facts(ref why)) if why.contains("wrapper script"))
    );
    assert!(!planned_workspace(&id).exists());
    assert!(!world.root.join("record").exists());
}

#[test]
fn snapshot_trainer_mode_overrides_auto_state_loading_only_in_scratch() {
    let world = World::new("snapshot-start", true);
    let mut original = fs::read_to_string(world.real_config()).unwrap();
    original.push_str("savestate_auto_load = \"true\"\n");
    fs::write(world.real_config(), &original).unwrap();
    let mut cheats = selection();
    cheats.start_from_snapshot = true;
    let mut command = preflight_retroarch_cheat_launch(
        &world.request,
        &HostReadOnlyFilesystem,
        &world.environment,
    )
    .unwrap();
    // A harmless real ELF process replaces the fake shell emulator, so the
    // native-frontend gate and full planner/seeding/runtime path are exercised.
    command.executable = fs::canonicalize("/usr/bin/true").unwrap();
    let id = unique("snapshot-start");
    let roots = CheatRuntimeRoots::default();
    world.own_folder_list(planned_workspace(&id));
    let mut launched = launch_prepared_command(
        &world.request,
        command,
        &HostReadOnlyFilesystem,
        &world.environment,
        &cheats,
        &roots,
        &id,
        None,
    )
    .unwrap();
    let receipt = receipt_of(&launched).unwrap();
    let config = receipt
        .workspace_root
        .as_ref()
        .unwrap()
        .join("retroarch/profile/retroarch.cfg");
    let generated = fs::read_to_string(config).unwrap();
    assert!(generated.contains("savestate_auto_load = \"false\""));
    assert!(!generated.contains("savestate_auto_load = \"true\""));
    assert_eq!(fs::read_to_string(world.real_config()).unwrap(), original);
    wait_finished(&mut launched);
}

/// The launch roots the runtime accepts (a launch outside them is refused),
/// and a guard that removes this test's own launch folder at the end, also
/// when an assertion fails. The id is unique to the test.
fn own_roots(_world: &World) -> CheatRuntimeRoots {
    CheatRuntimeRoots::default()
}

struct RemoveLaunch(PathBuf);

impl Drop for RemoveLaunch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Starts a launch whose process (`/usr/bin/true`) ends at once; the test
/// then plays the game by editing files before polling the session.
fn quick_launch(world: &World, id: &str, roots: &CheatRuntimeRoots) -> RetroArchCheatLaunch {
    let mut command = preflight_retroarch_cheat_launch(
        &world.request,
        &HostReadOnlyFilesystem,
        &world.environment,
    )
    .unwrap();
    command.executable = fs::canonicalize("/usr/bin/true").unwrap();
    world.own_folder_list(roots.approved_root.join(workspace_name(id)));
    launch_prepared_command(
        &world.request,
        command,
        &HostReadOnlyFilesystem,
        &world.environment,
        &selection(),
        roots,
        id,
        None,
    )
    .unwrap()
}

fn launch_copy(roots: &CheatRuntimeRoots, id: &str) -> PathBuf {
    roots
        .approved_root
        .join(workspace_name(id))
        .join("retroarch/profile/retroarch.cfg")
}

/// The real start path: a successful start leaves the settings part of the
/// journal waiting (a restart of EmuWiz during play recovers from it), and
/// the ordinary end saves a setting changed during play, after the launch's
/// own comparison, with no violation reported and nothing left behind.
#[test]
fn a_successful_start_keeps_the_settings_journal_and_the_end_saves_and_leaves_nothing() {
    let world = World::new("journal-kept", true);
    let id = unique("journal-kept");
    let roots = own_roots(&world);
    let _gone = RemoveLaunch(roots.approved_root.join(workspace_name(&id)));
    let mut launched = quick_launch(&world, &id, &roots);
    let root = roots.approved_root.join(workspace_name(&id));
    let marker = crate::launch::cheat_runtime::read_journal(&roots.approved_root, &root).unwrap();
    assert!(
        marker
            .settings_waiting
            .as_ref()
            .is_some_and(|part| part.waiting()),
        "the journal must still hold the settings after a successful start"
    );
    // RetroArch saves a changed setting in the launch's copy on exit.
    let copy = launch_copy(&roots, &id);
    let text = fs::read_to_string(&copy).unwrap();
    assert!(text.contains("video_driver = \"vulkan\""));
    fs::write(
        &copy,
        text.replace("video_driver = \"vulkan\"", "video_driver = \"gl\""),
    )
    .unwrap();
    wait_finished(&mut launched);
    assert!(
        fs::read_to_string(world.real_config())
            .unwrap()
            .contains("video_driver = \"gl\""),
        "the setting changed during play is saved: {:?}",
        receipt_of(&launched).unwrap().notes
    );
    assert!(!root.exists(), "nothing is left behind");
    let receipt = receipt_of(&launched).unwrap();
    assert!(receipt.errors.is_empty(), "{:?}", receipt.errors);
    assert!(
        receipt.state_checks.iter().all(|check| !matches!(
            check.outcome,
            crate::launch::cheat_runtime::StateCheckOutcome::Violation { .. }
        )),
        "{:?}",
        receipt.state_checks
    );
}

/// The opposite: somebody else changes retroarch.cfg during play; that is
/// still reported by the launch's own comparison.
#[test]
fn a_change_by_someone_else_to_retroarch_cfg_during_play_is_still_reported() {
    let world = World::new("someone-else", true);
    let id = unique("someone-else");
    let roots = own_roots(&world);
    let _gone = RemoveLaunch(roots.approved_root.join(workspace_name(&id)));
    let mut launched = quick_launch(&world, &id, &roots);
    let mut text = fs::read_to_string(world.real_config()).unwrap();
    text.push_str("video_vsync = \"true\"\n");
    fs::write(world.real_config(), text).unwrap();
    wait_finished(&mut launched);
    let receipt = receipt_of(&launched).unwrap();
    assert!(
        !receipt.errors.is_empty(),
        "a change made by someone else to the player's file must be reported"
    );
}

/// Removes the pretend-open entry even when an assertion fails.
struct PretendOpen(PathBuf);

impl PretendOpen {
    fn new(real: PathBuf) -> Self {
        crate::cheat_finder::running_guard::PRETEND_OPEN
            .lock()
            .unwrap()
            .push(real.clone());
        Self(real)
    }
}

impl Drop for PretendOpen {
    fn drop(&mut self) {
        if let Ok(mut open) = crate::cheat_finder::running_guard::PRETEND_OPEN.lock() {
            open.retain(|path| path != &self.0);
        }
    }
}

/// Gives questions about `path` a process list of their own, with no
/// RetroArch in it, until dropped.
struct OwnProcessList {
    path: PathBuf,
    list: PathBuf,
}

impl OwnProcessList {
    fn new(world: &World, name: &str, path: PathBuf) -> Self {
        let list = world.root.join(name);
        let process = list.join("900100");
        fs::create_dir_all(process.join("fd")).unwrap();
        fs::write(process.join("comm"), "bash").unwrap();
        fs::write(process.join("cmdline"), "/bin/bash\0").unwrap();
        fs::write(process.join("cgroup"), "0::/user.slice\n").unwrap();
        crate::cheat_finder::running_guard::TEST_PROCESS_LISTS
            .lock()
            .unwrap()
            .push((path.clone(), list.clone()));
        Self { path, list }
    }
}

impl Drop for OwnProcessList {
    fn drop(&mut self) {
        if let Ok(mut lists) = crate::cheat_finder::running_guard::TEST_PROCESS_LISTS.lock() {
            lists.retain(|(path, _)| path != &self.path);
        }
    }
}

/// Another check reads the process list as the game ends. One that goes on
/// leaves the settings waiting and the folder kept; one that ends in time
/// changes nothing for the player.
#[test]
fn another_check_as_the_game_ends_delays_saving_the_settings_but_does_not_prevent_it() {
    use crate::memory_card_inventory::restore_guard::scan_in_progress;
    for goes_on in [true, false] {
        let world = World::new(if goes_on { "busy-on" } else { "busy-ends" }, true);
        let id = unique("busy");
        let _gone = RemoveLaunch(workspace(&id));
        let _folder = OwnProcessList::new(&world, "for-folder", workspace(&id));
        let mut other = Some(scan_in_progress(
            &world.settings_list.as_ref().unwrap().list,
        ));
        let mut launched = launch(&world, &selection(), &id).unwrap();
        // A setting changed during play: without one there is nothing to save.
        let copy = workspace(&id).join("retroarch/profile/retroarch.cfg");
        let text = fs::read_to_string(&copy).unwrap();
        fs::write(&copy, text.replace("\"vulkan\"", "\"gl\"")).unwrap();
        let ends = if goes_on {
            None
        } else {
            let other = other.take();
            Some(std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(1));
                drop(other);
            }))
        };
        wait_finished(&mut launched);
        let cleanup = receipt_of(&launched).unwrap().cleanup.clone();
        if goes_on {
            let CleanupOutcome::Failed { detail } = cleanup else {
                panic!("the folder has to stay: {cleanup:?}")
            };
            assert!(
                detail.contains(crate::launch::cheat_runtime::SETTINGS_WAIT),
                "{detail}"
            );
            assert!(workspace(&id).exists());
        } else {
            assert_eq!(cleanup, CleanupOutcome::Completed);
            assert!(!workspace(&id).exists());
        }
        let real = fs::read_to_string(world.real_config()).unwrap();
        assert_eq!(real.contains("video_driver = \"gl\""), !goes_on, "{real}");
        if let Some(ends) = ends {
            ends.join().unwrap();
        }
        drop(other);
    }
}

/// RetroArch had closed, and just before the settings are written it is
/// asked again. Open again, or not to be told: nothing is written either way,
/// the settings wait, and the player reads which of the two it was.
#[test]
fn a_check_without_an_answer_is_not_said_as_retroarch_open_again() {
    use crate::memory_card_inventory::restore_guard::scan_in_progress;
    for open_again in [true, false] {
        let world = World::new(if open_again { "again" } else { "no-answer" }, true);
        let id = unique("asked-again");
        let roots = own_roots(&world);
        let root = roots.approved_root.join(workspace_name(&id));
        let _gone = RemoveLaunch(root.clone());
        let before = fs::read_to_string(world.real_config()).unwrap();
        // Another save of the same settings goes on, so the write waits.
        let data = crate::app_dirs::data_dir().unwrap();
        let writing = settings_writeback::lock_settings_file(&data, &world.real_config()).unwrap();
        let mut launched = quick_launch(&world, &id, &roots);
        let list = world.folder_lists.borrow().last().unwrap().list.clone();
        let copy = launch_copy(&roots, &id);
        let text = fs::read_to_string(&copy).unwrap();
        fs::write(&copy, text.replace("\"vulkan\"", "\"gl\"")).unwrap();
        {
            let RetroArchCheatLaunch::WithCheats { session, .. } = &mut launched else {
                panic!("no session")
            };
            // The launch's comparisons are made once it is proven closed.
            let deadline = Instant::now() + Duration::from_secs(20);
            while session.receipt().state_checks.is_empty() {
                session.poll();
                assert!(Instant::now() < deadline, "the end was never reached");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let other = if open_again {
            let process = list.join("900200");
            fs::create_dir_all(process.join("fd")).unwrap();
            fs::write(process.join("comm"), "retroarch").unwrap();
            fs::write(process.join("cgroup"), "0::/user.slice\n").unwrap();
            let line = format!("/usr/bin/retroarch\0--config\0{}\0", copy.display());
            fs::write(process.join("cmdline"), line).unwrap();
            None
        } else {
            Some(scan_in_progress(&list))
        };
        drop(writing);
        wait_finished(&mut launched);
        let notes = receipt_of(&launched).unwrap().notes.join("\n");
        assert_eq!(notes.contains("open again"), open_again, "{notes}");
        assert_eq!(notes.contains("could not check"), !open_again, "{notes}");
        assert_eq!(fs::read_to_string(world.real_config()).unwrap(), before);
        assert!(copy.exists(), "the settings are kept");
        let marker =
            crate::launch::cheat_runtime::read_journal(&roots.approved_root, &root).unwrap();
        assert!(marker.settings_waiting.is_some_and(|part| part.waiting()));
        drop(other);
    }
}

/// While another check goes on, a launch is not taken for ended; it ends
/// once that check has.
#[test]
fn a_launch_does_not_end_while_another_check_reads_the_process_list() {
    use crate::memory_card_inventory::restore_guard::scan_in_progress;
    let world = World::new("busy-end", true);
    let id = unique("busy-end");
    let _gone = RemoveLaunch(workspace(&id));
    let folder = OwnProcessList::new(&world, "for-folder", workspace(&id));
    let other = scan_in_progress(&folder.list);
    let mut launched = launch(&world, &selection(), &id).unwrap();
    let RetroArchCheatLaunch::WithCheats { session, .. } = &mut launched else {
        panic!("no session")
    };
    let until = Instant::now() + Duration::from_secs(4);
    while Instant::now() < until {
        session.poll();
        assert!(!session.is_finished(), "nothing said it had closed");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(workspace(&id).exists());
    drop(other);
    wait_finished(&mut launched);
    assert_eq!(
        receipt_of(&launched).unwrap().cleanup,
        CleanupOutcome::Completed
    );
}

/// The player's own RetroArch is open when the game ends and a setting was
/// changed: nothing is written, the launch folder and the copy stay, the
/// settings part waits.
#[test]
fn the_players_own_retroarch_open_at_the_end_keeps_the_folder_and_the_settings() {
    own_retroarch_open_at_the_end_waits(|copy| {
        let text = fs::read_to_string(copy).unwrap();
        fs::write(copy, text.replace("\"vulkan\"", "\"gl\"")).unwrap();
    });
}

/// The same when it cannot be read whether a setting was changed: a link is
/// not followed, even to the very same settings.
#[test]
fn settings_that_cannot_be_read_at_the_end_still_wait_while_retroarch_is_open() {
    own_retroarch_open_at_the_end_waits(|copy| {
        let same = copy.with_extension("elsewhere");
        fs::rename(copy, &same).unwrap();
        std::os::unix::fs::symlink(&same, copy).unwrap();
    });
}

/// Writes a launch's copy the way RetroArch does when it closes: every
/// setting anew, in another order, one it adds with nothing in it, a folder
/// under home as `~/`. A setting with no value is nothing to save.
fn write_anew(copy: &Path, video_driver: &str) {
    write_anew_adding(copy, video_driver, "");
}

/// [`write_anew`], with the setting RetroArch adds holding `added`: with a
/// value it is a setting the player's file lacks, which is saved.
fn write_anew_adding(copy: &Path, video_driver: &str, added: &str) {
    let home = std::env::var("HOME").unwrap();
    let text = fs::read_to_string(copy).unwrap();
    let at_launch = format!("screenshot_directory = \"{home}/shots\"");
    assert!(text.contains(&at_launch), "{text}");
    let mut lines: Vec<String> = text
        .replace(&at_launch, "screenshot_directory = \"~/shots\"")
        .replace("\"vulkan\"", &format!("\"{video_driver}\""))
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(str::to_string)
        .collect();
    lines.push(format!("a_setting_retroarch_adds = \"{added}\""));
    lines.sort();
    fs::write(copy, lines.join("\n") + "\n").unwrap();
}

/// A folder under home in the player's settings, spelled out.
fn with_a_folder_under_home(world: &World) {
    let home = std::env::var("HOME").unwrap();
    let mut text = fs::read_to_string(world.real_config()).unwrap();
    text.push_str(&format!("screenshot_directory = \"{home}/shots\"\n"));
    fs::write(world.real_config(), text).unwrap();
}

/// One really changed setting among the ones written anew still waits.
#[test]
fn one_changed_setting_among_those_written_anew_still_waits() {
    own_retroarch_open_at_the_end_waits(|copy| write_anew(copy, "gl"));
}

/// Without a changed setting there is nothing to save: the player's own open
/// RetroArch does not hold up the end, and is not said to.
#[test]
fn no_changed_setting_ends_the_launch_although_the_players_own_retroarch_is_open() {
    own_retroarch_open_at_the_end_does_not_matter(|_| {});
}

/// The same rewrite with one more setting that HAS a value, which the
/// player's file lacks: that is something to save, so with the player's own
/// RetroArch open it waits (and is saved after it closes, see
/// `settings_from_play_are_saved_at_the_next_start_once_retroarch_has_closed`
/// and `a_setting_missing_from_a_short_file_is_added_at_the_end`).
#[test]
fn a_setting_retroarch_adds_with_a_value_waits_while_the_players_own_retroarch_is_open() {
    own_retroarch_open_at_the_end_waits(|copy| write_anew_adding(copy, "vulkan", "1"));
}

/// The same when RetroArch wrote its settings anew as it closed.
#[test]
fn settings_written_anew_without_a_change_end_the_launch_too() {
    own_retroarch_open_at_the_end_does_not_matter(|copy| write_anew(copy, "vulkan"));
}

/// Plays with the player's own RetroArch open, `play` done to the launch's
/// copy of the settings, and expects a finished launch.
fn own_retroarch_open_at_the_end_does_not_matter(play: impl FnOnce(&Path)) {
    let world = World::new("own-open-same", true);
    with_a_folder_under_home(&world);
    let id = unique("own-open-same");
    let roots = own_roots(&world);
    let root = roots.approved_root.join(workspace_name(&id));
    let _gone = RemoveLaunch(root.clone());
    let real = world.real_config();
    let _open = PretendOpen::new(real.clone());
    let before = fs::read(&real).unwrap();
    let written = fs::metadata(&real).unwrap().modified().unwrap();
    let mut launched = quick_launch(&world, &id, &roots);
    play(&launch_copy(&roots, &id));
    wait_finished(&mut launched);
    let receipt = receipt_of(&launched).unwrap();
    let notes = receipt.notes.join("\n");
    assert_eq!(receipt.cleanup, CleanupOutcome::Completed, "{notes}");
    assert!(
        notes.contains("No RetroArch settings were changed"),
        "{notes}"
    );
    assert!(!notes.contains("not saved"), "{notes}");
    assert!(!root.exists(), "the launch folder is gone");
    assert_eq!(fs::read(&real).unwrap(), before);
    assert_eq!(fs::metadata(&real).unwrap().modified().unwrap(), written);
}

/// Plays with the player's own RetroArch open, `play` done to the launch's
/// copy of the settings, and expects everything to wait.
fn own_retroarch_open_at_the_end_waits(play: impl FnOnce(&Path)) {
    let world = World::new("own-open", true);
    with_a_folder_under_home(&world);
    let id = unique("own-open");
    let roots = own_roots(&world);
    let _gone = RemoveLaunch(roots.approved_root.join(workspace_name(&id)));
    let real = world.real_config();
    let _open = PretendOpen::new(real.clone());
    let before = fs::read_to_string(&real).unwrap();
    let mut launched = quick_launch(&world, &id, &roots);
    play(&launch_copy(&roots, &id));
    let RetroArchCheatLaunch::WithCheats { session, .. } = &mut launched else {
        panic!("no session")
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !session
        .receipt()
        .notes
        .iter()
        .any(|n| n.contains("not saved yet"))
    {
        session.poll();
        assert!(Instant::now() < deadline, "the end was never reached");
        std::thread::sleep(Duration::from_millis(20));
    }
    let root = roots.approved_root.join(workspace_name(&id));
    assert!(root.exists(), "the launch folder stays");
    assert!(launch_copy(&roots, &id).exists());
    assert_eq!(fs::read_to_string(&real).unwrap(), before);
    let marker = crate::launch::cheat_runtime::read_journal(&roots.approved_root, &root).unwrap();
    assert!(marker.settings_waiting.is_some_and(|part| part.waiting()));
}

#[test]
fn a_different_frontend_than_the_verified_one_refuses_before_materialising() {
    let world = World::new("frontend-path", true);
    let mut cheats = selection();
    cheats.expected_executable = Some(world.root.join("different-retroarch"));
    let id = unique("frontend-path");
    let result = launch(&world, &cheats, &id);
    assert!(
        matches!(result, Err(RetroArchCheatLaunchError::Facts(ref why)) if why.contains("executable changed"))
    );
    assert!(!workspace(&id).exists());
    assert!(!world.root.join("record").exists());
}

#[test]
fn a_zipped_cartridge_with_cheats_is_refused_before_anything_starts() {
    let mut world = World::new("zip-cheats", true);
    world.request.selected_content_path = world.root.join("content/game.zip");
    let id = unique("zip-cheats");
    let error = launch(&world, &selection(), &id).err().expect("refused");
    match error {
        RetroArchCheatLaunchError::Preflight(error) => {
            assert_eq!(
                error.kind,
                crate::launch::LaunchPreflightErrorKind::ContentRequiresMount
            );
            assert!(
                error.detail.contains("game inside an archive"),
                "{}",
                error.detail
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(!workspace(&id).exists());
    assert!(!world.root.join("record").exists());
}

#[test]
fn the_zipped_cartridge_cheat_guard_does_not_touch_other_zips_or_empty_selections() {
    let id = unique("zip-others");
    // An arcade-style ZIP with cheats is not refused by this guard.
    let mut world = World::new("zip-arcade", true);
    world.request.selected_content_path = world.root.join("content/game.zip");
    world.request.expected_platform_id = "Arcade".into();
    if let Err(RetroArchCheatLaunchError::Preflight(error)) = launch(&world, &selection(), &id) {
        assert!(
            !error.detail.contains("game inside an archive"),
            "{}",
            error.detail
        );
    }
    // A zipped cartridge with no cheats selected falls through to the ordinary
    // preflight, which has its own refusal.
    let mut world = World::new("zip-empty", true);
    world.request.selected_content_path = world.root.join("content/game.zip");
    let mut none = selection();
    none.selections.clear();
    if let Err(RetroArchCheatLaunchError::Preflight(error)) = launch(&world, &none, &id) {
        assert!(
            !error.detail.contains("game inside an archive"),
            "{}",
            error.detail
        );
    }
    assert!(!world.root.join("record").exists());
}

/// Stage B + CHRONOS #670: a Play with cheats run states the exact `--config`
/// it passes, its launch folder, the launched file's SHA-256 and the
/// pre-cheat snapshots, so the save observer can witness it. Anything it
/// cannot state leaves the run unwitnessed (never refused).
#[test]
fn a_cheat_run_attests_its_own_config_folder_game_and_pre_cheat_snapshots() {
    let world = World::new("attest", true);
    let root = world.root.join("launch-root");
    let config = root.join("profile/retroarch.cfg");
    let content = &world.request.selected_content_path;
    let ids = vec!["pre-cheat-1".to_string()];
    let argv = |config: &std::path::Path| -> Vec<OsString> {
        vec![
            "--verbose".into(),
            "-L".into(),
            "core.so".into(),
            content.as_os_str().into(),
            "--config".into(),
            config.as_os_str().into(),
        ]
    };
    let attested =
        cheat_run_attestation(&argv(&config), &root, content, &ids, &CheatsUsed::new(true))
            .unwrap();
    assert_eq!(attested.composed_config, config);
    assert_eq!(attested.launch_root, root);
    assert_eq!(attested.pre_cheat_snapshots, ids);
    assert_eq!(
        attested.game_sha256,
        crate::save_library::pre_cheat::game_key_of_content(content).unwrap()
    );
    // A config outside the launch folder, or none at all, is not attested.
    let outside = world.root.join("elsewhere/retroarch.cfg");
    assert!(
        cheat_run_attestation(
            &argv(&outside),
            &root,
            content,
            &ids,
            &CheatsUsed::new(true)
        )
        .is_err()
    );
    assert!(
        cheat_run_attestation(&argv(&root), &root, content, &ids, &CheatsUsed::new(true)).is_err()
    );
    let mut no_config = argv(&config);
    no_config.truncate(4);
    assert!(
        cheat_run_attestation(&no_config, &root, content, &ids, &CheatsUsed::new(true)).is_err()
    );
    // A game file that cannot be read is not attested either.
    let missing = world.root.join("content/missing.md");
    assert!(
        cheat_run_attestation(
            &argv(&config),
            &root,
            &missing,
            &ids,
            &CheatsUsed::new(true)
        )
        .is_err()
    );
}

/// Owner 2026-12-03: a cheat launch that cannot be witnessed still plays,
/// but says why its saves are not recorded as made with cheats.
#[test]
fn an_unwitnessed_cheat_launch_says_which_detail_was_missing() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("gone.gb");
    let config = root.path().join("cheats-1").join("retroarch.cfg");
    let ids = vec!["pre-cheat-1".to_string()];
    let why = cheat_run_attestation(&[], root.path(), &missing, &ids, &CheatsUsed::new(true))
        .unwrap_err();
    assert_eq!(why, "the launch has no settings file of its own");
    let args = vec![
        std::ffi::OsString::from("--config"),
        config.into_os_string(),
    ];
    let why = cheat_run_attestation(&args, root.path(), &missing, &ids, &CheatsUsed::new(true))
        .unwrap_err();
    assert_eq!(why, "the game file's fingerprint could not be read");
    let crate::sram_provenance::CheatTracking::Failed(shown) =
        crate::sram_provenance::not_observed(true, &format!("{why}."))
    else {
        panic!("a launch that tracking applies to fails, it is never unsupported");
    };
    assert!(
        shown.starts_with(crate::sram_provenance::CHEAT_TRACKING_UNVERIFIED),
        "{shown}"
    );
    assert!(
        shown.ends_with("the game file's fingerprint could not be read."),
        "{shown}"
    );
}

#[test]
fn a_launch_with_cheats_shows_the_remembered_picture_style() {
    let mut settings = super::super::cheat_launch_plan::RetroArchCheatLaunchSettings {
        base_config_path: "/l/retroarch.cfg".into(),
        base_config_contents: "config_save_on_exit = \"true\"\n".into(),
        cheats_directory: "/l/cheats".into(),
        extra_arguments: Vec::new(),
    };
    let mut arguments: Vec<OsString> = vec!["-L".into(), "/c.so".into(), "/g.md".into()];
    add_style(
        std::path::Path::new("/shaders/nearest.slangp"),
        &mut settings,
        &mut arguments,
    );
    assert_eq!(arguments[3..], ["--set-shader", "/shaders/nearest.slangp"]);
    // The person's own shape gives way for this launch, and is not saved over:
    // a key of the launch's own is never written back.
    let (text, _) = compose_base_config(
        Some("aspect_ratio_index = \"0\"\nvideo_smooth = \"true\"\n"),
        &settings.base_config_contents,
    );
    assert!(!text.contains("aspect_ratio_index = \"0\""));
    assert!(text.contains("aspect_ratio_index = \"22\"") && text.contains("video_smooth"));
}

#[test]
fn hardcore_is_announced_only_when_achievements_are_on() {
    let on = "cheevos_enable = \"true\"\n";
    assert!(asks_for_hardcore(Some(on)));
    assert!(!asks_for_hardcore(Some(&format!(
        "{on}cheevos_hardcore_mode_enable = \"false\"\n"
    ))));
    assert!(!asks_for_hardcore(Some(
        "cheevos_hardcore_mode_enable = \"true\"\n"
    )));
    assert!(!asks_for_hardcore(None));
}
