use super::*;
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use AmigaCheckKind as K;
use AmigaCheckState::{Blocked, Ready, Warning};

fn profile(emulator: AmigaEmulatorKind, model: Option<&str>) -> AmigaProfileFacts {
    AmigaProfileFacts {
        emulator,
        profile_id: format!("{emulator:?}"),
        eligible: true,
        executable_found: true,
        kickstart: AmigaKickstartState::PresentUnverified,
        machine_model: model.map(str::to_owned),
        chipset: None,
        whdload_support_present: true,
    }
}

fn env(profiles: Vec<AmigaProfileFacts>) -> AmigaEnvironmentFacts {
    AmigaEnvironmentFacts {
        profiles,
        discovery_available: true,
        whdload: None,
        adf_identity: None,
        chosen_trouble: Vec::new(),
    }
}

fn slave(aga: bool) -> WhdloadPackageFacts {
    WhdloadPackageFacts::Slaves(vec![WhdloadSlaveFacts {
        member_path: "Game/Game.Slave".into(),
        requires_aga: aga,
        requires_68020: aga,
    }])
}

fn state(readiness: &AmigaGameReadiness, kind: AmigaCheckKind) -> AmigaCheckState {
    readiness
        .check(kind)
        .unwrap_or_else(|| panic!("{kind:?} row"))
        .state
}

const AMIGA: AmigaCdMachine = AmigaCdMachine::OrdinaryAmiga;

#[test]
fn formats_are_distinct_and_platform_decides_the_machine() {
    let kinds: Vec<_> = [
        "a.adf", "a.adz", "a.dms", "a.ipf", "a.hfe", "a.hdf", "a.lha", "a.cue", "a.zip",
    ]
    .iter()
    .map(|name| AmigaMediaKind::from_path(Path::new(name)))
    .collect();
    let mut unique = kinds.clone();
    unique.dedup();
    assert_eq!(unique.len(), kinds.len());
    assert_eq!(machine_for_platform("Amiga"), Some(AMIGA));
    assert_eq!(
        machine_for_platform("AmigaCD32"),
        Some(AmigaCdMachine::Cd32)
    );
    assert_eq!(
        machine_for_platform("Commodore CDTV"),
        Some(AmigaCdMachine::Cdtv)
    );
    assert_eq!(machine_for_platform("Atari ST"), None);
}

#[test]
fn ready_whdload_package_routes_to_the_existing_launch_card_only() {
    let mut facts = env(vec![profile(AmigaEmulatorKind::FsUae, Some("A1200"))]);
    facts.whdload = Some(slave(true));
    let readiness = assess_amiga_game(AMIGA, Path::new("/g/Game.lha"), false, None, Some(&facts));
    for kind in [
        K::Media,
        K::Emulator,
        K::Machine,
        K::Kickstart,
        K::Whdload,
        K::Play,
    ] {
        assert_eq!(state(&readiness, kind), Ready, "{kind:?}");
    }
    assert!(readiness.launch_route_exists);
    // Trainer choices are never described as active at launch.
    let trainers = readiness.check(K::Trainers).unwrap();
    assert!(trainers.detail.contains("not passed"));
    assert_eq!(trainers.route, Some(AmigaFixRoute::Trainers));
}

#[test]
fn direct_floppy_images_never_get_a_launch_route() {
    let facts = env(vec![profile(AmigaEmulatorKind::FsUae, Some("A500"))]);
    for name in ["a.adf", "a.adz", "a.dms", "a.ipf", "a.hdf"] {
        let readiness = assess_amiga_game(AMIGA, Path::new(name), false, None, Some(&facts));
        assert!(!readiness.launch_route_exists, "{name}");
        let play = readiness.check(K::Play).unwrap();
        assert_eq!(play.state, Blocked, "{name}");
        assert!(
            name == "a.adf" || play.detail.contains("Only WHDLoad packages"),
            "{name}"
        );
    }
}

