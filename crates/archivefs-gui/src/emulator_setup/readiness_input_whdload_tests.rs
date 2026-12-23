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

/// One floppy image that no catalogue knows: FS-UAE is offered for it from
/// the library row's system alone, as Blue has it.
#[test]
fn an_unknown_floppy_image_has_its_fs_uae_without_a_live_record() {
    let root = tempfile::tempdir().unwrap();
    let place = |name: &str| root.path().join(name);
    for folder in ["Amiga", "fs-uae", "bin"] {
        std::fs::create_dir(place(folder)).unwrap();
    }
    let path = place("Amiga/SunnyQuest.adf");
    let mut floppy = vec![0_u8; 901_120];
    floppy[..4].copy_from_slice(b"DOS\0");
    std::fs::write(&path, floppy).unwrap();
    std::fs::write(place("made-up.rom"), b"not a real ROM").unwrap();
    std::fs::write(
        place("fs-uae/fs-uae.conf"),
        format!(
            "amiga_model = A500\nkickstart_file = {}\n",
            place("made-up.rom").display()
        ),
    )
    .unwrap();
    let program = place("bin/fs-uae");
    crate::arcade_mame_probe::tests::write_script(&program, "#!/bin/sh\nexit 0\n");
    let roots = AmigaProfileDiscoveryRoots {
        home: place("home"),
        xdg_config_home: place("config"),
        xdg_data_home: place("data"),
        explicit_configuration_roots: vec![(AmigaEmulatorKind::FsUae, place("fs-uae"))],
        portable_configuration_roots: Vec::new(),
        explicit_executables: vec![(AmigaEmulatorKind::FsUae, program)],
        known_version_outputs: Default::default(),
    };
    let report =
        selected_evidence_page::gather_selected_evidence_fast(&path, Some("Amiga")).unwrap();
    let database = place("no-library.sqlite3");
    let game = Game {
        root,
        path,
        evidence: selected_evidence_page::SelectedEvidenceState::Ready {
            generation: 1,
            report: Box::new(report),
            hasheous: selected_evidence_page::HasheousState::Idle,
        },
        readiness: EmulatorReadinessState::default(),
    };
    let _worker = crate::storage_gate::as_worker();
    let computer = &crate::emulator_setup::amiga_adf::UNKNOWN_TO_CATALOGUES;
    computer.set(Some((roots, database)));
    let input = game.input();
    computer.set(None);
    let candidate = candidate_of("fsuae", &input).expect("FS-UAE is offered for the disk");
    assert_ne!(
        candidate.readiness,
        LaunchReadiness::Blocked,
        "{:?}",
        candidate.blockers
    );
}
