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
        let lock = crate::emulator_setup::xemu_test_lock();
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

    /// The Flatpak is gone (its launcher cannot be run); its settings folder
    /// stays, as a removed Flatpak leaves it.
    fn remove_flatpak(&self) {
        let _ = std::fs::remove_dir_all(self.home.join(".local/share/flatpak/app/app.xemu.xemu"));
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(Some(
            self.home.join("bin/flatpak-removed"),
        ));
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

    /// A choice for this one game, above any for the system.
    fn save_game_choice(&mut self, profile: &str) {
        self.readiness.launch_choices.preferences = Ok(vec![
            archivefs_core::launch::launch_choice::LaunchPreference::game(
                "Xbox",
                "4D530002",
                &format!("standalone/xemu/{profile}"),
            ),
        ]);
    }

    /// The program and settings profile the card's Play would start with.
    fn started(&self) -> Option<(PathBuf, String)> {
        match gamer_play_action(&self.input_when_answered()) {
            GamerPlayAction::Launch(request) => match *request {
                TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Xemu(request, ..)) => {
                    Some((request.expected_executable, request.profile_id))
                }
                _ => panic!("another emulator would start"),
            },
            GamerPlayAction::BlockedTyped(_) => None,
        }
    }

    /// The plan the card is drawn from.
    fn plan(&self) -> archivefs_core::launch::LaunchPlan {
        match self.input_when_answered() {
            launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } => plan,
            _ => panic!("a plan"),
        }
    }

    /// The one-time xemu in the roots the request and preflight use.
    fn request_roots_once(&self) -> Option<XemuOnce> {
        match self.input_when_answered() {
            launch_readiness_page::LaunchReadinessInput::Plan { xemu, .. } => {
                xemu.and_then(|context| context.roots.once)
            }
            _ => panic!("a plan"),
        }
    }

    /// What a ZIP of this disc would start: the request and the settings
    /// binding that preflight uses, without starting or unpacking anything.
    /// `Err` is the hold, before or after unpacking.
    fn zip_start(&self) -> Result<(PathBuf, String), String> {
        let roots = disc_zip_roots(&self.readiness, "Xbox").expect("xbox zip roots");
        roots.hold_before_unpacking()?;
        let launch_readiness_page::disc_zip::DiscZipRoots::Xbox(roots, remembered, choices) = roots
        else {
            panic!("xemu roots");
        };
        let (request, decided) = archivefs_core::launch::xemu_zip_request(
            &self.disc,
            &roots,
            remembered.as_deref(),
            &|key| choices.try_for_game(key),
        )?;
        let discovery = archivefs_core::patch_manager::discover_xemu_profiles(&decided);
        let profile = discovery
            .profiles
            .iter()
            .find(|profile| profile.profile_id == request.profile_id)
            .ok_or("no such settings")?;
        let binding = archivefs_core::patch_manager::resolve_xemu_native_launch_binding(profile)
            .map_err(|blocker| format!("{blocker:?}"))?;
        assert_eq!(binding.executable, request.expected_executable);
        Ok((request.expected_executable, request.profile_id))
    }

    fn started_program(&self) -> Option<PathBuf> {
        let input = self.input_when_answered();
        match gamer_play_action(&input) {
            GamerPlayAction::Launch(request) => match *request {
                TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Xemu(request, ..)) => {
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
    let fixture = Fixture::new();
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
            &|key| Ok(choices.for_game(game.map(|_| key))),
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
        &|key| choices.try_for_game(key),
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
        &|key| choices.try_for_game(key),
        "4D530002",
    );
    assert!(held.is_err(), "held, never another xemu: {held:?}");
}

/// A saved choice for the Xbox system names the Flatpak, which is gone, and
/// xemu-kvm works: the game is held with the reason, nothing starts by
/// itself, and the person is offered the ways out: Play once with xemu-kvm
/// (which really starts it and saves nothing), and forgetting the choice.
#[test]
fn a_gone_system_choice_holds_with_ways_out_and_kvm_never_starts_by_itself() {
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    let gone = format!(
        "xemu:{}",
        fixture
            .home
            .join(".var/app/app.xemu.xemu/data/xemu/xemu")
            .display()
    );
    fixture.save_system_choice(&gone);
    assert_eq!(fixture.started(), None, "nothing starts by itself");
    let held = crate::gui_v2::launch_readiness_summary::held_choice(&fixture.plan())
        .expect("the card is held with a reason");
    assert!(held.line.contains("xemu"), "{}", held.line);
    let (label, _) = held.play_once.expect("Play once is offered");
    assert!(label.contains("xemu"), "{label}");
    // Play once really starts xemu-kvm, and nothing saved changes.
    let saved = format!("{:?}", fixture.readiness.launch_choices.preferences);
    let (once, _) = crate::gui_v2::launch_readiness_summary::xemu_once_offer(&fixture.plan())
        .expect("the offer");
    fixture.readiness.xemu_once = Some(once);
    assert_eq!(fixture.started_program().as_deref(), Some(kvm.as_path()));
    assert_eq!(
        saved,
        format!("{:?}", fixture.readiness.launch_choices.preferences)
    );
    // Forgetting the choice: xemu-kvm is the only xemu there is.
    fixture.readiness.launch_choices.once = None;
    fixture.readiness.launch_choices.preferences = Ok(Vec::new());
    assert_eq!(fixture.started_program().as_deref(), Some(kvm.as_path()));
}

/// A game's or the system's own choice that differs from the installation
/// chosen in Emulator Setup starts exactly that xemu, for an .iso and for a
/// ZIP, in both directions; the installation choice never overrules it.
#[test]
fn a_choice_for_the_system_beats_the_installation_choice_for_iso_and_zip() {
    use archivefs_core::emulator_install_choice::Choice;
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let (flatpak_profile, launcher) = fixture.add_flatpak();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    // Installation: xemu-kvm. System: the Flatpak.
    set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm.clone() }));
    fixture.save_system_choice(&flatpak_profile);
    assert_eq!(
        fixture.started(),
        Some((launcher.clone(), flatpak_profile.clone()))
    );
    assert_eq!(
        fixture.zip_start(),
        Ok((launcher.clone(), flatpak_profile.clone()))
    );
    // Installation: the Flatpak. System: xemu-kvm.
    set_in_memory_for_test(
        "xemu",
        Some(Choice::Flatpak {
            app_id: "app.xemu.xemu".into(),
        }),
    );
    let native = fixture.native_profile();
    fixture.save_system_choice(&native);
    assert_eq!(fixture.started(), Some((kvm.clone(), native.clone())));
    assert_eq!(fixture.zip_start(), Ok((kvm, native)));
}