#[test]
fn wrong_machine_is_blocked_with_the_configured_model_named() {
    // A CD32-configured emulator cannot run an ordinary Amiga floppy game.
    let facts = env(vec![profile(AmigaEmulatorKind::Amiberry, Some("CD32"))]);
    let readiness = assess_amiga_game(AMIGA, Path::new("a.adf"), false, None, Some(&facts));
    let machine = readiness.check(K::Machine).unwrap();
    assert_eq!(machine.state, Blocked);
    assert!(machine.detail.contains("Wrong machine"));
    assert!(machine.detail.contains("CD32"));

    // An AGA Slave on an A500 profile is also the wrong machine.
    let mut facts = env(vec![profile(AmigaEmulatorKind::FsUae, Some("A500"))]);
    facts.whdload = Some(slave(true));
    let readiness = assess_amiga_game(AMIGA, Path::new("a.lha"), false, None, Some(&facts));
    assert_eq!(state(&readiness, K::Machine), Blocked);
    assert!(!readiness.launch_route_exists);
}

#[test]
fn an_unnamed_model_is_a_warning_not_a_claim() {
    let facts = env(vec![profile(AmigaEmulatorKind::FsUae, None)]);
    let readiness = assess_amiga_game(AMIGA, Path::new("a.adf"), false, None, Some(&facts));
    assert_eq!(state(&readiness, K::Machine), Warning);
}

#[test]
fn missing_or_unconfigured_kickstart_blocks_and_links_to_firmware() {
    for kickstart in [
        AmigaKickstartState::Missing,
        AmigaKickstartState::NotConfigured,
        AmigaKickstartState::Unreadable,
    ] {
        let mut fsuae = profile(AmigaEmulatorKind::FsUae, Some("A1200"));
        fsuae.kickstart = kickstart;
        let mut facts = env(vec![fsuae]);
        facts.whdload = Some(slave(false));
        let readiness = assess_amiga_game(AMIGA, Path::new("a.lha"), false, None, Some(&facts));
        let row = readiness.check(K::Kickstart).unwrap();
        assert_eq!(row.state, Blocked, "{kickstart:?}");
        assert_eq!(row.route, Some(AmigaFixRoute::Firmware));
        assert_eq!(state(&readiness, K::Play), Blocked);
        assert!(!readiness.launch_route_exists);
    }
}

#[test]
fn no_emulator_routes_to_setup_and_skips_machine_rows() {
    let readiness = assess_amiga_game(AMIGA, Path::new("a.adf"), false, None, Some(&env(vec![])));
    let row = readiness.check(K::Emulator).unwrap();
    assert_eq!(row.state, Blocked);
    assert_eq!(row.route, Some(AmigaFixRoute::EmulatorSetup));
    assert!(readiness.check(K::Machine).is_none());

    let mut missing_binary = profile(AmigaEmulatorKind::FsUae, Some("A500"));
    missing_binary.executable_found = false;
    let readiness = assess_amiga_game(
        AMIGA,
        Path::new("a.adf"),
        false,
        None,
        Some(&env(vec![missing_binary])),
    );
    assert_eq!(state(&readiness, K::Emulator), Blocked);
}

