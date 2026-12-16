use super::*;
use crate::cheat_finder::cheat_store::{KIND_SET_ONCE, Stage};

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    store: CheatStore,
    game: PathBuf,
    core: PathBuf,
    core_sha: String,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let mut rom = vec![0u8; 0x8000];
    rom[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
    let game = dir.path().join("Sonic.md");
    fs::write(&game, &rom).unwrap();
    let core = dir.path().join("genesis_plus_gx_libretro.so");
    fs::write(&core, b"a core").unwrap();
    let core_sha = file_sha256(&core).unwrap();
    let root = dir.path().join("cheat-workshop");
    let store = CheatStore::open(&root).unwrap();
    Fixture {
        _dir: dir,
        root,
        store,
        game,
        core,
        core_sha,
    }
}

fn clock(f: &Fixture, name: &str, kind: &str) -> SavedCheat {
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        description: String::new(),
        stage: Stage::BehaviourVerified,
        evidence: "seen".into(),
        profile: "mega-drive-genesis-plus-gx".into(),
        region: "work RAM".into(),
        address: 0xfffe24,
        ty: "u8".into(),
        value: 5,
        kind: kind.into(),
        enabled: false,
        core_sha256: f.core_sha.clone(),
        saved_at: 1,
        carried: None,
        also_verified: Vec::new(),
        more: Vec::new(),
    }
}

fn add_on(f: &Fixture, c: &SavedCheat) {
    let key = GameKey::of_file(&f.game).unwrap();
    f.store.add(&key, c.clone()).unwrap();
    f.store.set_enabled(&key, &c.id, true).unwrap();
}

fn run(f: &Fixture, stem: &str) -> Option<PlayCheats> {
    prepare(&f.store, &f.root, &f.game, stem, &f.core).unwrap()
}

#[test]
fn nothing_on_is_a_plain_play_and_writes_nothing() {
    let f = fixture();
    let key = GameKey::of_file(&f.game).unwrap();
    f.store
        .add(&key, clock(&f, "Clock hold", KIND_FREEZE))
        .unwrap();
    assert_eq!(
        run(&f, "genesis_plus_gx"),
        None,
        "saved but off: plain Play"
    );
    assert!(!f.root.join("play").exists());
}

#[test]
fn with_nothing_on_the_cheats_that_fit_are_ready_and_start_off() {
    let f = fixture();
    let ready = |stem: &str| {
        prepare_with(
            &f.store,
            &f.root,
            &f.game,
            stem,
            &f.core,
            None,
            WhenNoneOn::Ready,
        )
        .unwrap()
        .unwrap()
    };
    let key = GameKey::of_file(&f.game).unwrap();
    let mut other = clock(&f, "Another build's", KIND_FREEZE);
    other.core_sha256 = "0".repeat(64);
    f.store.add(&key, other).unwrap();
    // Nothing fits: no cheat file, and no words about a cheat nobody asked for.
    let play = ready("genesis_plus_gx");
    assert_eq!((play.source, play.live.len()), (None, 0));
    assert!(play.left_out.is_empty());
    f.store
        .add(&key, clock(&f, "Clock hold", KIND_FREEZE))
        .unwrap();
    f.store
        .add(&key, clock(&f, "Clock once", KIND_SET_ONCE))
        .unwrap();
    let play = ready("genesis_plus_gx");
    assert!(play.source.is_some() && play.included.is_empty() && play.left_out.is_empty());
    assert_eq!(play.live.len(), 2);
    assert!(play.live.iter().all(|c| !c.start_on));
}