/// Saved choices that cannot be read: an .iso holds, and a ZIP holds before
/// anything is unpacked; no xemu is guessed.
#[test]
fn unreadable_saved_choices_hold_an_iso_and_a_zip_before_unpacking() {
    let mut fixture = Fixture::new();
    fixture.readiness.launch_choices.preferences = Err("not valid".into());
    assert_eq!(fixture.started(), None);
    let held = fixture.zip_start().expect_err("a ZIP holds");
    assert!(held.contains("could not read"), "{held}");
}

/// Play once while a saved choice for the Xbox system names another xemu:
/// the one-time xemu starts, and the saved choice is untouched.
#[test]
fn play_once_beats_a_saved_xbox_choice() {
    let mut fixture = Fixture::new();
    let (flatpak_profile, _launcher) = fixture.add_flatpak();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    fixture.save_system_choice(&flatpak_profile);
    let saved = format!("{:?}", fixture.readiness.launch_choices.preferences);
    fixture.readiness.xemu_once = Some(XemuOnce::Program(kvm.clone()));
    assert_eq!(fixture.started_program().as_deref(), Some(kvm.as_path()));
    assert_eq!(
        saved,
        format!("{:?}", fixture.readiness.launch_choices.preferences)
    );
}

/// The older program setting names xemu-kvm and the Flatpak is there and
/// remembered from earlier: xemu-kvm starts, the Flatpak never by itself.
#[test]
fn the_older_setting_beats_a_remembered_flatpak() {
    use crate::emulator_setup_overrides::OverridableEmulator::Xemu;
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let (flatpak_profile, _launcher) = fixture.add_flatpak();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    fixture
        .readiness
        .emulator_setup_overrides
        .set_executable_for_test(Xemu, kvm.clone());
    fixture.readiness.remembered_emulator_profiles =
        vec![archivefs_core::patch_manager::RememberedEmulatorProfile {
            adapter: "xemu".into(),
            profile_id: flatpak_profile,
            root: fixture.home.join(".var/app/app.xemu.xemu"),
        }];
    assert_eq!(fixture.started_program().as_deref(), Some(kvm.as_path()));
}

/// The one-time program is in the roots the request and preflight use.
#[test]
fn the_one_time_xemu_is_in_the_roots_of_the_request() {
    let mut fixture = Fixture::new();
    let other = fixture.home.join(".local/bin/xemu");
    fixture.readiness.xemu_once = Some(XemuOnce::Program(other.clone()));
    assert_eq!(fixture.request_roots_once(), Some(XemuOnce::Program(other)));
}

/// A choice that is gone, or points at a file that cannot run, holds a ZIP
/// too, before it is unpacked, and never gives another xemu.
#[test]
fn a_gone_choice_and_a_file_that_cannot_run_hold_a_zip_too() {
    use archivefs_core::emulator_install_choice::Choice;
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
    assert!(fixture.zip_start().is_err(), "a gone system choice holds");
    fixture.readiness.launch_choices.preferences = Ok(Vec::new());
    let kvm = fixture.home.join("Applications/xemu-kvm");
    assert!(fixture.zip_start().is_ok(), "nothing chosen: the one xemu");
    std::fs::set_permissions(&kvm, std::fs::Permissions::from_mode(0o644)).unwrap();
    set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm }));
    assert!(fixture.zip_start().is_err(), "the chosen file cannot run");
}

/// Play once while the saved choices cannot be read: the xemu picked for this
/// start starts, and nothing saved is touched.
#[test]
fn play_once_still_starts_the_picked_xemu_when_saved_choices_cannot_be_read() {
    let mut fixture = Fixture::new();
    let other = fixture.home.join(".local/bin/xemu");
    fixture.readiness.launch_choices.preferences = Err("not valid".into());
    fixture.readiness.xemu_once = Some(XemuOnce::Program(other.clone()));
    assert_eq!(fixture.started_program().as_deref(), Some(other.as_path()));
    assert_eq!(
        format!("{:?}", fixture.readiness.launch_choices.preferences),
        r#"Err("not valid")"#
    );
}