#[test]
fn incomplete_or_unverified_disk_sets_are_reported_honestly() {
    let facts = env(vec![profile(AmigaEmulatorKind::FsUae, Some("A500"))]);
    let incomplete = AmigaDiskSetFacts {
        count: 3,
        order_verified: false,
        problems: 1,
        missing: 0,
        this_disk_unavailable: false,
    };
    let readiness = assess_amiga_game(
        AMIGA,
        Path::new("d1.adf"),
        false,
        Some(incomplete),
        Some(&facts),
    );
    let row = readiness.check(K::Disks).unwrap();
    assert_eq!(row.state, Blocked);
    assert_eq!(row.route, Some(AmigaFixRoute::MultiDisk));
    assert_eq!(readiness.disk_count, Some(3));

    let unverified = AmigaDiskSetFacts {
        problems: 0,
        ..incomplete
    };
    let readiness = assess_amiga_game(
        AMIGA,
        Path::new("d1.adf"),
        false,
        Some(unverified),
        Some(&facts),
    );
    assert_eq!(state(&readiness, K::Disks), Warning);

    let verified = AmigaDiskSetFacts {
        order_verified: true,
        ..unverified
    };
    let readiness = assess_amiga_game(
        AMIGA,
        Path::new("d1.adf"),
        false,
        Some(verified),
        Some(&facts),
    );
    let row = readiness.check(K::Disks).unwrap();
    assert_eq!(row.state, Ready);
    // Only what launch really does: no disk list, no swap instructions.
    assert!(
        row.detail.contains("does not start multi-disk Amiga games"),
        "{row:?}"
    );
    assert!(row.detail.contains("no list of the other disks"), "{row:?}");
    assert!(!row.detail.contains("F12"), "{row:?}");
    assert!(
        !row.detail.to_lowercase().contains("change disks"),
        "{row:?}"
    );
    assert_eq!(state(&readiness, K::Play), Blocked);
    // A verified set is still not a launch route for direct floppies.
    assert!(!readiness.launch_route_exists);

    // A disk the topology names as missing blocks the row, even when only
    // one disk of the set is present.
    for count in [1, 2] {
        let gap = AmigaDiskSetFacts {
            count,
            order_verified: false,
            problems: 0,
            missing: 1,
            this_disk_unavailable: false,
        };
        let readiness =
            assess_amiga_game(AMIGA, Path::new("d1.adf"), false, Some(gap), Some(&facts));
        let row = readiness.check(K::Disks).unwrap();
        assert_eq!(row.state, Blocked, "{count}: {row:?}");
        assert!(
            row.detail
                .contains("1 of this game's disks appears to be missing"),
            "{row:?}"
        );
        assert_eq!(row.route, Some(AmigaFixRoute::MultiDisk));
        assert!(!readiness.launch_route_exists);
    }

    // A filename disk number never overrides a DAT-proven single-disk ADF:
    // the row warns, and Play is not blocked by it.
    let mut verified_env = env(vec![profile(AmigaEmulatorKind::FsUae, Some("A500"))]);
    verified_env.adf_identity = Some(Ok("Game (1990)(Publisher)".into()));
    let lone = AmigaDiskSetFacts {
        count: 1,
        order_verified: false,
        problems: 0,
        missing: 2,
        this_disk_unavailable: false,
    };
    let readiness = assess_amiga_game(
        AMIGA,
        Path::new("Game (Disk 1 of 3).adf"),
        false,
        Some(lone),
        Some(&verified_env),
    );
    let without = assess_amiga_game(
        AMIGA,
        Path::new("Game (Disk 1 of 3).adf"),
        false,
        None,
        Some(&verified_env),
    );
    assert_eq!(state(&readiness, K::Disks), Warning);
    assert_eq!(state(&readiness, K::Play), state(&without, K::Play));
    assert_eq!(readiness.launch_route_exists, without.launch_route_exists);
    // Grouped by name with another disk: the gap is about the grouping, so
    // the verified disk's Play claim is still the same as with no grouping.
    let two = AmigaDiskSetFacts { count: 2, ..lone };
    let readiness = assess_amiga_game(
        AMIGA,
        Path::new("Game (Disk 1 of 3).adf"),
        false,
        Some(two),
        Some(&verified_env),
    );
    let row = readiness.check(K::Disks).unwrap();
    assert_eq!(row.state, Warning, "{row:?}");
    assert!(
        row.detail.contains("puts this disk with other disk files"),
        "{row:?}"
    );
    assert!(row.detail.contains("complete single-disk game"), "{row:?}");
    assert_eq!(state(&readiness, K::Play), state(&without, K::Play));
    assert_eq!(readiness.launch_route_exists, without.launch_route_exists);
    // An unavailable sibling is also about the grouping: the DAT-proven disk
    // keeps its Play claim, and the row names both facts.
    for (problems, missing) in [(1, 0), (1, 1)] {
        let sibling = AmigaDiskSetFacts {
            count: 2,
            order_verified: false,
            problems,
            missing,
            this_disk_unavailable: false,
        };
        let readiness = assess_amiga_game(
            AMIGA,
            Path::new("Game (Disk 1 of 3).adf"),
            false,
            Some(sibling),
            Some(&verified_env),
        );
        let row = readiness.check(K::Disks).unwrap();
        assert_eq!(row.state, Warning, "{row:?}");
        assert!(
            row.detail.contains("1 disk file that is not available"),
            "{row:?}"
        );
        assert!(row.detail.contains("complete single-disk game"), "{row:?}");
        assert_eq!(
            missing == 1,
            row.detail.contains("1 more disk is missing"),
            "{row:?}"
        );
        assert_eq!(state(&readiness, K::Play), state(&without, K::Play));
        assert_eq!(readiness.launch_route_exists, without.launch_route_exists);
        // Without DAT proof an unavailable sibling still blocks.
        let readiness = assess_amiga_game(
            AMIGA,
            Path::new("Game (Disk 1 of 3).adf"),
            false,
            Some(sibling),
            Some(&env(vec![profile(AmigaEmulatorKind::FsUae, Some("A500"))])),
        );
        assert_eq!(state(&readiness, K::Disks), Blocked);
        assert_eq!(state(&readiness, K::Play), Blocked);
    }
    // A complete grouping (nothing missing or unavailable) never contradicts
    // the DAT-proven Play claim, whether or not its order is verified.
    for order_verified in [false, true] {
        let complete = AmigaDiskSetFacts {
            count: 2,
            order_verified,
            problems: 0,
            missing: 0,
            this_disk_unavailable: false,
        };
        let readiness = assess_amiga_game(
            AMIGA,
            Path::new("Game (Disk 1 of 2).adf"),
            false,
            Some(complete),
            Some(&verified_env),
        );
        let row = readiness.check(K::Disks).unwrap();
        assert_eq!(row.state, Warning, "{order_verified}: {row:?}");
        assert!(row.detail.contains("complete single-disk game"), "{row:?}");
        assert!(!row.detail.contains("does not start"), "{row:?}");
        assert_eq!(state(&readiness, K::Play), state(&without, K::Play));
    }
    // If this disk's own file is the unavailable one, the DAT proof is not
    // allowed to soften the row.
    let gone = AmigaDiskSetFacts {
        count: 2,
        order_verified: false,
        problems: 1,
        missing: 0,
        this_disk_unavailable: true,
    };
    let readiness = assess_amiga_game(
        AMIGA,
        Path::new("Game (Disk 1 of 2).adf"),
        false,
        Some(gone),
        Some(&verified_env),
    );
    assert_eq!(state(&readiness, K::Disks), Blocked);
    assert_eq!(state(&readiness, K::Play), Blocked);
    // Without DAT proof the same grouping still blocks.
    let readiness = assess_amiga_game(
        AMIGA,
        Path::new("Game (Disk 1 of 3).adf"),
        false,
        Some(two),
        Some(&env(vec![profile(AmigaEmulatorKind::FsUae, Some("A500"))])),
    );
    assert_eq!(state(&readiness, K::Disks), Blocked);
}

