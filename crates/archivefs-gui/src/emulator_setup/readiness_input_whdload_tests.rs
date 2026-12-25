//! A packed WHDLoad game through the real launch-input builder, as Blue has
//! it: with the selected game's path and no live library record.
use super::*;
use archivefs_core::launch::{LaunchBlockerKind, LaunchCandidate, LaunchReadiness, LaunchTarget};
use archivefs_core::patch_manager::{AmigaEmulatorKind, AmigaProfileDiscoveryRoots};
use std::time::{Duration, Instant};

fn put16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_be_bytes());
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

/// A made-up start-up file of version 18 that names no Kickstart.
fn slave() -> Vec<u8> {
    let mut code = vec![0_u8; 120];
    code[..4].copy_from_slice(&[0x70, 0xff, 0x4e, 0x75]);
    code[4..12].copy_from_slice(b"WHDLOADS");
    put16(&mut code, 12, 18);
    put32(&mut code, 16, 512 * 1024);
    put16(&mut code, 24, 118);
    code[118..].copy_from_slice(&[0x4e, 0x75]);
    let words = (code.len() / 4) as u32;
    let mut out = Vec::new();
    for value in [0x3f3, 0, 1, 0, 0, words, 0x3e9, words] {
        out.extend_from_slice(&u32::to_be_bytes(value));
    }
    out.extend(code);
    out.extend_from_slice(&0x3f2_u32.to_be_bytes());
    out
}

/// The smallest LHA there is: one file, not compressed.
fn package(name: &str, payload: &[u8]) -> Vec<u8> {
    let crc = payload.iter().fold(0_u16, |crc, byte| {
        (0..8).fold(crc ^ u16::from(*byte), |crc, _| {
            if crc & 1 != 0 {
                (crc >> 1) ^ 0xa001
            } else {
                crc >> 1
            }
        })
    });
    let mut out = vec![name.len() as u8 + 23, 0];
    out.extend_from_slice(b"-lh0-");
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&0_u32.to_le_bytes());
    out.extend_from_slice(&[0x20, 0, name.len() as u8]);
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.push(0);
    out[1] = out[2..]
        .iter()
        .fold(0, |sum: u8, byte| sum.wrapping_add(*byte));
    out.extend_from_slice(payload);
    out.push(0);
    out
}

struct Game {
    root: tempfile::TempDir,
    path: PathBuf,
    evidence: selected_evidence_page::SelectedEvidenceState,
    readiness: EmulatorReadinessState,
}