/// F2: the choice for the Xbox system names the native settings, which both
/// xemu and xemu-kvm start; xemu-kvm is chosen in Emulator Setup: it is the
/// program that starts, for an .iso and for a ZIP, not "can't be started".
#[test]
fn a_choice_whose_settings_fit_the_chosen_program_uses_that_program() {
    use archivefs_core::emulator_install_choice::Choice;
    let mut fixture = Fixture::new();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm.clone() }));
    let native = fixture.native_profile();
    fixture.save_system_choice(&native);
    assert_eq!(fixture.started(), Some((kvm.clone(), native.clone())));
    assert_eq!(fixture.zip_start(), Ok((kvm, native)));
}

/// The held card as the window draws it: the real gate for "Play once".
fn the_card(
    fixture: &Fixture,
) -> (
    launch_readiness_page::LaunchReadinessInput,
    Option<crate::gui_v2::launch_readiness_summary::HeldChoice>,
) {
    let input = fixture.input_when_answered();
    let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = &input else {
        panic!("a plan");
    };
    let held = crate::gui_v2::launch_readiness_summary::held_choice_gated(plan, &|candidate| {
        launch_readiness_page::launchable_once(&input, candidate)
    });
    (input, held)
}

/// The card's words must never say the saved choices cannot be read when
/// nothing is unreadable.
fn assert_true_words(line: &str) {
    assert!(
        !line.contains("can't be read") && !line.contains("remove that file"),
        "false 'unreadable' words: {line}"
    );
}

/// [`assert_true_words`] for the whole held card: its line and the sentence
/// that stands in for a Fix.
fn assert_true_card(held: &crate::gui_v2::launch_readiness_summary::HeldChoice) {
    assert_true_words(&held.line);
    if let Some(unfixable) = &held.unfixable {
        assert_true_words(unfixable);
    }
}

/// N1: the installation chosen in Emulator Setup is gone and another xemu
/// works: the card says so, offers Fix and Play once naming that xemu, and
/// pressing Play once starts exactly it and changes nothing saved.
#[test]
fn a_gone_installation_choice_keeps_fix_and_a_named_play_once() {
    use archivefs_core::emulator_install_choice::Choice;
    let mut fixture = Fixture::new();
    let other = fixture.home.join(".local/bin/xemu");
    let kvm = fixture.home.join("Applications/xemu-kvm");
    set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm.clone() }));
    std::fs::remove_file(&kvm).unwrap();
    let (_, held) = the_card(&fixture);
    let held = held.expect("held");
    assert_true_card(&held);
    assert!(!held.fixes.is_empty(), "Fix: {held:?}");
    assert!(held.play_once.is_some(), "Play once: {held:?}");
    let before = format!("{:?}", archivefs_core::emulator_install_choice::get("xemu"));
    let (once, _) = crate::gui_v2::launch_readiness_summary::xemu_once_offer(&fixture.plan())
        .expect("the offer");
    fixture.readiness.xemu_once = Some(once);
    assert_eq!(fixture.started_program().as_deref(), Some(other.as_path()));
    assert_eq!(
        before,
        format!("{:?}", archivefs_core::emulator_install_choice::get("xemu"))
    );
}

/// N1: an older program setting that is gone, same.
#[test]
fn a_gone_older_setting_keeps_fix_and_a_named_play_once() {
    use crate::emulator_setup_overrides::OverridableEmulator::Xemu;
    let mut fixture = Fixture::new();
    set_in_memory_for_test("xemu", None);
    let other = fixture.home.join(".local/bin/xemu");
    // Exactly one other xemu is there: it is the one Play once names.
    std::fs::remove_file(fixture.home.join("Applications/xemu-kvm")).unwrap();
    fixture
        .readiness
        .emulator_setup_overrides
        .set_executable_for_test(Xemu, fixture.home.join("Gone/xemu-kvm"));
    let (_, held) = the_card(&fixture);
    let held = held.expect("held");
    assert_true_card(&held);
    assert!(!held.fixes.is_empty(), "Fix: {held:?}");
    assert!(held.play_once.is_some(), "Play once: {held:?}");
    let (once, _) = crate::gui_v2::launch_readiness_summary::xemu_once_offer(&fixture.plan())
        .expect("the offer");
    fixture.readiness.xemu_once = Some(once);
    assert_eq!(fixture.started_program().as_deref(), Some(other.as_path()));
}

/// N1: two xemus and none chosen: the question, with a way to fix it and
/// words that are true.
#[test]
fn the_question_which_xemu_has_true_words_and_a_way_out() {
    set_in_memory_for_test("xemu", None);
    let fixture = Fixture::new();
    let (_, held) = the_card(&fixture);
    let held = held.expect("held");
    assert_true_card(&held);
    assert!(
        held.line.to_lowercase().contains("more than one xemu"),
        "{}",
        held.line
    );
    assert!(!held.fixes.is_empty(), "a way out: {held:?}");
}

