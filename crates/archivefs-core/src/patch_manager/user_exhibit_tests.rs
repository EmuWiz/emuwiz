use super::*;
use crate::patch_manager::{KnownActivationWay as ActivationWay, MuseumKind};

const ROM: &str = "9ab85626c27372ee614b7c5301c2c4eb187fd9f6";
const CORE: &str = "500680aacf4b5ee00b6c6846b9f7da7be00c57b95460b609b88bcdb52e9a9bef";

fn export() -> CheatExport {
    serde_json::from_value(serde_json::json!({
        "version": 1,
        "stage": 3,
        "system": "Nintendo - Nintendo 64",
        "game": "Shadows of the Empire",
        "revision": "USA, V1.2",
        "rom_sha1": ROM,
        "core": "parallel_n64_libretro",
        "core_sha256": CORE,
        "emulator": "RetroArch 1.22.2",
        "code": "D1113064 2010+800D098B 0001",
        "short_title": "Developer menu",
        "unlocks": "A menu opens in a level.",
        "steps": ["Start a new game.", "Hold Z and R."],
        "code_applied": "power-on",
        "restore": "Close the session: nothing was written.",
        "category": "developer-menu",
        "verified_with": {
            "script": "sote-zr-v1",
            "control_png": "control.png",
            "code_png": "code.png",
            "core_sha256": CORE,
            "at": 1_797_000_000u64
        }
    }))
    .unwrap()
}

#[test]
fn a_confirmed_and_shown_cheat_becomes_an_exhibit_with_a_button() {
    let entry = exhibit_from_export(&export()).unwrap();
    assert_eq!(entry.section, "Developer Secrets");
    assert_eq!(entry.tier, "verified");
    assert_eq!(entry.sha1, ROM);
    assert_eq!(entry.evidence, vec!["control.png", "code.png"]);
    let launch = entry
        .launch
        .as_ref()
        .expect("a cheat string can be launched");
    assert_eq!(launch.core, "parallel_n64_libretro");
    assert_eq!(launch.core_sha256, CORE);
    assert!(!launch.cheat_after_boot);
    assert!(launch.validate().is_ok());
    assert_eq!(
        entry.native.as_ref().unwrap().code,
        "D1113064 2010+800D098B 0001"
    );
    assert!(entry.text.contains("Found by you"));
    assert!(entry.text.contains("Close the session"));
    // The same cheat on the same game and core is the same exhibit.
    assert_eq!(entry.id, exhibit_from_export(&export()).unwrap().id);
}

#[test]
fn an_unconfirmed_cheat_stays_a_lead() {
    for stage in [1, 2] {
        let mut e = export();
        e.stage = stage;
        assert_eq!(
            exhibit_from_export(&e),
            Err(ExhibitRefusal::NotConfirmed(stage))
        );
    }
}

#[test]
fn a_cheat_without_both_pictures_is_not_shown() {
    let mut e = export();
    e.verified_with = None;
    assert_eq!(exhibit_from_export(&e), Err(ExhibitRefusal::NotShown));
    let mut e = export();
    e.verified_with.as_mut().unwrap().code_png = "../code.png".into();
    assert_eq!(exhibit_from_export(&e), Err(ExhibitRefusal::NotShown));
    let mut e = export();
    e.verified_with.as_mut().unwrap().code_png = "control.png".into();
    assert_eq!(
        exhibit_from_export(&e),
        Err(ExhibitRefusal::NotShown),
        "two runs need two different pictures"
    );
}

#[test]
fn the_runs_must_be_on_the_core_that_is_named() {
    let mut e = export();
    e.verified_with.as_mut().unwrap().core_sha256 = "ab".repeat(32);
    assert!(matches!(
        exhibit_from_export(&e),
        Err(ExhibitRefusal::Field(_))
    ));
}

#[test]
fn a_game_that_is_not_fully_named_is_refused() {
    let mut e = export();
    e.rom_sha1 = "9ab85626".into();
    assert!(matches!(
        exhibit_from_export(&e),
        Err(ExhibitRefusal::Field(_))
    ));
    let mut e = export();
    e.rom_member_sha1 = "nothex".into();
    assert!(matches!(
        exhibit_from_export(&e),
        Err(ExhibitRefusal::Field(_))
    ));
}

#[test]
fn an_unknown_future_format_is_not_guessed() {
    let mut e = export();
    e.version = 2;
    assert_eq!(exhibit_from_export(&e), Err(ExhibitRefusal::Version(2)));
}

#[test]
fn a_core_that_cannot_be_named_is_refused() {
    let mut e = export();
    e.core = "../evil".into();
    assert_eq!(exhibit_from_export(&e), Err(ExhibitRefusal::Core));
}

#[test]
fn memory_writes_make_an_exhibit_without_a_button_until_explore_can_render_them() {
    let mut e = export();
    e.code.clear();
    e.memory = vec![MemoryWrite {
        region: "RDRAM".into(),
        address: 0x800D_098B,
        ty: "u8".into(),
        value: 1,
        kind: "freeze".into(),
    }];
    let entry = exhibit_from_export(&e).unwrap();
    assert!(
        entry.launch.is_none(),
        "no button for something Explore cannot run yet"
    );
    assert!(entry.native.is_none());
    assert_eq!(entry.kind, "memory");
    assert!(entry.text.contains("Cheat Finder"));
}