#[test]
fn unsupported_damaged_and_packed_media_are_blocked() {
    let facts = env(vec![profile(AmigaEmulatorKind::FsUae, Some("A500"))]);
    for name in ["a.hfe", "a.7z", "a.rar", "a.xyz"] {
        let readiness = assess_amiga_game(AMIGA, Path::new(name), false, None, Some(&facts));
        assert_eq!(state(&readiness, K::Media), Blocked, "{name}");
    }
    // A ZIP of IPF disks is staged privately at Play (never changed), so its
    // format row warns instead of refusing.
    let zipped = assess_amiga_game(AMIGA, Path::new("a.zip"), false, None, Some(&facts));
    assert_eq!(state(&zipped, K::Media), Warning);
    let media = zipped.check(K::Media).unwrap();
    assert!(media.detail.contains("never changed"), "{}", media.detail);
    assert!(
        media
            .detail
            .contains("more than four disks have not been tested"),
        "{}",
        media.detail
    );
    // FS-UAE can start it from its own card: Play points there instead of
    // refusing.
    let play = zipped.check(K::Play).unwrap();
    assert_eq!(play.state, Warning);
    assert_eq!(play.detail, ZIP_PLAY_NOTE);
    let damaged = assess_amiga_game(AMIGA, Path::new("a.adf"), true, None, Some(&facts));
    assert_eq!(state(&damaged, K::Media), Blocked);

    let mut facts = facts;
    facts.whdload = Some(WhdloadPackageFacts::Unreadable("encrypted".into()));
    let readiness = assess_amiga_game(AMIGA, Path::new("a.lha"), false, None, Some(&facts));
    assert_eq!(state(&readiness, K::Whdload), Blocked);
    assert!(!readiness.launch_route_exists);

    facts.whdload = Some(WhdloadPackageFacts::Slaves(vec![
        WhdloadSlaveFacts {
            member_path: "A.Slave".into(),
            requires_aga: false,
            requires_68020: false,
        },
        WhdloadSlaveFacts {
            member_path: "B.Slave".into(),
            requires_aga: false,
            requires_68020: false,
        },
    ]));
    let readiness = assess_amiga_game(AMIGA, Path::new("a.lha"), false, None, Some(&facts));
    assert_eq!(state(&readiness, K::Whdload), Blocked);
}