/// N2: xemu-kvm works; the Flatpak can still be chosen for this one game
/// (used once, or as the game's default) without touching Emulator Setup;
/// nothing but xemu-kvm starts by itself.
#[test]
fn a_second_xemu_can_be_chosen_for_one_game_while_the_first_works() {
    use archivefs_core::emulator_install_choice::Choice;
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let (flatpak_profile, launcher) = fixture.add_flatpak();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm.clone() }));
    let (input, _) = the_card(&fixture);
    let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = &input else {
        panic!("a plan");
    };
    let flatpak_candidate = plan
        .candidates
        .iter()
        .find(|candidate| format!("{:?}", candidate.target).contains(&flatpak_profile))
        .expect("the Flatpak is a candidate");
    assert!(
        launch_readiness_page::launchable_once(&input, flatpak_candidate),
        "and used once"
    );
    assert_eq!(fixture.started_program().as_deref(), Some(kvm.as_path()));
    let saved = format!("{:?}", archivefs_core::emulator_install_choice::get("xemu"));
    fixture.save_game_choice(&flatpak_profile);
    assert_eq!(
        fixture.started_program().as_deref(),
        Some(launcher.as_path())
    );
    assert_eq!(
        saved,
        format!("{:?}", archivefs_core::emulator_install_choice::get("xemu"))
    );
}

/// What the worker checks directly before a start, built from the real card:
/// the request, the base roots, the remembered setup and whether the player
/// asked for this start once.
struct BeforeStart {
    request: archivefs_core::launch::XemuLaunchRequest,
    base: XemuProfileDiscoveryRoots,
    once_by_player: bool,
}

impl BeforeStart {
    fn of(fixture: &Fixture) -> Self {
        let input = fixture.input_when_answered();
        let once_by_player = match &input {
            launch_readiness_page::LaunchReadinessInput::Plan { xemu, .. } => {
                xemu.as_ref().expect("xemu context").once_by_player
            }
            _ => panic!("a plan"),
        };
        let GamerPlayAction::Launch(request) = gamer_play_action(&input) else {
            panic!("the card starts");
        };
        let TypedLaunchRequest::Standalone(StandaloneLaunchRequest::Xemu(request, ..)) = *request
        else {
            panic!("an xemu request");
        };
        Self {
            request,
            base: XEMU_TEST_ROOTS
                .with(|cell| cell.borrow().clone())
                .expect("roots"),
            once_by_player,
        }
    }

    fn check(
        &self,
        saved: Result<&[archivefs_core::launch::launch_choice::LaunchPreference], &str>,
        once_by_player: bool,
    ) -> Result<(), String> {
        xemu_still_decided_with(&self.request, &self.base, None, saved, once_by_player)
    }
}

/// B1/B2: the Launch page's "Use once" (kept in the launch choices) starts
/// the other xemu, is not refused by the check before the start, and leaves
/// the saved choice byte for byte as it was; the next Play takes the saved
/// one again.
#[test]
fn use_once_is_allowed_before_the_start_and_changes_nothing_saved() {
    use archivefs_core::emulator_install_choice::Choice;
    use archivefs_core::launch::launch_choice::LaunchOnceChoice;
    let mut fixture = Fixture::new();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let (flatpak_profile, launcher) = fixture.add_flatpak();
    set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm.clone() }));
    let native = fixture.native_profile();
    fixture.save_system_choice(&native);
    let saved = format!("{:?}", fixture.readiness.launch_choices.preferences);
    let first = BeforeStart::of(&fixture);
    assert_eq!(first.request.expected_executable, kvm);
    assert!(!first.once_by_player);
    first
        .check(fixture.readiness.launch_choices.inputs().preferences, false)
        .expect("unchanged");
    fixture.readiness.launch_choices.once = Some(LaunchOnceChoice {
        platform_id: first.request.expected_platform_id.clone(),
        game_key: first.request.expected_game_key.clone(),
        option_id: format!("standalone/xemu/{flatpak_profile}"),
    });
    let once = BeforeStart::of(&fixture);
    assert_eq!(once.request.expected_executable, launcher);
    assert!(once.once_by_player, "Use once is the player's own decision");
    // Without that, the check is exactly what refused every Use once.
    assert!(
        once.check(fixture.readiness.launch_choices.inputs().preferences, false)
            .is_err()
    );
    once.check(
        fixture.readiness.launch_choices.inputs().preferences,
        once.once_by_player,
    )
    .expect("allowed");
    assert_eq!(
        saved,
        format!("{:?}", fixture.readiness.launch_choices.preferences)
    );
    fixture.readiness.launch_choices.once = None;
    assert_eq!(fixture.started_program().as_deref(), Some(kvm.as_path()));
}