impl Game {
    /// Without a 7-Zip that opens such packages this FAILS (a skipped test
    /// would read as a pass); `EMUWIZ_ALLOW_NO_7ZIP=1` accepts that and gives
    /// `None`.
    fn new() -> Option<Self> {
        if let Err(error) =
            archivefs_core::dat::archive::lha::LhaProvider::discover(Duration::from_secs(10))
        {
            assert!(
                std::env::var_os("EMUWIZ_ALLOW_NO_7ZIP").is_some(),
                "no 7-Zip that opens LHA packages: install it or set \
                 EMUWIZ_ALLOW_NO_7ZIP=1 to accept NOT RUN ({error:?})"
            );
            eprintln!("NOT RUN: no 7-Zip that opens LHA packages");
            return None;
        }
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("Amiga");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("SunnyQuest_v1.0.lha");
        std::fs::write(&path, package("SunnyQuest/SunnyQuest.slave", &slave())).unwrap();
        let report =
            selected_evidence_page::gather_selected_evidence_fast(&path, Some("Amiga")).unwrap();
        let settings = root.path().join("config/amiberry");
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::create_dir_all(root.path().join("whdboot")).unwrap();
        std::fs::write(
            settings.join("amiberry.conf"),
            format!("whdboot_path={}/\n", root.path().join("whdboot").display()),
        )
        .unwrap();
        let fs_uae = root.path().join("config/fs-uae");
        std::fs::create_dir_all(&fs_uae).unwrap();
        std::fs::write(fs_uae.join("fs-uae.conf"), "amiga_model = A1200\n").unwrap();
        let program = root.path().join("Amiberry-8.5.0-x86_64.AppImage");
        crate::arcade_mame_probe::tests::write_script(&program, "#!/bin/sh\nexit 0\n");
        launch_readiness_page::amiga_boot::use_roots(AmigaProfileDiscoveryRoots {
            home: root.path().to_path_buf(),
            xdg_config_home: root.path().join("config"),
            xdg_data_home: root.path().join("data"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: vec![(AmigaEmulatorKind::Amiberry, program)],
            known_version_outputs: Default::default(),
        });
        Some(Self {
            path,
            root,
            evidence: selected_evidence_page::SelectedEvidenceState::Ready {
                generation: 1,
                report: Box::new(report),
                hasheous: selected_evidence_page::HasheousState::Idle,
            },
            readiness: EmulatorReadinessState::default(),
        })
    }

    fn input(&self) -> launch_readiness_page::LaunchReadinessInput {
        ReadinessSources {
            readiness: &self.readiness,
            evidence: &self.evidence,
            focused: Some(&self.path),
            cheat_workflow: &None,
            database_snapshot: None,
            database_generation: 0,
            freshness_for: &|_, _| archivefs_core::launch::EvidenceFreshness::Current,
            member_path: &|_| None,
            is_scummvm_folder: &|_| false,
            // Asked as Blue asks it, with the kind the library has for the file.
            loose_ref: &|path| {
                let lha = path.extension().is_some_and(|end| end == "lha");
                media_checks::loose_content(
                    if lha {
                        archivefs_core::ArchiveKind::Lha
                    } else {
                        archivefs_core::ArchiveKind::DirectGameImage
                    },
                    path,
                )
            },
            is_arcade_set_directory: &|_| false,
            platform_hint: &|_| Some("Amiga".into()),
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
}

fn amiberry(input: &launch_readiness_page::LaunchReadinessInput) -> Option<LaunchCandidate> {
    candidate_of("amiberry", input)
}

fn candidate_of(
    emulator: &str,
    input: &launch_readiness_page::LaunchReadinessInput,
) -> Option<LaunchCandidate> {
    let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = input else {
        return None;
    };
    plan.candidates
        .iter()
        .find(|candidate| {
            matches!(
                candidate.target,
                LaunchTarget::Standalone { adapter_id, .. } if adapter_id == emulator
            )
        })
        .cloned()
}

/// Blue said "no emulator is set up" of every such game, with Amiberry there.
#[test]
fn a_packed_whdload_game_has_its_amiberry_without_a_live_record() {
    let Some(game) = Game::new() else {
        return;
    };
    let _worker = crate::storage_gate::as_worker();
    let candidate = amiberry(&game.input()).expect("Amiberry is offered for the game");
    assert_eq!(candidate.readiness, LaunchReadiness::Blocked);
    assert!(
        candidate.blockers.iter().any(|blocker| {
            blocker.kind == LaunchBlockerKind::WhdloadHelperMissing
                && blocker.detail.contains("helper program WHDLoad")
        }),
        "{:?}",
        candidate.blockers
    );
    assert!(game.root.path().join("whdboot").is_dir());
}

/// The window's thread is told "checking" until the package has answered, and
/// never that there is no emulator.
#[test]
fn while_the_package_is_looked_into_the_window_says_checking() {
    let Some(game) = Game::new() else {
        return;
    };
    let window = egui::Context::default();
    crate::emulator_setup::media_checks::poll(&window);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut waited = 0;
    loop {
        let input = game.input();
        if let Some(candidate) = amiberry(&input) {
            // The Amiga files are looked for in the background too.
            if candidate
                .blockers
                .iter()
                .any(|blocker| blocker.kind == LaunchBlockerKind::WhdloadHelperMissing)
            {
                break;
            }
        } else {
            assert!(
                matches!(
                    input,
                    launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded
                ),
                "said something before anything was known"
            );
            waited += 1;
        }
        assert!(Instant::now() < deadline, "no answer for the package");
        std::thread::sleep(Duration::from_millis(20));
        crate::emulator_setup::media_checks::poll(&window);
    }
    assert!(waited > 0);
}

/// The first moment: the worker has not answered yet. The card says it is
/// still checking and nothing starts (the route is blocked), never a start on
/// a guess; the same input, once the worker has answered, says the program is
/// gone (the test above).
#[test]
fn before_the_worker_has_answered_the_chosen_program_is_still_checked_and_nothing_starts() {
    use archivefs_core::emulator_install_choice::{Choice, set_in_memory_for_test};
    let Some(game) = Game::new() else {
        return;
    };
    let _worker = crate::storage_gate::as_worker();
    launch_readiness_page::amiga_boot::use_roots(AmigaProfileDiscoveryRoots {
        home: game.root.path().to_path_buf(),
        xdg_config_home: game.root.path().join("config"),
        xdg_data_home: game.root.path().join("data"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
    });
    crate::emulator_setup::chosen_copy::FIRST_MOMENT.set(true);
    let gone = game.root.path().join("Amiberry-gone.AppImage");
    set_in_memory_for_test("Amiberry", Some(Choice::Path { path: gone }));
    let input = game.input();
    set_in_memory_for_test("Amiberry", None);
    crate::emulator_setup::chosen_copy::FIRST_MOMENT.set(false);
    let candidate = candidate_of("amiberry", &input).expect("the emulator is named");
    assert_eq!(candidate.readiness, LaunchReadiness::Blocked);
    assert!(
        candidate
            .blockers
            .iter()
            .any(|blocker| blocker.detail.contains("still checking the Amiberry")),
        "{:?}",
        candidate.blockers
    );
}

/// A program the player chose and that has gone is named as that, not as
/// "none found" or "no choice".
#[test]
fn a_chosen_program_that_has_gone_is_all_that_is_said_of_its_emulator() {
    use archivefs_core::emulator_install_choice::{Choice, set_in_memory_for_test};
    let Some(game) = Game::new() else {
        return;
    };
    let _worker = crate::storage_gate::as_worker();
    launch_readiness_page::amiga_boot::use_roots(AmigaProfileDiscoveryRoots {
        home: game.root.path().to_path_buf(),
        xdg_config_home: game.root.path().join("config"),
        xdg_data_home: game.root.path().join("data"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
    });
    // What the computer has on its own PATH (FS-UAE in /usr/bin, say) is
    // shut out, so the test proves the same on every computer. A made-up
    // other copy is not offered here: the worker that looks for the programs
    // cannot see a test's in-memory choice, so it would not know which copy
    // was chosen (the real app's choices are global). That a gone chosen
    // program leaves no other copy found is
    // `amiga_chosen_tests::a_chosen_program_that_is_gone_is_named_and_no_other_takes_its_place`.
    {
        let _search = archivefs_core::patch_manager::search_path_for_test(Vec::new());
        // The set-ups found stand until asked for again.
        launch_readiness_page::amiga_boot::look_again();
        for (saved_under, adapter) in [("Amiberry", "amiberry"), ("FS-UAE", "fsuae")] {
            let gone = game
                .root
                .path()
                .join(format!("{saved_under}-gone.AppImage"));
            set_in_memory_for_test(saved_under, Some(Choice::Path { path: gone.clone() }));
            let input = game.input();
            set_in_memory_for_test(saved_under, None);
            let candidate = candidate_of(adapter, &input).expect("the emulator is named");
            assert_eq!(candidate.readiness, LaunchReadiness::Blocked, "{adapter}");
            assert!(!candidate.blockers.is_empty(), "{adapter}");
            for blocker in &candidate.blockers {
                assert_eq!(
                    blocker.kind,
                    LaunchBlockerKind::ProfileIneligible,
                    "{adapter}: {}",
                    blocker.detail
                );
                assert!(
                    crate::emulator_setup::chosen_copy::is_refusal(&blocker.detail)
                        && blocker.detail.contains(&gone.display().to_string()),
                    "{adapter}: {}",
                    blocker.detail
                );
            }
        }
    }
}

/// A chosen FS-UAE that has gone holds the game with the chosen program's own
/// sentence (never "no start-up set", never another emulator on its own); an
/// FS-UAE that is there but has no WHDLoad start-up set still says so.
#[test]
fn a_gone_fs_uae_holds_the_game_and_one_that_is_there_still_names_its_helper_set() {
    use archivefs_core::emulator_install_choice::{Choice, set_in_memory_for_test};
    let Some(game) = Game::new() else {
        return;
    };
    let _worker = crate::storage_gate::as_worker();
    launch_readiness_page::amiga_boot::use_roots(AmigaProfileDiscoveryRoots {
        home: game.root.path().to_path_buf(),
        xdg_config_home: game.root.path().join("config"),
        xdg_data_home: game.root.path().join("data"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
    });
    // Nothing chosen: a made-up FS-UAE of its own (never what the computer
    // has installed) is there but has no WHDLoad start-up set, and says so.
    let programs = game.root.path().join("made-up-programs");
    std::fs::create_dir_all(&programs).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let program = programs.join("fs-uae");
        std::fs::write(&program, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    set_in_memory_for_test("FS-UAE", None);
    let plain = {
        let _search = archivefs_core::patch_manager::search_path_for_test(vec![programs]);
        launch_readiness_page::amiga_boot::look_again();
        game.input()
    };
    let candidate = candidate_of("fsuae", &plain).expect("FS-UAE is named");
    assert!(
        candidate
            .blockers
            .iter()
            .any(|blocker| blocker.kind == LaunchBlockerKind::WhdloadHelperMissing),
        "{:?}",
        candidate.blockers
    );
    // The chosen FS-UAE has gone and no other copy is found (the worker that
    // looks cannot see a test's in-memory choice, so none is offered here).
    let _search = archivefs_core::patch_manager::search_path_for_test(Vec::new());
    launch_readiness_page::amiga_boot::look_again();
    // The game is held with that program's sentence.
    let gone = game.root.path().join("FS-UAE-gone.AppImage");
    set_in_memory_for_test("FS-UAE", Some(Choice::Path { path: gone.clone() }));
    let input = game.input();
    set_in_memory_for_test("FS-UAE", None);
    let candidate = candidate_of("fsuae", &input).expect("FS-UAE is named");
    assert!(
        candidate
            .blockers
            .iter()
            .all(|blocker| blocker.kind != LaunchBlockerKind::WhdloadHelperMissing),
        "{:?}",
        candidate.blockers
    );
    let held = card(&input).held_choice.expect("the game is held");
    assert!(
        held.line.contains("FS-UAE") && !held.line.contains("start-up set"),
        "{}",
        held.line
    );
}

/// The same for the other emulator: a chosen Amiberry that has gone holds the
/// game with the chosen program's own sentence, and nothing else starts by
/// itself in its place (the game is not left to FS-UAE, nor to the helper
/// message of an Amiberry that is not there).
#[test]
fn a_gone_amiberry_holds_the_game_and_nothing_else_starts_in_its_place() {
    use archivefs_core::emulator_install_choice::{Choice, set_in_memory_for_test};
    let Some(game) = Game::new() else {
        return;
    };
    let _worker = crate::storage_gate::as_worker();
    launch_readiness_page::amiga_boot::use_roots(AmigaProfileDiscoveryRoots {
        home: game.root.path().to_path_buf(),
        xdg_config_home: game.root.path().join("config"),
        xdg_data_home: game.root.path().join("data"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: Default::default(),
    });
    // What the computer has on its own PATH is shut out, so the test proves
    // the same on every computer.
    let _search = archivefs_core::patch_manager::search_path_for_test(Vec::new());
    launch_readiness_page::amiga_boot::look_again();
    let gone = game.root.path().join("Amiberry-gone.AppImage");
    set_in_memory_for_test("Amiberry", Some(Choice::Path { path: gone.clone() }));
    let input = game.input();
    set_in_memory_for_test("Amiberry", None);
    assert_eq!(plays(&input), None, "nothing starts by itself");
    let candidate = candidate_of("amiberry", &input).expect("Amiberry is named");
    assert!(
        candidate
            .blockers
            .iter()
            .all(|blocker| blocker.kind != LaunchBlockerKind::WhdloadHelperMissing),
        "{:?}",
        candidate.blockers
    );
    let held = card(&input).held_choice.expect("the game is held");
    assert!(
        held.line.contains("Amiberry") && !held.line.contains("helper program"),
        "{}",
        held.line
    );
    // Nobody chosen: as before, the card still says what Amiberry lacks.
    set_in_memory_for_test("Amiberry", None);
    launch_readiness_page::amiga_boot::look_again();
    let plain = game.input();
    assert_eq!(card(&plain).held_choice, None);
}

/// One healthy floppy image on a made-up computer with FS-UAE and Amiberry.
struct Floppy {
    game: Game,
    roots: AmigaProfileDiscoveryRoots,
    fs_uae: PathBuf,
    amiberry: PathBuf,
}

impl Floppy {
    /// `amiberry_set_up`: whether Amiberry has a saved configuration that can
    /// start a floppy. Without one it is there and can start none.
    fn new(amiberry_set_up: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let place = |name: &str| root.path().join(name);
        // The ordinary places for settings and programs, nothing set by hand.
        for folder in [
            "Amiga",
            "config/fs-uae",
            "config/amiberry/configs",
            "home/Applications",
        ] {
            std::fs::create_dir_all(place(folder)).unwrap();
        }
        let path = place("Amiga/SunnyQuest.adf");
        let mut floppy = vec![0_u8; 901_120];
        floppy[..4].copy_from_slice(b"DOS\0");
        std::fs::write(&path, floppy).unwrap();
        let rom = place("made-up.rom");
        std::fs::write(&rom, b"not a real ROM").unwrap();
        std::fs::write(
            place("config/fs-uae/fs-uae.conf"),
            format!("amiga_model = A500\nkickstart_file = {}\n", rom.display()),
        )
        .unwrap();
        std::fs::write(place("config/amiberry/amiberry.conf"), "").unwrap();
        if amiberry_set_up {
            std::fs::write(
                place("config/amiberry/configs/A500.uae"),
                format!(
                    "config_description=A500\nchipset_compatible=A500\nkickstart_rom_file={}\njoyport1=joy0\n",
                    rom.display()
                ),
            )
            .unwrap();
        }
        let (fs_uae, amiberry) = (
            place("home/Applications/fs-uae"),
            place("home/Applications/Amiberry.AppImage"),
        );
        for program in [&fs_uae, &amiberry] {
            crate::arcade_mame_probe::tests::write_script(program, "#!/bin/sh\nexit 0\n");
        }
        let roots = AmigaProfileDiscoveryRoots {
            home: place("home"),
            xdg_config_home: place("config"),
            xdg_data_home: place("data"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: Default::default(),
        };
        let report =
            selected_evidence_page::gather_selected_evidence_fast(&path, Some("Amiga")).unwrap();
        Self {
            game: Game {
                root,
                path,
                evidence: selected_evidence_page::SelectedEvidenceState::Ready {
                    generation: 1,
                    report: Box::new(report),
                    hasheous: selected_evidence_page::HasheousState::Idle,
                },
                readiness: EmulatorReadinessState::default(),
            },
            roots,
            fs_uae,
            amiberry,
        }
    }

    /// The page's answer, with the disk known to a catalogue or to none and,
    /// if given, `(emulator, program)` picked as the copy in Emulator Setup.
    fn input(
        &self,
        known: bool,
        copy: Option<(&str, &Path)>,
    ) -> launch_readiness_page::LaunchReadinessInput {
        use archivefs_core::dat::amiga_adf_identity::{AmigaAdfLaunchIdentity, StandaloneEvidence};
        use archivefs_core::emulator_install_choice::{Choice, set_in_memory_for_test};
        let identity = known.then(|| AmigaAdfLaunchIdentity {
            game_key: "adf-sha1:00".into(),
            source_id: "tosec-amiga".into(),
            source_revision: "2026-10-01".into(),
            catalogue_sha256: "0".repeat(64),
            entry_name: "Sunny Quest (1988)(Made Up)(Disk 1 of 1)".into(),
            matched_algorithm: "SHA-1".into(),
            matched_value: "00".into(),
            standalone: StandaloneEvidence::TosecSingleMedium,
        });
        let _worker = crate::storage_gate::as_worker();
        let computer = &crate::emulator_setup::amiga_adf::TEST_COMPUTER;
        let database = self.game.root.path().join("no-library.sqlite3");
        let mut roots = self.roots.clone();
        if let Some((emulator, program)) = copy {
            let path = program.to_path_buf();
            // A picked program is looked at wherever it is.
            let kind = if emulator == "Amiberry" {
                AmigaEmulatorKind::Amiberry
            } else {
                AmigaEmulatorKind::FsUae
            };
            roots.explicit_executables.push((kind, path.clone()));
            set_in_memory_for_test(emulator, Some(Choice::Path { path }));
        }
        computer.set(Some((roots, database, identity)));
        let input = self.game.input();
        if let Some((emulator, _)) = copy {
            set_in_memory_for_test(emulator, None);
        }
        computer.set(None);
        input
    }

    /// Chooses Amiberry with the page's own choice, for this game or for
    /// every Amiga game.
    fn choose_amiberry(
        &mut self,
        input: &launch_readiness_page::LaunchReadinessInput,
        for_this_game: bool,
    ) {
        use archivefs_core::launch::launch_choice::{LaunchPreference, launch_option_id};
        let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = input else {
            panic!("no plan");
        };
        let option = launch_option_id(&amiberry(input).expect("Amiberry is named").target);
        let system = plan.platform_id.as_deref().unwrap();
        self.game.readiness.launch_choices.preferences = Ok(vec![if for_this_game {
            LaunchPreference::game(system, plan.game_key.as_deref().unwrap(), &option)
        } else {
            LaunchPreference::system(system, &option)
        }]);
    }
}

/// The emulator Play starts by itself.
fn plays(input: &launch_readiness_page::LaunchReadinessInput) -> Option<&'static str> {
    use archivefs_core::launch::CandidatePreference as P;
    let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = input else {
        return None;
    };
    plan.candidates.iter().find_map(
        |candidate| match (&candidate.target, candidate.preference) {
            (LaunchTarget::Standalone { adapter_id, .. }, P::SoleEligible | P::Remembered)
                if candidate.readiness != LaunchReadiness::Blocked =>
            {
                Some(*adapter_id)
            }
            _ => None,
        },
    )
}

fn card(
    input: &launch_readiness_page::LaunchReadinessInput,
) -> crate::gui_v2::launch_readiness_summary::GameReadinessSummary {
    use crate::gui_v2::launch_readiness_summary::{ReadinessFreshness, project};
    project(input, ReadinessFreshness::Current)
}

/// Blue has no live library record: FS-UAE is offered from the library row's
/// system alone, and plays while nothing is chosen, with Amiberry beside it.
#[test]
fn a_floppy_plays_with_fs_uae_when_nothing_is_chosen() {
    for known in [false, true] {
        let input = Floppy::new(true).input(known, None);
        assert_eq!(plays(&input), Some("fsuae"), "known: {known}");
        let amiberry = amiberry(&input).expect("Amiberry is offered too");
        assert_ne!(amiberry.readiness, LaunchReadiness::Blocked, "{amiberry:?}");
        let card = card(&input);
        assert_eq!(card.held_choice, None);
        assert_eq!(card.chosen_copy_aside, None);
    }
}

/// Picking a copy in Emulator Setup says which Amiberry (or FS-UAE), never
/// that Amiga games should start with it. A picked Amiberry that can't start
/// the floppy is named with its own reason and what to do.
#[test]
fn a_picked_copy_alone_does_not_change_what_plays_a_floppy() {
    for known in [false, true] {
        let floppy = Floppy::new(true);
        let input = floppy.input(known, Some(("Amiberry", &floppy.amiberry)));
        assert_eq!(plays(&input), Some("fsuae"), "known: {known}");
        assert_eq!(card(&input).held_choice, None);

        let input = floppy.input(known, Some(("FS-UAE", &floppy.fs_uae)));
        assert_eq!(plays(&input), Some("fsuae"), "known: {known}");
        assert_eq!(card(&input).held_choice, None);

        let floppy = Floppy::new(false);
        let input = floppy.input(known, Some(("Amiberry", &floppy.amiberry)));
        assert_eq!(plays(&input), Some("fsuae"), "known: {known}");
        let card = card(&input);
        assert_eq!(card.held_choice, None);
        assert_eq!(
            card.chosen_copy_aside.map(|aside| aside.line).as_deref(),
            Some(
                "FS-UAE plays this game. The Amiberry you picked in Emulator Setup can't start it yet: \
                 No Amiberry .uae profile was found. In Amiberry, set up an ordinary Amiga with \
                 your Kickstart and save it as a configuration, then check again."
            ),
            "known: {known}"
        );
    }
}

/// Amiberry chosen for the game or for Amiga is what Play starts, also for a
/// disk no catalogue knows.
#[test]
fn amiberry_chosen_for_a_floppy_or_for_amiga_is_used() {
    for known in [false, true] {
        for for_this_game in [false, true] {
            let mut floppy = Floppy::new(true);
            let before = floppy.input(known, None);
            floppy.choose_amiberry(&before, for_this_game);
            let input = floppy.input(known, None);
            assert_eq!(
                plays(&input),
                Some("amiberry"),
                "known: {known}, this game: {for_this_game}"
            );
            assert_eq!(card(&input).held_choice, None);
        }
    }
}

/// Where the chosen Amiberry can't start the disk, nothing else starts by
/// itself: the game is held, FS-UAE only as its own "Play once" button.
#[test]
fn a_floppy_is_held_when_the_chosen_amiberry_cannot_start_it() {
    for known in [false, true] {
        for for_this_game in [false, true] {
            for copy_picked in [false, true] {
                let mut floppy = Floppy::new(false);
                let copy = floppy.amiberry.clone();
                let copy = copy_picked.then_some(("Amiberry", copy.as_path()));
                let before = floppy.input(known, copy);
                floppy.choose_amiberry(&before, for_this_game);
                let input = floppy.input(known, copy);
                let case = format!("{known} {for_this_game} {copy_picked}");
                assert_eq!(plays(&input), None, "{case}");
                let held = card(&input).held_choice.expect("the game is held");
                assert_eq!(
                    held.play_once.map(|(label, _)| label).as_deref(),
                    Some("Play once using FS-UAE"),
                    "{case}"
                );
                // The real reason, in the words of the card of a game FS-UAE
                // plays, whichever way Amiberry was chosen.
                assert!(
                    held.line.contains(
                        "No Amiberry .uae profile was found. In Amiberry, set up an ordinary \
                         Amiga with your Kickstart and save it as a configuration, then check \
                         again."
                    ) && !held.line.contains("never been opened")
                        && !held.line.contains("plays them")
                        && !held.line.contains('/'),
                    "{case}: {}",
                    held.line
                );
                // Put right in Amiberry itself, so the button checks again.
                use crate::gui_v2::launch_readiness_summary::{ReadinessAction, setup_card_for};
                assert_eq!(
                    held.fixes,
                    [(ReadinessAction::RecheckReadiness, "Check again".to_owned())],
                    "{case}"
                );
                assert_eq!(held.name.as_deref(), Some("Amiberry"), "{case}");
                // Emulator Setup opens at the chosen emulator, not at the top.
                assert_eq!(setup_card_for(&input), Some("amiberry"), "{case}");
            }
        }
    }
}