#[test]
fn cd32_and_cdtv_media_are_never_floppies() {
    let cd32 = AmigaCdMachine::Cd32;
    let facts = env(vec![profile(AmigaEmulatorKind::Amiberry, Some("CD32"))]);
    let readiness = assess_amiga_game(cd32, Path::new("g.cue"), false, None, Some(&facts));
    assert_eq!(state(&readiness, K::Media), Ready);
    assert_eq!(state(&readiness, K::Machine), Ready);
    // The extended ROM is not checked here, so Kickstart is not fully ready.
    assert_eq!(state(&readiness, K::Kickstart), Warning);
    assert!(readiness.check(K::Disks).is_none());
    assert!(!readiness.launch_route_exists);
    assert_eq!(state(&readiness, K::Play), Blocked);

    let readiness = assess_amiga_game(cd32, Path::new("g.adf"), false, None, Some(&facts));
    assert_eq!(state(&readiness, K::Media), Blocked);
    let readiness = assess_amiga_game(AMIGA, Path::new("g.iso"), false, None, Some(&facts));
    assert_eq!(state(&readiness, K::Media), Blocked);
    let readiness = assess_amiga_game(
        AmigaCdMachine::Cdtv,
        Path::new("g.iso"),
        false,
        None,
        Some(&facts),
    );
    assert_eq!(state(&readiness, K::Machine), Blocked);
}

#[test]
fn cd32_zip_is_blocked_without_calling_it_floppy_disks() {
    // Real session 2026-11-12: a CD32 ZIP holding CUE+ISO was described as
    // "a zip of floppy disks". The ZIP is still refused, only truthfully.
    let facts = env(vec![profile(AmigaEmulatorKind::Amiberry, Some("CD32"))]);
    let readiness = assess_amiga_game(
        AmigaCdMachine::Cd32,
        Path::new("Alien Breed Special Edition.zip"),
        false,
        None,
        Some(&facts),
    );
    let media = readiness.check(K::Media).expect("media row");
    assert_eq!(media.state, Blocked);
    assert!(
        !media.detail.to_ascii_lowercase().contains("floppy"),
        "{}",
        media.detail
    );
    assert!(
        media.detail.contains("Extract the disc image"),
        "{}",
        media.detail
    );
    assert!(!readiness.launch_route_exists);
    assert!(!AmigaMediaKind::ZipArchive.label().contains("floppy"));
}