/// B2: Play once with a one-time xemu is allowed; unchanged is allowed; a
/// choice that changed between the card and the start holds with a reason;
/// unreadable choices hold, but not for Use once.
#[test]
fn the_check_before_the_start_holds_a_changed_choice_and_allows_the_rest() {
    let mut fixture = Fixture::new();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    set_in_memory_for_test(
        "xemu",
        Some(archivefs_core::emulator_install_choice::Choice::Path { path: kvm }),
    );
    let native = fixture.native_profile();
    fixture.save_system_choice(&native);
    let drawn = BeforeStart::of(&fixture);
    let saved = fixture.readiness.launch_choices.preferences.clone();
    drawn
        .check(saved.as_deref().map_err(String::as_str), false)
        .expect("unchanged");
    // The saved choice changed between the card and the start.
    let other = vec![
        archivefs_core::launch::launch_choice::LaunchPreference::system(
            "Xbox",
            "standalone/xemu/xemu:/somewhere/else",
        ),
    ];
    let why = drawn.check(Ok(&other), false).expect_err("held");
    assert!(why.contains("Nothing was started"), "{why}");
    // Unreadable choices hold; Use once or Play once are allowed.
    let why = drawn.check(Err("bad"), false).expect_err("held");
    assert!(why.contains("Nothing was started"), "{why}");
    drawn.check(Err("bad"), true).expect("Use once");
    // Play once: allowed, and the card says it is the player's own.
    fixture.readiness.xemu_once = Some(XemuOnce::Program(fixture.home.join(".local/bin/xemu")));
    assert!(BeforeStart::of(&fixture).once_by_player);
}

/// S1: a saved xemu choice for ANOTHER game does not change the card of this
/// game that has a remembered folder which is gone.
#[test]
fn a_choice_for_another_game_does_not_change_this_games_card() {
    let mut fixture = Fixture::new();
    set_in_memory_for_test("xemu", None);
    let remembered = fixture.native_profile();
    fixture.readiness.remembered_emulator_profiles =
        vec![archivefs_core::patch_manager::RememberedEmulatorProfile {
            adapter: "xemu".into(),
            profile_id: remembered,
            root: fixture.home.join(".local/share/xemu/xemu"),
        }];
    std::fs::remove_dir_all(fixture.home.join(".local/share/xemu/xemu")).unwrap();
    let alone = fixture.held_words();
    assert!(
        alone.is_some(),
        "the gone remembered folder holds this game"
    );
    fixture.readiness.launch_choices.preferences = Ok(vec![
        archivefs_core::launch::launch_choice::LaunchPreference::game(
            "Xbox",
            "SOME-OTHER-GAME",
            "standalone/xemu/xemu:/elsewhere",
        ),
    ]);
    assert_eq!(fixture.held_words(), alone);
}

/// With three xemus and nothing chosen the card never picks one itself: it
/// asks, and the one-time offer only appears when it names exactly one.
#[test]
fn with_three_xemus_the_card_never_picks_one_to_play_once() {
    set_in_memory_for_test("xemu", None);
    let fixture = Fixture::new();
    fixture.add_flatpak();
    let (input, held) = the_card(&fixture);
    let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = &input else {
        panic!("a plan");
    };
    assert!(
        crate::gui_v2::launch_readiness_summary::xemu_once_offer(plan).is_none(),
        "no bare Play once on 'the first that can start'"
    );
    let held = held.expect("held");
    assert!(held.play_once.is_none(), "{held:?}");
    assert!(!held.fixes.is_empty(), "Choose another leads on: {held:?}");
}

/// F4: a valid choice for THIS game starts although a remembered settings
/// folder is gone and nothing else is set.
#[test]
fn a_valid_game_choice_starts_though_a_remembered_folder_is_gone() {
    set_in_memory_for_test("xemu", None);
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    std::fs::remove_file(fixture.home.join("Applications/xemu-kvm")).unwrap();
    let (flatpak_profile, launcher) = fixture.add_flatpak();
    fixture.readiness.remembered_emulator_profiles =
        vec![archivefs_core::patch_manager::RememberedEmulatorProfile {
            adapter: "xemu".into(),
            profile_id: fixture.native_profile(),
            root: fixture.home.join(".local/share/xemu/xemu"),
        }];
    std::fs::remove_dir_all(fixture.home.join(".local/share/xemu/xemu")).unwrap();
    assert!(fixture.started_program().is_none(), "held without a choice");
    fixture.save_game_choice(&flatpak_profile);
    assert_eq!(
        fixture.started_program().as_deref(),
        Some(launcher.as_path())
    );
}

/// X2: the program chosen in Emulator Setup is gone and "Default for Xbox"
/// names the native settings: no other program takes its place, for an .iso,
/// a ZIP and the Cheat Finder page; the chosen program's own problem is said.
#[test]
fn a_gone_chosen_program_is_not_replaced_on_the_same_settings() {
    use archivefs_core::emulator_install_choice::Choice;
    let mut fixture = Fixture::new();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm.clone() }));
    let native = fixture.native_profile();
    fixture.save_system_choice(&native);
    assert_eq!(
        fixture.started().map(|(program, _)| program),
        Some(kvm.clone())
    );
    std::fs::remove_file(&kvm).unwrap();
    assert_eq!(
        fixture.started(),
        None,
        "plain xemu must not start on the chosen program's settings"
    );
    let words = fixture.zip_start().expect_err("a ZIP is held too");
    assert!(words.contains("you chose"), "{words}");
}