#[test]
fn a_turned_on_freeze_starts_held_and_the_games_other_cheats_are_ready() {
    let f = fixture();
    let hold = clock(&f, "Clock hold", KIND_FREEZE);
    let once = clock(&f, "Clock once", KIND_SET_ONCE);
    let off = clock(&f, "Not chosen", KIND_FREEZE);
    add_on(&f, &hold);
    add_on(&f, &once);
    f.store
        .add(&GameKey::of_file(&f.game).unwrap(), off)
        .unwrap();
    let p = run(&f, "genesis_plus_gx").unwrap();
    assert_eq!(
        p.included,
        vec![{
            let mut h = hold.clone();
            h.enabled = true;
            h
        }]
    );
    assert!(p.left_out.is_empty(), "{:?}", p.left_out);
    assert_eq!(p.summary(), "Plays with 1 cheat on.");
    // The others are ready, never held at the start.
    let live: Vec<_> = p
        .live
        .iter()
        .map(|c| (c.name.as_str(), c.start_on, c.once))
        .collect();
    assert_eq!(
        live,
        [
            ("Clock hold", true, false),
            ("Clock once", false, true),
            ("Not chosen", false, false)
        ]
    );
    assert_eq!(p.live[0].bytes, [(0xfffe24, 5)]);
    let src = p.source.unwrap();
    assert_eq!(
        src,
        f.root.join("play").join(format!("{}.cht", p.game_sha256))
    );
    let text = fs::read_to_string(&src).unwrap();
    assert!(text.starts_with("cheats = 3\n"), "{text}");
    assert!(!text.contains("enable = \"true\""), "the launch turns on");
    // Mega Drive work RAM through RetroArch: the READ_CORE_RAM offset, swapped.
    assert!(
        text.contains(&format!("cheat0_address = \"{}\"", 0xfe24 ^ 1)),
        "{text}"
    );
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        fs::metadata(&src).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn another_core_another_core_build_or_a_changed_game_never_get_the_cheats() {
    let f = fixture();
    add_on(&f, &clock(&f, "Clock hold", KIND_FREEZE));
    // Another core for the same game.
    let p = run(&f, "picodrive").unwrap();
    assert!(p.included.is_empty() && p.source.is_none());
    assert!(
        p.left_out[0].1.contains("Genesis Plus GX"),
        "{}",
        p.left_out[0].1
    );
    // Another build of the same core.
    fs::write(&f.core, b"an updated core").unwrap();
    let p = run(&f, "genesis_plus_gx").unwrap();
    assert!(p.included.is_empty());
    assert!(
        p.left_out[0].1.contains("different emulator version"),
        "{}",
        p.left_out[0].1
    );
    // The game file changed: a different game, with no cheats of its own.
    let mut rom = fs::read(&f.game).unwrap();
    rom[0x200] ^= 1;
    fs::write(&f.game, rom).unwrap();
    assert_eq!(run(&f, "genesis_plus_gx"), None);
}

#[test]
fn a_game_only_searched_never_gets_writes_during_play() {
    let f = fixture();
    add_on(&f, &clock(&f, "Clock hold", KIND_FREEZE));
    // The cheats belong to this exact file; break its console name so the
    // Mega Drive content rule refuses it, keeping the same bytes elsewhere,
    // by saving the cheat for the broken file instead.
    let mut rom = vec![0u8; 0x8000];
    rom[0x100..0x110].copy_from_slice(b"SEGA 32X        ");
    fs::write(&f.game, &rom).unwrap();
    let c = clock(&f, "Clock hold", KIND_FREEZE);
    add_on(&f, &c);
    let p = run(&f, "genesis_plus_gx").unwrap();
    assert!(p.included.is_empty());
    assert!(
        p.left_out[0].1.contains("may only search"),
        "{}",
        p.left_out[0].1
    );
}

fn ps2_cheat(name: &str, address: u32, kind: &str) -> SavedCheat {
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        description: String::new(),
        stage: Stage::BehaviourVerified,
        evidence: "it stayed fixed when the game tried to change it".into(),
        profile: crate::cheat_finder::profiles::PCSX2_PROFILE_ID.into(),
        region: "work RAM".into(),
        address,
        ty: "u32le".into(),
        value: 1_112_014_848,
        kind: kind.into(),
        enabled: false,
        core_sha256: "f".repeat(64),
        saved_at: 1,
        carried: None,
        also_verified: Vec::new(),
        more: Vec::new(),
    }
}

/// Shadow of the Colossus (2026-12-04): grip and health found in a PCSX2
/// Cheat Finder session, turned on in Game Details, used by normal Play.
#[test]
fn a_ps2_discs_cheats_become_the_pnach_pcsx2_plays_with() {
    let f = fixture();
    let key = GameKey {
        sha256: [9; 32],
        crc32: 0,
        size: 1 << 30,
        basename_hint: "sotc.iso".into(),
    };
    let canonical = "disc:ps2|SCUS-97472|crc=c19a374e";
    let grip = ps2_cheat("Grip held at half", 0x12d_e260, KIND_FREEZE);
    let health = ps2_cheat("Health held", 0x12d_e264, KIND_FREEZE);
    let once = ps2_cheat("Health once", 0x12d_e264, KIND_SET_ONCE);
    let off = ps2_cheat("Not on", 0x12d_e268, KIND_FREEZE);
    for c in [&grip, &health, &once, &off] {
        f.store.add(&key, c.clone()).unwrap();
    }
    assert_eq!(
        prepare_ps2_for(&f.store, &f.root, &key, canonical).unwrap(),
        None
    );
    for c in [&grip, &health, &once] {
        f.store.set_enabled(&key, &c.id, true).unwrap();
    }
    let play = prepare_ps2_for(&f.store, &f.root, &key, canonical)
        .unwrap()
        .unwrap();
    let names =
        |cheats: Vec<&SavedCheat>| cheats.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    assert_eq!(
        names(play.included.iter().collect()),
        ["Grip held at half", "Health held"]
    );
    assert_eq!(
        names(play.left_out.iter().map(|(c, _)| c).collect()),
        ["Health once"]
    );
    assert!(
        play.left_out[0].1.contains("frozen value"),
        "{}",
        play.left_out[0].1
    );
    let source = play.source.clone().unwrap();
    assert_eq!(source, f.root.join("play/SCUS-97472_C19A374E.pnach"));
    assert_eq!(
        fs::read_to_string(&source).unwrap(),
        "gametitle=Cheats turned on in EmuWiz\n\
         patch=1,EE,012DE260,word,42480000\n\
         patch=1,EE,012DE264,word,42480000\n"
    );
    assert_eq!(
        play.summary(),
        "Plays in PCSX2 with 2 cheats on; 1 cannot be used."
    );

    // The existing PCSX2 cheat launch takes the file as this game's.
    let identity = crate::patch_manager::Pcsx2GameIdentity {
        archive_path: PathBuf::from("/games/sotc.iso"),
        title: "Shadow of the Colossus".into(),
        region: None,
        serial: Some("SCUS-97472".into()),
        executable_crc: Some("C19A374E".into()),
        state: crate::patch_manager::Pcsx2IdentityState::Verified,
        evidence: Vec::new(),
        plain_failure_reason: None,
    };
    let found = crate::patch_manager::discover_local_pcsx2_pnach_file(&source, &identity).unwrap();
    assert_eq!(found.cheat.patch_lines.len(), 2);

    // A disc without a serial and CRC is never given cheats.
    assert!(prepare_ps2_for(&f.store, &f.root, &key, "disc:ps2|SCUS-97472").is_err());
}