#[test]
fn rows_needing_the_environment_wait_for_it() {
    let readiness = assess_amiga_game(AMIGA, Path::new("a.lha"), false, None, None);
    assert!(readiness.check(K::Emulator).is_none());
    assert!(readiness.check(K::Kickstart).is_none());
    assert_eq!(state(&readiness, K::Whdload), Warning);
}

#[test]
fn observing_reads_profile_files_only_and_changes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let root = config.join("amiberry");
    fs::create_dir_all(&root).unwrap();
    let conf = "amiga_model=A1200\nchipset=AGA\nkickstart_rom_file=kick31.rom\n";
    fs::write(root.join("amiberry.conf"), conf).unwrap();
    fs::write(root.join("kick31.rom"), b"not a verified ROM").unwrap();
    let game = temp.path().join("Game.adf");
    fs::write(&game, vec![0u8; 901_120]).unwrap();
    let roots = AmigaProfileDiscoveryRoots {
        home: temp.path().join("home"),
        xdg_config_home: config,
        xdg_data_home: temp.path().join("data"),
        explicit_configuration_roots: Vec::new(),
        portable_configuration_roots: Vec::new(),
        explicit_executables: Vec::new(),
        known_version_outputs: BTreeMap::new(),
    };
    let before = snapshot(temp.path());
    let facts = observe_amiga_environment(Some(&roots), &game, &AtomicBool::new(false));
    assert_eq!(snapshot(temp.path()), before);
    assert!(facts.discovery_available);
    assert!(facts.whdload.is_none());
    let amiberry = facts
        .profiles
        .iter()
        .find(|profile| profile.emulator == AmigaEmulatorKind::Amiberry)
        .expect("Amiberry profile");
    assert_eq!(amiberry.machine(), Some(AMIGA));
    assert_eq!(amiberry.aga(), Some(true));
    assert_eq!(amiberry.kickstart, AmigaKickstartState::PresentUnverified);

    let none = observe_amiga_environment(None, &game, &AtomicBool::new(false));
    let readiness = assess_amiga_game(AMIGA, &game, false, None, Some(&none));
    assert_eq!(state(&readiness, K::Emulator), Blocked);
}

fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn a_dat_verified_single_disk_adf_gets_a_launch_route_and_others_stay_blocked() {
    let mut facts = env(vec![profile(AmigaEmulatorKind::FsUae, Some("A500"))]);
    let path = Path::new("/g/Speedball.adf");
    facts.adf_identity = Some(Ok("Speedball (1988)(Image Works)(Disk 1 of 1)".into()));
    let readiness = assess_amiga_game(AMIGA, path, false, None, Some(&facts));
    assert!(readiness.launch_route_exists);
    let play = readiness.check(K::Play).unwrap();
    assert_eq!(play.state, Ready);
    assert!(play.detail.contains("Verified by its DAT hash"));

    // The same verified identity cannot lift a blocked Kickstart.
    let mut missing = facts.clone();
    missing.profiles[0].kickstart = AmigaKickstartState::Missing;
    let readiness = assess_amiga_game(AMIGA, path, false, None, Some(&missing));
    assert!(!readiness.launch_route_exists);
    assert_eq!(state(&readiness, K::Play), Blocked);

    // An unproven disk shows core's own reason and stays blocked.
    facts.adf_identity = Some(Err("not marked Disk 1 of 1".into()));
    let readiness = assess_amiga_game(AMIGA, path, false, None, Some(&facts));
    assert!(!readiness.launch_route_exists);
    assert_eq!(
        readiness.check(K::Play).unwrap().detail,
        "not marked Disk 1 of 1"
    );

    // Other formats never borrow an ADF identity.
    facts.adf_identity = Some(Ok("Speedball".into()));
    for name in ["a.adz", "a.dms", "a.ipf", "a.hdf"] {
        let readiness = assess_amiga_game(AMIGA, Path::new(name), false, None, Some(&facts));
        assert!(!readiness.launch_route_exists, "{name}");
    }
    let cd = assess_amiga_game(AmigaCdMachine::Cd32, path, false, None, Some(&facts));
    assert!(!cd.launch_route_exists);
}