/// X3 case 1: "Default for Xbox" is the Flatpak, the Flatpak is gone and
/// xemu-kvm works: true words, a Fix, and a Play once that names the program,
/// which starts exactly it for this start.
#[test]
fn a_gone_system_choice_gives_true_words_fix_and_a_named_play_once() {
    use archivefs_core::emulator_install_choice::Choice;
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let (flatpak_profile, _) = fixture.add_flatpak();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm.clone() }));
    fixture.save_system_choice(&flatpak_profile);
    fixture.remove_flatpak();
    let (_, held) = the_card(&fixture);
    let held = held.expect("held");
    assert_true_card(&held);
    assert!(held.unfixable.is_none(), "{held:?}");
    assert!(!held.fixes.is_empty(), "Fix: {held:?}");
    let (label, _) = held.play_once.clone().expect("Play once");
    assert!(label.contains(&kvm.display().to_string()), "{label}");
    // The reason belongs to the choice that failed: the Flatpak, not the
    // installation chosen in Emulator Setup.
    assert!(held.line.contains("Flatpak"), "{}", held.line);
    assert!(!held.line.contains("isn't ready"), "{}", held.line);
    let saved = format!("{:?}", fixture.readiness.launch_choices.preferences);
    let (once, _) = crate::gui_v2::launch_readiness_summary::xemu_once_offer(&fixture.plan())
        .expect("the offer");
    fixture.readiness.xemu_once = Some(once);
    assert_eq!(fixture.started_program().as_deref(), Some(kvm.as_path()));
    assert_eq!(
        saved,
        format!("{:?}", fixture.readiness.launch_choices.preferences)
    );
}

/// X3 case 2: the same with the Flatpak also chosen in Emulator Setup: the
/// Play once button is there too.
#[test]
fn a_gone_flatpak_chosen_twice_still_offers_the_working_xemu_once() {
    use archivefs_core::emulator_install_choice::Choice;
    let mut fixture = Fixture::new();
    std::fs::remove_file(fixture.home.join(".local/bin/xemu")).unwrap();
    let (flatpak_profile, _) = fixture.add_flatpak();
    set_in_memory_for_test(
        "xemu",
        Some(Choice::Flatpak {
            app_id: "app.xemu.xemu".into(),
        }),
    );
    fixture.save_system_choice(&flatpak_profile);
    fixture.remove_flatpak();
    let (_, held) = the_card(&fixture);
    let held = held.expect("held");
    assert_true_card(&held);
    assert!(held.play_once.is_some(), "Play once: {held:?}");
}

/// X3 case 3: the chosen settings folder is there but nothing can start it:
/// the card never reads as ready.
#[test]
fn settings_that_nothing_can_start_never_read_as_ready() {
    let mut fixture = Fixture::new();
    let (flatpak_profile, _) = fixture.add_flatpak();
    std::fs::remove_dir_all(fixture.home.join(".local/share/xemu/xemu")).unwrap();
    fixture.save_system_choice(&flatpak_profile);
    fixture.remove_flatpak();
    assert!(fixture.started().is_none(), "nothing to start");
    let (_, held) = the_card(&fixture);
    let held = held.expect("the card is held, not ready");
    assert_true_card(&held);
}

/// R3: a ZIP reads the saved choices again after unpacking: a changed choice
/// decides, unreadable ones stop the start, a one-time choice stands.
#[test]
fn a_zip_reads_the_saved_choices_again_after_unpacking() {
    use crate::launch_readiness_page::disc_zip::XemuZipChoices;
    let before = XemuZipChoices {
        once: None,
        preferences: Ok(vec![
            archivefs_core::launch::launch_choice::LaunchPreference::system(
                "Xbox",
                "standalone/xemu/xemu:/a",
            ),
        ]),
    };
    let fresh = vec![
        archivefs_core::launch::launch_choice::LaunchPreference::system(
            "Xbox",
            "standalone/xemu/xemu:/b",
        ),
    ];
    let after = before.after_unpacking(Ok(fresh)).expect("readable");
    assert_eq!(after.for_game(None).as_deref(), Some("xemu:/b"));
    assert!(before.after_unpacking(Err("bad".into())).is_err());
    let once = XemuZipChoices {
        once: Some(archivefs_core::launch::launch_choice::LaunchOnceChoice {
            platform_id: "Xbox".into(),
            game_key: "g".into(),
            option_id: "standalone/xemu/xemu:/c".into(),
        }),
        preferences: Ok(Vec::new()),
    };
    assert!(once.after_unpacking(Err("bad".into())).is_ok());
}

