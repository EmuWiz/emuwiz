//! An Xbox disc through the real launch-input builder up to the Launch
//! request, with stand-in programs for xemu (nothing here starts a real xemu,
//! and no real home folder is read: the builder is given the test's own).
use super::*;
use crate::launch_readiness_page::{
    GamerPlayAction, StandaloneLaunchRequest, TypedLaunchRequest, gamer_play_action,
};
use archivefs_core::emulator_install_choice::{get, set_in_memory_for_test};
use archivefs_core::patch_manager::{XemuOnce, XemuProfileDiscoveryRoots};
use std::os::unix::fs::PermissionsExt;

/// The saved choices and the Flatpak stand-in are process-wide: one test at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Fixture {
    _lock: std::sync::MutexGuard<'static, ()>,
    _directory: tempfile::TempDir,
    home: PathBuf,
    disc: PathBuf,
    evidence: selected_evidence_page::SelectedEvidenceState,
    readiness: EmulatorReadinessState,
}

fn stand_in(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

impl Fixture {
    /// An Xbox disc, one xemu settings folder and two stand-in programs
    /// (xemu-kvm and xemu); the Flatpak is not there.
    fn new() -> Self {
        let lock = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(None);
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path().join("home");
        let settings = home.join(".local/share/xemu/xemu");
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(settings.join("xemu.toml"), b"[sys]\n").unwrap();
        stand_in(&home.join("Applications/xemu-kvm"));
        stand_in(&home.join(".local/bin/xemu"));
        let (base, certificate) = (0x10000_u32, 0x200_usize);
        let mut xbe = vec![0_u8; certificate + 0x200];
        xbe[0..4].copy_from_slice(b"XBEH");
        xbe[0x104..0x108].copy_from_slice(&base.to_le_bytes());
        xbe[0x118..0x11C].copy_from_slice(&(base + certificate as u32).to_le_bytes());
        xbe[certificate + 8..certificate + 12].copy_from_slice(&0x4D53_0002_u32.to_le_bytes());
        let image =
            archivefs_core::xdvdfs_traversal::test_support::synthetic_single_root_file_image(
                "DEFAULT.XBE",
                &xbe,
            );
        let disc = directory.path().join("games/Test Game.iso");
        std::fs::create_dir_all(disc.parent().unwrap()).unwrap();
        std::fs::write(&disc, image).unwrap();
        let report =
            selected_evidence_page::gather_selected_evidence_fast(&disc, Some("Xbox")).unwrap();
        XEMU_TEST_ROOTS.with(|cell| {
            *cell.borrow_mut() = Some(XemuProfileDiscoveryRoots {
                xdg_config_home: home.join(".config"),
                xdg_data_home: home.join(".local/share"),
                home: home.clone(),
                explicit_configuration_roots: Vec::new(),
                portable_configuration_roots: Vec::new(),
                explicit_executables: Vec::new(),
                candidate_executables: Vec::new(),
                once: None,
                known_version_outputs: Default::default(),
                appimage_directory: None,
                path_override: Some(Vec::new()),
            });
        });
        Self {
            _lock: lock,
            _directory: directory,
            home,
            disc,
            evidence: selected_evidence_page::SelectedEvidenceState::Ready {
                generation: 1,
                report: Box::new(report),
                hasheous: selected_evidence_page::HasheousState::Idle,
            },
            readiness: EmulatorReadinessState::default(),
        }
    }

    fn input_now(&self) -> launch_readiness_page::LaunchReadinessInput {
        let hint = |_: &Path| Some("Xbox".to_string());
        ReadinessSources {
            readiness: &self.readiness,
            evidence: &self.evidence,
            focused: Some(&self.disc),
            cheat_workflow: &None,
            database_snapshot: None,
            database_generation: 0,
            freshness_for: &|_, _| archivefs_core::launch::EvidenceFreshness::Current,
            member_path: &|_| None,
            is_scummvm_folder: &|_| false,
            loose_ref: &|path| {
                Checked::Known(Some(archivefs_core::launch::LaunchContentRef {
                    kind: None,
                    container: Some(archivefs_core::launch::LaunchContainerKind::PlainFile),
                    resolved_path: Some(path.to_path_buf()),
                    requires_mount: false,
                    provenance: "a loose disc image of the test".to_string(),
                }))
            },
            is_arcade_set_directory: &|_| false,
            platform_hint: &hint,
            platform_source: &|_| None,
            verified_system: &|_| Checked::Known(None),
            verified_then_changed: &|_| Checked::Known(None),
            system_trial: &|_| None,
            remembered_system: &|_| None,
            system_unknown: &|_| false,
            firmware_use: crate::emulator_setup::firmware_answers::FirmwareUse::Fresh,
        }
        .build(None)
    }

    fn input_when_answered(&self) -> launch_readiness_page::LaunchReadinessInput {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            crate::emulator_setup::media_checks::poll(&egui::Context::default());
            let input = self.input_now();
            if !matches!(
                input,
                launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded
            ) {
                return input;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no answer for the disc"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// The card's words when the game is held, else None.
    fn held_words(&self) -> Option<String> {
        match gamer_play_action(&self.input_when_answered()) {
            GamerPlayAction::BlockedTyped(blocker) => Some(blocker.detail),
            GamerPlayAction::Launch(_) => None,
        }
    }

    /// The Flatpak xemu, there and able to start (its own settings folder, a
    /// stand-in launcher). Returns (settings profile id, launcher).
    fn add_flatpak(&self) -> (String, PathBuf) {
        let folder = self.home.join(".var/app/app.xemu.xemu/data/xemu/xemu");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("xemu.toml"), b"[sys]\n").unwrap();
        std::fs::create_dir_all(self.home.join(".local/share/flatpak/app/app.xemu.xemu")).unwrap();
        let launcher = self.home.join("bin/flatpak");
        stand_in(&launcher);
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(Some(launcher.clone()));
        (format!("xemu:{}", folder.display()), launcher)
    }

    fn native_profile(&self) -> String {
        format!(
            "xemu:{}",
            self.home.join(".local/share/xemu/xemu").display()
        )
    }

    fn save_system_choice(&mut self, profile: &str) {
        self.readiness.launch_choices.preferences = Ok(vec![
            archivefs_core::launch::launch_choice::LaunchPreference::system(
                "Xbox",
                &format!("standalone/xemu/{profile}"),
            ),
        ]);
    }

    /// The program and settings profile the card's Play would start with.
    fn started(&self) -> Option<(PathBuf, String)> {
        match gamer_play_action(&self.input_when_answered()) {
            GamerPlayAction::Launch(request) => match *request {
                TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Xemu(request, _)) => {
                    Some((request.expected_executable, request.profile_id))
                }
                _ => panic!("another emulator would start"),
            },
            GamerPlayAction::BlockedTyped(_) => None,
        }
    }

    fn started_program(&self) -> Option<PathBuf> {
        let input = self.input_when_answered();
        match gamer_play_action(&input) {
            GamerPlayAction::Launch(request) => match *request {
                TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Xemu(request, _)) => {
                    Some(request.expected_executable)
                }
                _ => panic!("another emulator would start"),
            },
            GamerPlayAction::BlockedTyped(_) => None,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        XEMU_TEST_ROOTS.with(|cell| *cell.borrow_mut() = None);
        set_in_memory_for_test("xemu", None);
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(None);
    }
}

/// The owner's setup: the older setting names xemu-kvm and another xemu and a
/// remembered setup (here one that is not there) stand beside it: xemu-kvm
/// starts. Play once starts the other one, nothing saved changes. A chosen
/// file that is missing holds the game: nothing starts, and no other xemu
/// takes its place.
#[test]
fn the_chosen_xemu_starts_play_once_starts_the_other_and_a_missing_one_holds() {
    use crate::emulator_setup_overrides::OverridableEmulator::Xemu;
    set_in_memory_for_test("xemu", None);
    let mut fixture = Fixture::new();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    let other = fixture.home.join(".local/bin/xemu");
    fixture
        .readiness
        .emulator_setup_overrides
        .set_executable_for_test(Xemu, kvm.clone());
    fixture.readiness.remembered_emulator_profiles =
        vec![archivefs_core::patch_manager::RememberedEmulatorProfile {
            adapter: "xemu".into(),
            profile_id: "xemu:flatpak".into(),
            root: fixture.home.join(".var/app/app.xemu.xemu"),
        }];
    // Chosen xemu-kvm, Flatpak remembered: xemu-kvm starts.
    assert_eq!(fixture.started_program().as_deref(), Some(kvm.as_path()));
    // Play once with the other one: exactly that one; the choice is unchanged.
    let before = format!("{:?}", get("xemu"));
    fixture.readiness.xemu_once = Some(XemuOnce::Program(other.clone()));
    assert_eq!(fixture.started_program().as_deref(), Some(other.as_path()));
    assert_eq!(before, format!("{:?}", get("xemu")));
    assert_eq!(
        fixture
            .readiness
            .emulator_setup_overrides
            .executable(Xemu)
            .map(Path::to_path_buf),
        Some(kvm.clone()),
        "the preference is unchanged"
    );
    fixture.readiness.xemu_once = None;
    // The chosen file is missing: held, nothing starts.
    std::fs::remove_file(&kvm).unwrap();
    assert_eq!(fixture.started_program(), None);
}

/// A chosen xemu that is gone, with two others there (xemu and the Flatpak):
/// held, nothing starts, the words say why and send to Emulator Setup.
#[test]
fn a_gone_chosen_xemu_holds_and_with_two_others_nothing_is_offered_as_a_button() {
    use crate::emulator_setup_overrides::OverridableEmulator::Xemu;
    set_in_memory_for_test("xemu", None);
    let mut fixture = Fixture::new();
    let flatpak_home = fixture.home.join(".var/app/app.xemu.xemu/data/xemu/xemu");
    std::fs::create_dir_all(&flatpak_home).unwrap();
    std::fs::write(flatpak_home.join("xemu.toml"), b"[sys]\n").unwrap();
    std::fs::create_dir_all(fixture.home.join(".local/share/flatpak/app/app.xemu.xemu")).unwrap();
    let launcher = fixture.home.join("bin/flatpak");
    stand_in(&launcher);
    archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(Some(launcher));
    fixture
        .readiness
        .emulator_setup_overrides
        .set_executable_for_test(Xemu, fixture.home.join("Gone/xemu-kvm"));
    assert_eq!(fixture.started_program(), None, "nothing starts");
    let words = fixture.held_words().expect("held");
    // The folder of the gone program is not there either: said as a drive
    // that is not available, with the way out.
    assert!(
        words.contains("can't be found") || words.contains("isn't available"),
        "{words}"
    );
    assert!(words.contains("More than one other xemu"), "{words}");
    assert!(
        crate::emulator_setup::chosen_copy::xemu_once_from(&words).is_none(),
        "two others: no single button, Emulator Setup decides: {words}"
    );
    archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(None);
}

/// Exactly one other xemu: the card's words offer it, and what they offer is
/// exactly the program the one-time start then uses.
#[test]
fn the_one_other_xemu_is_offered_by_name_and_that_is_what_starts() {
    use crate::emulator_setup_overrides::OverridableEmulator::Xemu;
    set_in_memory_for_test("xemu", None);
    let mut fixture = Fixture::new();
    let other = fixture.home.join(".local/bin/xemu");
    // Only one other xemu is there: the stand-in xemu-kvm is taken away.
    std::fs::remove_file(fixture.home.join("Applications/xemu-kvm")).unwrap();
    fixture
        .readiness
        .emulator_setup_overrides
        .set_executable_for_test(Xemu, fixture.home.join("Gone/xemu-kvm"));
    let words = fixture.held_words().expect("held");
    let (once, _label) = crate::emulator_setup::chosen_copy::xemu_once_from(&words)
        .unwrap_or_else(|| panic!("no one button in: {words}"));
    assert_eq!(once, XemuOnce::Program(other.clone()), "{words}");
    fixture.readiness.xemu_once = Some(once);
    assert_eq!(fixture.started_program().as_deref(), Some(other.as_path()));
}

/// (c) A choice saved for the Xbox system, the Flatpak, beside xemu-kvm:
/// the Flatpak starts, with its own settings.
#[test]
fn a_system_choice_starts_exactly_that_xemu() {
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let (flatpak_profile, launcher) = fixture.add_flatpak();
    fixture.save_system_choice(&flatpak_profile);
    let (program, profile) = fixture.started().expect("starts");
    assert_eq!(program, launcher);
    assert_eq!(profile, flatpak_profile);
}

/// (e) The owner's setup: xemu-kvm chosen (installation choice), the Flatpak
/// there and remembered from earlier. Play never starts the Flatpak by itself.
#[test]
fn a_chosen_native_xemu_is_never_replaced_by_the_remembered_flatpak() {
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let (flatpak_profile, _launcher) = fixture.add_flatpak();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    set_in_memory_for_test(
        "xemu",
        Some(archivefs_core::emulator_install_choice::Choice::Path { path: kvm.clone() }),
    );
    fixture.readiness.remembered_emulator_profiles =
        vec![archivefs_core::patch_manager::RememberedEmulatorProfile {
            adapter: "xemu".into(),
            profile_id: flatpak_profile,
            root: fixture.home.join(".var/app/app.xemu.xemu"),
        }];
    let (program, profile) = fixture.started().expect("starts");
    assert_eq!(program, kvm, "xemu-kvm, not the Flatpak");
    assert_eq!(profile, fixture.native_profile());
}

/// (d) Play once starts the other xemu and changes nothing that is saved:
/// the installation choice, the older program setting, the remembered setup
/// and the saved preferences stay as they were, and afterwards the chosen
/// copy is held again when it is gone.
#[test]
fn play_once_leaves_every_saved_setting_byte_for_byte() {
    use crate::emulator_setup_overrides::OverridableEmulator::Xemu;
    let mut fixture = Fixture::new();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    let other = fixture.home.join(".local/bin/xemu");
    set_in_memory_for_test(
        "xemu",
        Some(archivefs_core::emulator_install_choice::Choice::Path { path: kvm.clone() }),
    );
    fixture
        .readiness
        .emulator_setup_overrides
        .set_executable_for_test(Xemu, other.clone());
    fixture.readiness.remembered_emulator_profiles =
        vec![archivefs_core::patch_manager::RememberedEmulatorProfile {
            adapter: "xemu".into(),
            profile_id: fixture.native_profile(),
            root: fixture.home.join(".local/share/xemu"),
        }];
    // A saved preference for another system, which must also stay as it is.
    fixture.readiness.launch_choices.preferences = Ok(vec![
        archivefs_core::launch::launch_choice::LaunchPreference::system("GameCube", "standalone/x"),
    ]);
    let snapshot = |f: &Fixture| {
        format!(
            "{:?}|{:?}|{:?}|{:?}",
            get("xemu"),
            f.readiness.emulator_setup_overrides.executable(Xemu),
            f.readiness.remembered_emulator_profiles,
            f.readiness.launch_choices.preferences
        )
    };
    let before = snapshot(&fixture);
    fixture.readiness.xemu_once = Some(XemuOnce::Program(other.clone()));
    assert_eq!(fixture.started_program().as_deref(), Some(other.as_path()));
    assert_eq!(snapshot(&fixture), before, "nothing saved changed");
    fixture.readiness.xemu_once = None;
    assert_eq!(fixture.started_program().as_deref(), Some(kvm.as_path()));
    std::fs::remove_file(&kvm).unwrap();
    assert_eq!(fixture.started_program(), None, "held again");
    assert_eq!(snapshot(&fixture), before);
}

/// A saved Flatpak choice whose Flatpak is gone holds the game: xemu-kvm,
/// there and able to start, does not take its place.
#[test]
fn a_saved_flatpak_choice_that_is_gone_holds_and_kvm_does_not_start() {
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let gone = format!(
        "xemu:{}",
        fixture
            .home
            .join(".var/app/app.xemu.xemu/data/xemu/xemu")
            .display()
    );
    fixture.save_system_choice(&gone);
    assert_eq!(fixture.started(), None);
    assert!(fixture.held_words().is_some());
}

/// A file with no execute permission is not an xemu that can start: beside
/// the Flatpak, the Flatpak is the only one; and when that file is the one
/// the player chose, the game is held and the Flatpak does not start.
#[test]
fn a_program_that_cannot_run_is_not_an_xemu_beside_the_flatpak() {
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let (_profile, launcher) = fixture.add_flatpak();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    std::fs::set_permissions(&kvm, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        fixture.started().map(|(program, _)| program),
        Some(launcher)
    );
    set_in_memory_for_test(
        "xemu",
        Some(archivefs_core::emulator_install_choice::Choice::Path { path: kvm }),
    );
    assert_eq!(fixture.started(), None, "the chosen file cannot run: held");
}

/// (f) A .iso and a ZIP with the same saved choice take the same program and
/// settings; and a choice saved for the very game inside the ZIP is used once
/// it is unpacked (the game is known then), or the start holds with the
/// reason. Never silently the other program.
#[test]
fn an_iso_and_a_zip_follow_the_same_choice_and_a_games_own_choice_applies_after_unpacking() {
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let (flatpak_profile, launcher) = fixture.add_flatpak();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    fixture.save_system_choice(&flatpak_profile);
    let (iso_program, iso_profile) = fixture.started().expect("iso starts");
    let launch_readiness_page::disc_zip::DiscZipRoots::Xbox(roots, remembered, choices) =
        disc_zip_roots(&fixture.readiness, "Xbox").expect("xbox zip roots")
    else {
        panic!("xemu roots");
    };
    let zip_pick = |game: Option<&str>| {
        archivefs_core::launch::xemu_for_unpacked_disc(
            &roots,
            remembered.as_deref(),
            &|key| choices.for_game(game.map(|_| key)),
            "4D530002",
        )
    };
    let (zip_profile, zip_program) = zip_pick(None).expect("zip starts");
    assert_eq!((zip_program, zip_profile), (iso_program, iso_profile));
    assert_eq!(launcher, fixture.started().unwrap().0);

    // A choice for this very game (native), saved beside the system's.
    let mut preferences = vec![
        archivefs_core::launch::launch_choice::LaunchPreference::system(
            "Xbox",
            &format!("standalone/xemu/{flatpak_profile}"),
        ),
        archivefs_core::launch::launch_choice::LaunchPreference::game(
            "Xbox",
            "4D530002",
            &format!("standalone/xemu/{}", fixture.native_profile()),
        ),
    ];
    fixture.readiness.launch_choices.preferences = Ok(preferences.clone());
    let launch_readiness_page::disc_zip::DiscZipRoots::Xbox(roots, remembered, choices) =
        disc_zip_roots(&fixture.readiness, "Xbox").unwrap()
    else {
        panic!("xemu roots");
    };
    let (profile, program) = archivefs_core::launch::xemu_for_unpacked_disc(
        &roots,
        remembered.as_deref(),
        &|key| choices.for_game(Some(key)),
        "4D530002",
    )
    .expect("the game's own choice starts");
    assert_eq!((profile, program), (fixture.native_profile(), kvm));
    // The iso's card follows the same game choice.
    assert_eq!(fixture.started().unwrap().1, fixture.native_profile());

    // The game's choice cannot start: held with a reason, not the system's.
    preferences[1] = archivefs_core::launch::launch_choice::LaunchPreference::game(
        "Xbox",
        "4D530002",
        "standalone/xemu/xemu:/nowhere/xemu",
    );
    fixture.readiness.launch_choices.preferences = Ok(preferences);
    let launch_readiness_page::disc_zip::DiscZipRoots::Xbox(roots, remembered, choices) =
        disc_zip_roots(&fixture.readiness, "Xbox").unwrap()
    else {
        panic!("xemu roots");
    };
    let held = archivefs_core::launch::xemu_for_unpacked_disc(
        &roots,
        remembered.as_deref(),
        &|key| choices.for_game(Some(key)),
        "4D530002",
    );
    assert!(held.is_err(), "held, never another xemu: {held:?}");
}