#[test]
fn a_chosen_program_that_cannot_be_used_is_named_on_the_card_not_called_missing() {
    let mut facts = env(vec![AmigaProfileFacts {
        executable_found: false,
        ..profile(AmigaEmulatorKind::Amiberry, None)
    }]);
    facts.chosen_trouble = vec![
        "The Amiberry you chose (/a/b.AppImage) cannot be used: it is not there any more.".into(),
    ];
    let readiness = assess_amiga_game(AMIGA, Path::new("/g/Game.lha"), false, None, Some(&facts));
    let emulator = readiness
        .checks
        .iter()
        .find(|check| check.kind == K::Emulator)
        .expect("an emulator check");
    assert_eq!(emulator.state, Blocked);
    assert!(
        emulator.detail.contains("not there any more"),
        "{}",
        emulator.detail
    );
    assert!(!emulator.detail.contains("but not the program itself"));
}

#[test]
fn another_emulator_that_can_run_the_game_never_hides_a_broken_choice() {
    let mut facts = env(vec![
        AmigaProfileFacts {
            executable_found: false,
            ..profile(AmigaEmulatorKind::Amiberry, None)
        },
        profile(AmigaEmulatorKind::FsUae, None),
    ]);
    facts.chosen_trouble = vec![
        "The Amiberry you chose (/a/b.AppImage) cannot be used: it is not there any more.".into(),
    ];
    let readiness = assess_amiga_game(AMIGA, Path::new("/g/Game.lha"), false, None, Some(&facts));
    let emulator = readiness
        .checks
        .iter()
        .find(|check| check.kind == K::Emulator)
        .expect("an emulator check");
    assert_eq!(emulator.state, Warning);
    assert!(
        emulator.detail.contains("FS-UAE found"),
        "{}",
        emulator.detail
    );
    assert!(
        emulator.detail.contains("The Amiberry you chose"),
        "{}",
        emulator.detail
    );
    // With no broken choice the card is the plain "found" it always was.
    facts.chosen_trouble.clear();
    let readiness = assess_amiga_game(AMIGA, Path::new("/g/Game.lha"), false, None, Some(&facts));
    let emulator = readiness
        .checks
        .iter()
        .find(|check| check.kind == K::Emulator)
        .unwrap();
    assert_eq!(emulator.state, Ready);
}

/// A CD32 game on a hard-disk image starts as the Amiga hard disk it is; a
/// CD32 disc, and every other game, starts as what it is listed as.
#[test]
fn only_a_cd32_hard_disk_install_starts_as_an_amiga() {
    for (listed, file, starts) in [
        ("AmigaCD32", "/g/Game_v1.0_CD32.hdf", "Amiga"),
        ("Amiga CD32", "/g/Game_v1.0_CD32.HDF", "Amiga"),
        ("AmigaCD32", "/g/Game.cue", "AmigaCD32"),
        ("AmigaCD32", "/g/Game.zip", "AmigaCD32"),
        ("Commodore CDTV", "/g/Game.hdf", "Commodore CDTV"),
        ("Amiga", "/g/Game.hdf", "Amiga"),
        ("X68000", "/g/Game.hdf", "X68000"),
    ] {
        assert_eq!(
            system_that_starts(listed, Path::new(file)),
            starts,
            "{file}"
        );
    }
}

#[test]
fn the_zip_note_names_both_emulators_and_the_fsuae_menu_not_one_core_only() {
    assert!(ZIP_DISKS_NOTE.contains("With RetroArch (PUAE)"));
    assert!(ZIP_DISKS_NOTE.contains("With FS-UAE the first disk starts in the drive"));
    assert!(ZIP_DISKS_NOTE.contains("press F12"));
    // Not said of every emulator: only RetroArch starts every disk in a drive.
    assert!(
        !ZIP_DISKS_NOTE.starts_with(
            "Play copies this game's disks to a private temporary folder for RetroArch"
        )
    );
}