/// X1 (owner rule): a one-time xemu choice is used up only when the selected
/// game starts successfully with the chosen xemu; refused starts, other games
/// and other emulators' launches leave it in place. Through the real polling.
#[test]
fn use_once_is_used_up_only_by_a_successful_start_of_its_game() {
    use archivefs_core::launch::launch_choice::LaunchOnceChoice;
    let mut fixture = Fixture::new();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    set_in_memory_for_test(
        "xemu",
        Some(archivefs_core::emulator_install_choice::Choice::Path { path: kvm.clone() }),
    );
    let native = fixture.native_profile();
    fixture.save_system_choice(&native);
    let before = BeforeStart::of(&fixture);
    let once = LaunchOnceChoice {
        platform_id: before.request.expected_platform_id.clone(),
        game_key: before.request.expected_game_key.clone(),
        option_id: format!("standalone/xemu/{}", fixture.native_profile()),
    };
    let context = eframe::egui::Context::default();
    let mut app = crate::tests::app_for_operation_tests();
    app.emulator_readiness.launch_choices.once = Some(once.clone());
    crate::app_polling::poll_and_reconcile(&mut app, &context);
    assert!(
        app.emulator_readiness.launch_choices.once.is_some(),
        "no start yet"
    );
    // A refused xemu start (its program is gone): the choice stands.
    std::fs::remove_file(&kvm).unwrap();
    app.launch_standalone.start(StandaloneLaunchRequest::Xemu(
        before.request.clone(),
        before.base.clone(),
        false,
    ));
    app.launch_standalone.note_start_result(None);
    crate::app_polling::poll_and_reconcile(&mut app, &context);
    assert!(
        app.emulator_readiness.launch_choices.once.is_some(),
        "a refused start leaves the choice in place"
    );
    // Another emulator's launch does not touch it either (a refused MAME
    // start beside it, in a second app).
    let mut other = crate::tests::app_for_operation_tests();
    other.emulator_readiness.launch_choices.once = Some(once.clone());
    other
        .launch_standalone
        .start_mame_revalidated(fixture.home.join("none.zip"), || Err("refused".into()));
    crate::app_polling::poll_and_reconcile(&mut other, &context);
    assert!(other.emulator_readiness.launch_choices.once.is_some());
    // A successful xemu start of ANOTHER game leaves it too.
    other.launch_standalone.note_start_result(None);
    other
        .emulator_readiness
        .launch_choices
        .xemu_started("another", &fixture.native_profile());
    assert!(other.emulator_readiness.launch_choices.once.is_some());
    // A successful xemu start of this game uses it up.
    app.launch_standalone.start(StandaloneLaunchRequest::Xemu(
        before.request.clone(),
        before.base.clone(),
        true,
    ));
    app.launch_standalone.note_start_result(Some((
        before.request.expected_game_key.clone(),
        fixture.native_profile(),
    )));
    crate::app_polling::poll_and_reconcile(&mut app, &context);
    assert!(
        app.emulator_readiness.launch_choices.once.is_none(),
        "used up by the success"
    );
}

/// R4: the start itself makes the check: a saved choice that changed since
/// the card was drawn stops `execute` before anything is started; without
/// the call in `execute` this test fails.
#[test]
fn execute_checks_the_stored_choice_directly_before_the_start() {
    use archivefs_core::emulator_install_choice::Choice;
    let mut fixture = Fixture::new();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm }));
    let native = fixture.native_profile();
    fixture.save_system_choice(&native);
    let drawn = BeforeStart::of(&fixture);
    XEMU_TEST_SAVED.with(|cell| {
        *cell.borrow_mut() = Some(Ok(vec![
            archivefs_core::launch::launch_choice::LaunchPreference::system(
                "Xbox",
                "standalone/xemu/xemu:/somewhere/else",
            ),
        ]));
    });
    let held =
        StandaloneLaunchRequest::Xemu(drawn.request.clone(), drawn.base.clone(), false).execute();
    XEMU_TEST_SAVED.with(|cell| *cell.borrow_mut() = None);
    let Err(why) = held else {
        panic!("a changed choice must not start");
    };
    assert!(why.contains("Nothing was started"), "{why}");
}

/// G6: a saved-choices file that cannot be read keeps its own line and no
/// "Fix xemu" (nothing in Emulator Setup repairs that file).
#[test]
fn an_unreadable_choices_file_keeps_its_line_and_no_fix_xemu() {
    let mut fixture = Fixture::new();
    set_in_memory_for_test(
        "xemu",
        Some(archivefs_core::emulator_install_choice::Choice::Path {
            path: fixture.home.join("Applications/xemu-kvm"),
        }),
    );
    fixture.readiness.launch_choices.preferences = Err("not valid".into());
    let (_, held) = the_card(&fixture);
    let held = held.expect("held");
    assert!(held.fixes.is_empty(), "{held:?}");
    assert!(held.unfixable.is_some(), "{held:?}");
    assert!(held.line.contains("cannot be read"), "{}", held.line);
}

/// G2: unreadable choices stop a ZIP's start, and a one-time choice made for
/// ANOTHER game does not stand in for them.
#[test]
fn a_one_time_choice_of_another_game_does_not_stand_in_for_unreadable_choices() {
    use crate::launch_readiness_page::disc_zip::XemuZipChoices;
    let choices = XemuZipChoices {
        once: Some(archivefs_core::launch::launch_choice::LaunchOnceChoice {
            platform_id: "Xbox".into(),
            game_key: "this".into(),
            option_id: "standalone/xemu/xemu:/c".into(),
        }),
        preferences: Err("bad".into()),
    };
    assert_eq!(choices.try_for_game("this"), Ok(Some("xemu:/c".into())));
    let why = choices.try_for_game("another").expect_err("nothing starts");
    assert!(why.ends_with("Nothing was started."), "{why}");
}