#[test]
fn a_write_of_a_kind_that_cannot_be_exported_is_refused() {
    let mut e = export();
    e.code.clear();
    e.memory = vec![MemoryWrite {
        region: "RDRAM".into(),
        address: 4,
        ty: "f32".into(),
        value: 0,
        kind: "set-once".into(),
    }];
    assert_eq!(
        exhibit_from_export(&e),
        Err(ExhibitRefusal::Unsupported("f32".into()))
    );
}

#[test]
fn nothing_to_run_is_refused_and_text_is_bounded() {
    let mut e = export();
    e.code.clear();
    assert_eq!(exhibit_from_export(&e), Err(ExhibitRefusal::Field("cheat")));
    let mut e = export();
    e.unlocks = "x".repeat(601);
    assert!(matches!(
        exhibit_from_export(&e),
        Err(ExhibitRefusal::Field(_))
    ));
    let mut e = export();
    e.steps.clear();
    assert!(matches!(
        exhibit_from_export(&e),
        Err(ExhibitRefusal::Field(_))
    ));
}

#[test]
fn every_refusal_has_a_plain_sentence() {
    for r in [
        ExhibitRefusal::Version(2),
        ExhibitRefusal::NotConfirmed(1),
        ExhibitRefusal::NotShown,
        ExhibitRefusal::Field("title"),
        ExhibitRefusal::Unsupported("f32".into()),
        ExhibitRefusal::Core,
    ] {
        assert!(r.say().ends_with('.'));
    }
}

#[test]
fn what_the_cheat_finder_exports_is_read_by_the_importer() {
    use crate::cheat_finder::cheat_export as finder;
    let theirs = finder::CheatExport {
        version: finder::VERSION,
        stage: 3,
        system: "Nintendo - Nintendo 64".into(),
        game: "Shadows of the Empire".into(),
        revision: "USA, V1.2".into(),
        rom_sha1: ROM.into(),
        rom_member_sha1: Some("ab".repeat(20)),
        core: "parallel_n64_libretro".into(),
        core_sha256: CORE.into(),
        emulator: "RetroArch 1.22.2".into(),
        code: String::new(),
        memory: vec![finder::MemoryWrite {
            region: "RDRAM".into(),
            address: 0x800D_098B,
            ty: "u8".into(),
            value: 1,
            kind: "freeze".into(),
        }],
        short_title: "Developer menu".into(),
        unlocks: "A menu opens in a level.".into(),
        steps: vec!["Start a new game.".into(), "Hold Z and R.".into()],
        code_applied: "power-on".into(),
        restore: "Close the session: nothing was written.".into(),
        category: "developer-menu".into(),
        verified_with: finder::VerifiedWith {
            script: "sote-zr-v1".into(),
            control_png: "control.png".into(),
            code_png: "code.png".into(),
            core_sha256: CORE.into(),
            at: 1_797_000_000,
        },
    };
    let json = finder::to_json(&theirs);
    let ours: CheatExport = serde_json::from_str(&json).expect("the importer reads the export");
    let entry = exhibit_from_export(&ours).expect("a verified memory cheat is an exhibit");
    assert_eq!(entry.sha1, ROM);
    assert_eq!(entry.kind, "memory");
    assert!(
        entry.launch.is_none(),
        "no button until Explore renders memory writes"
    );
    assert_eq!(entry.evidence, vec!["control.png", "code.png"]);
    // The same export without a zip member reads the same way.
    let mut plain = theirs;
    plain.rom_member_sha1 = None;
    let again: CheatExport = serde_json::from_str(&finder::to_json(&plain)).unwrap();
    assert!(exhibit_from_export(&again).is_ok());
}

fn nes_memory_export(kind: &str, region: &str) -> CheatExport {
    let mut e = export();
    e.code.clear();
    e.core = "fceumm_libretro".into();
    e.memory = vec![MemoryWrite {
        region: region.into(),
        address: 0x75,
        ty: "u8".into(),
        value: 9,
        kind: kind.into(),
    }];
    e
}

#[test]
fn a_held_memory_value_on_a_supported_core_gets_an_explore_button_and_nothing_else_does() {
    let entry = exhibit_from_export(&nes_memory_export("freeze", "ram")).unwrap();
    let launch = entry.launch.as_ref().expect("Explore can hold this value");
    assert_eq!(launch.memory.len(), 1);
    assert_eq!(launch.memory[0].address, 0x75);
    assert!(
        entry.native.is_none(),
        "no code string: the memory is the cheat"
    );
    assert_eq!(entry.kind, "memory");
    assert!(entry.has_kind(MuseumKind::Playable));
    // It carries written steps for the player, so it is Assisted, never Automatic.
    assert_eq!(entry.activation_way(), ActivationWay::Assisted);
    // A value written only once, a region Explore cannot reach and another core stay buttonless.
    for e in [
        nes_memory_export("set-once", "ram"),
        nes_memory_export("freeze", "vram"),
        {
            let mut e = nes_memory_export("freeze", "ram");
            e.core = "genesis_plus_gx_libretro".into();
            e
        },
    ] {
        let entry = exhibit_from_export(&e).unwrap();
        assert!(entry.launch.is_none());
        assert!(entry.text.contains("Cheat Finder"));
    }
}