/// G3 and G4: another game's start keeps this game's one-time choice; a
/// refused xemu start says the choice still stands, another emulator's
/// says it is over.
#[test]
fn another_games_start_keeps_the_choice_and_a_refusal_says_where_it_stands() {
    use crate::launch_readiness_page::OnceNote;
    let mut state = crate::launch_readiness_page::launch_choice::LaunchChoiceState::default();
    let once = archivefs_core::launch::launch_choice::LaunchOnceChoice {
        platform_id: "Xbox".into(),
        game_key: "this".into(),
        option_id: "standalone/xemu/xemu:/c".into(),
    };
    state.once = Some(once);
    state.observe_starts(1, Some("another"));
    assert!(state.once.is_some(), "another game's start");
    state.observe_starts(2, None);
    assert!(state.once.is_some(), "another emulator's start");
    state.observe_launch_states([true, false, false, false]);
    assert!(state.once.is_some(), "another emulator's launch");
    state.xemu_started("this", "xemu:/other");
    assert!(
        state.once.is_some(),
        "a start with another xemu of the same game"
    );
    state.xemu_started("this", "xemu:/c");
    assert!(state.once.is_none(), "this game's successful xemu start");
    let said = crate::launch_readiness_page::said_once_is_over(
        "It did not start".into(),
        OnceNote::Stands,
    );
    assert!(
        said.contains("still stands") && said.contains("Nothing was started"),
        "{said}"
    );
    let said =
        crate::launch_readiness_page::said_once_is_over("It did not start".into(), OnceNote::Over);
    assert!(said.contains("is over"), "{said}");
    assert_eq!(
        crate::launch_readiness_page::said_once_is_over("Plain.".into(), OnceNote::None),
        "Plain."
    );
}

/// Z1 through real discovery: a native settings folder under ~/.config is as
/// shared as the one in the data folder: with the chosen xemu-kvm gone,
/// plain xemu does not take its place.
#[test]
fn a_config_folder_is_shared_too_and_the_chosen_program_is_not_replaced() {
    use archivefs_core::emulator_install_choice::Choice;
    let mut fixture = Fixture::new();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    std::fs::remove_dir_all(fixture.home.join(".local/share/xemu/xemu")).unwrap();
    let config = fixture.home.join(".config/xemu/xemu");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("xemu.toml"), b"[sys]\n").unwrap();
    set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm.clone() }));
    fixture.save_system_choice(&format!("xemu:{}", config.display()));
    assert_eq!(
        fixture.started().map(|(program, _)| program),
        Some(kvm.clone())
    );
    std::fs::remove_file(&kvm).unwrap();
    assert_eq!(
        fixture.started(),
        None,
        "plain xemu must not take its place"
    );
}

/// Y2: one launch state still active does not hide another that starts: the
/// second one's start uses a one-time choice of that kind up; an xemu
/// choice is never used up by it.
#[test]
fn a_second_launch_state_starting_uses_the_choice_up_beside_a_running_one() {
    let mut state = crate::launch_readiness_page::launch_choice::LaunchChoiceState::default();
    let once = |option: &str| archivefs_core::launch::launch_choice::LaunchOnceChoice {
        platform_id: "PS2".into(),
        game_key: "g".into(),
        option_id: option.into(),
    };
    state.observe_launch_states([true, false, false, false]);
    state.once = Some(once("standalone/pcsx2/x"));
    state.observe_launch_states([true, false, false, false]);
    assert!(state.once.is_some(), "nothing new started");
    state.observe_launch_states([true, false, true, false]);
    assert!(state.once.is_none(), "PCSX2 started beside RetroArch");
    state.once = Some(once("standalone/xemu/xemu:/c"));
    state.observe_launch_states([false, false, false, false]);
    state.observe_launch_states([true, false, false, false]);
    assert!(
        state.once.is_some(),
        "an xemu choice survives another emulator"
    );
}

/// ZIP and program match: the running process carries its game and program
/// (so a ZIP's game, known only after unpacking, is reported too), and a
/// start with ANOTHER program of the same game does not use the choice up.
#[test]
fn a_running_start_names_its_game_and_program_and_matches_only_its_own_choice() {
    use archivefs_core::emulator_install_choice::Choice;
    let mut fixture = Fixture::new();
    let kvm = fixture.home.join("Applications/xemu-kvm");
    set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm }));
    let native = fixture.native_profile();
    fixture.save_system_choice(&native);
    let drawn = BeforeStart::of(&fixture);
    let Ok(crate::launch_readiness_page::StandaloneProcess::Xemu(process)) =
        StandaloneLaunchRequest::Xemu(drawn.request.clone(), drawn.base.clone(), false).execute()
    else {
        panic!("the stand-in should start");
    };
    assert_eq!(process.game_key, drawn.request.expected_game_key);
    assert_eq!(process.command_facts.profile_id, drawn.request.profile_id);
    let mut state = crate::launch_readiness_page::launch_choice::LaunchChoiceState::default();
    let once = |option: String| archivefs_core::launch::launch_choice::LaunchOnceChoice {
        platform_id: "Xbox".into(),
        game_key: process.game_key.clone(),
        option_id: option,
    };
    // The player chose B once while A's start of the same game ran up.
    state.once = Some(once("standalone/xemu/xemu:/b".into()));
    state.xemu_started(&process.game_key, &process.command_facts.profile_id);
    assert!(state.once.is_some(), "A's success must not eat B's choice");
    state.once = Some(once(format!(
        "standalone/xemu/{}",
        process.command_facts.profile_id
    )));
    state.xemu_started(&process.game_key, &process.command_facts.profile_id);
    assert!(state.once.is_none(), "its own choice is used up");
}
