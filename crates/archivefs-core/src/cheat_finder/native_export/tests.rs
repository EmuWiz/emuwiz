use super::*;
use crate::cheat_finder::cheat_store::KIND_FREEZE;
use crate::patch_manager::CheatInstallOutcome;

fn gb(name: &str, kind: &str, address: u32, value: u32) -> SavedCheat {
    SavedCheat {
        id: SavedCheat::new_id().unwrap(),
        name: name.into(),
        description: String::new(),
        stage: Stage::BehaviourVerified,
        evidence: "seen here".into(),
        profile: GAME_BOY_PROFILE.into(),
        region: "RAM 0xc000-0xcfff".into(),
        address,
        ty: "u8".into(),
        value,
        kind: kind.into(),
        enabled: false,
        core_sha256: "ab".repeat(32),
        saved_at: 1,
        carried: None,
        also_verified: Vec::new(),
        more: Vec::new(),
    }
}

fn core() -> Option<&'static str> {
    Some("abababababababababababababababababababababababababababababababab")
}

/// Owner 2026-11-28: only verified Game Boy freeze cheats, one byte in fixed
/// work RAM, verified for RetroArch's own core; a set-once cheat is never
/// turned into a freeze, and says why.
#[test]
fn only_verified_game_boy_freezes_for_this_core_are_exported_and_set_once_says_why() {
    let held = gb("Level time held", KIND_FREEZE, 0xcfe1, 2);
    let once = gb("More level time", KIND_SET_ONCE, 0xcfe1, 2);
    let mut tested = gb("Only tested", KIND_FREEZE, 0xc010, 1);
    tested.stage = Stage::WriteTested;
    let mut wide = gb("Wide", KIND_FREEZE, 0xc020, 300);
    wide.ty = "u16le".into();
    let banked = gb("Banked", KIND_FREEZE, 0xd854, 3);
    let mut spectrum = gb("Lives", KIND_FREEZE, 0x85cc, 6);
    spectrum.profile = "spectrum-48k-fuse".into();
    let mut other_core = gb("Other build", KIND_FREEZE, 0xc030, 4);
    other_core.core_sha256 = "cd".repeat(32);
    let all = [
        held.clone(),
        once,
        tested,
        wide,
        banked,
        spectrum,
        other_core,
    ];
    let chosen = choose(gb_rule(), &all, core());
    assert_eq!(chosen.included, vec![held]);
    let why: Vec<(&str, &str)> = chosen
        .left_out
        .iter()
        .map(|(c, w)| (c.name.as_str(), w.as_str()))
        .collect();
    assert_eq!(why[0], ("More level time", SET_ONCE_REASON));
    assert!(SET_ONCE_REASON.contains("every frame") && SET_ONCE_REASON.contains("usable here"));
    assert!(why[1].1.contains("not verified"));
    assert!(why[2].1.contains("wider"), "{}", why[2].1);
    assert!(why[3].1.contains("outside the work RAM"));
    assert!(why[4].1.contains("another machine"));
    assert!(why[5].1.contains("different emulator version"));
    // No core known: nothing is exported.
    assert!(choose(gb_rule(), &all, None).included.is_empty());
}

/// The measured format: handler 1, set to value, 8-bit, the address as an
/// offset from 0xC000, the name kept, and always turned off.
#[test]
fn the_file_holds_each_cheat_turned_off_at_its_measured_address() {
    let mut c = gb("Level \"time\" held", KIND_FREEZE, 0xcfe1, 2);
    c.enabled = true; // never carried into the file
    let text = render_cht(gb_rule(), &[c]);
    let expect = [
        "cheats = 1",
        "",
        "cheat0_desc = \"Level 'time' held\"",
        "cheat0_code = \"\"",
        "cheat0_enable = \"false\"",
        "cheat0_handler = \"1\"",
        "cheat0_memory_search_size = \"3\"",
        "cheat0_cheat_type = \"1\"",
        "cheat0_value = \"2\"",
        "cheat0_address = \"4065\"",
        "cheat0_address_bit_position = \"0\"",
        "cheat0_big_endian = \"false\"",
    ];
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(&lines[..expect.len()], &expect);
    assert!(!text.contains("enable = \"true\""));
    assert_eq!(render_cht(gb_rule(), &[]), "cheats = 0\n\n");
}

#[test]
fn the_file_is_named_after_the_game_file_as_retroarch_looks_for_it() {
    assert_eq!(
        cht_file_name(Path::new("/lib/gb/THE HUMANS.gb")).unwrap(),
        "THE HUMANS.cht"
    );
    // Measured by CALIBURN on RetroArch 1.21.0 (2026-12-02): RetroArch
    // removes the extension twice, so a dot in the game's name shortens
    // the cheat file's name; a name with no other dot is unchanged.
    for (game, cht) in [
        ("Dr. Mario Jr. (USA).nds", "Dr. Mario Jr.cht"),
        (
            "New Super Mario Bros. (USA, Australia).nds",
            "New Super Mario Bros.cht",
        ),
        ("sm64.v64", "sm64.cht"),
        ("Tetris (World).gb", "Tetris (World).cht"),
    ] {
        assert_eq!(
            cht_file_name(&Path::new("/lib").join(game)).unwrap(),
            cht,
            "{game}"
        );
    }
    assert!(cht_file_name(Path::new("/lib/gb/ odd.gb")).is_err());
    assert!(cht_file_name(Path::new("/lib/gb/odd\u{7}.gb")).is_err());
}

fn target(d: &Path) -> RetroArchTarget {
    let root = d.join("cheats");
    std::fs::create_dir_all(&root).unwrap();
    RetroArchTarget {
        rule: crate::cheat_finder::native_export::rule_for(GAME_BOY_PROFILE).unwrap(),
        cheat_root: root,
        core_file: None,
        cores: Vec::new(),
        applies_on_load: None,
    }
}

/// Through the existing installer: written new with a journal into
/// RetroArch's Gambatte folder; the same file again writes nothing; a
/// different file is never replaced.
#[test]
fn the_installer_writes_it_new_and_never_replaces_a_file() {
    let d = tempfile::tempdir().unwrap();
    let t = target(d.path());
    let content = d.path().join("THE HUMANS.gb");
    let cheats = [gb("Level time held", KIND_FREEZE, 0xcfe1, 2)];
    let p = plan(&cheats, &content, &t, core()).unwrap();
    assert_eq!(p.existing, Existing::Absent);
    assert_eq!(p.destination, t.cheat_root.join("Gambatte/THE HUMANS.cht"));
    let source = d.path().join("staged.cht");
    std::fs::write(&source, &p.text).unwrap();
    let data = d.path().join("data");
    let out = install(
        &p,
        &source,
        &"ef".repeat(32),
        &data,
        "run-1",
        5,
        false,
        &|_| Ok(()),
    )
    .unwrap();
    assert_eq!(
        out.run.entries[0].outcome,
        CheatInstallOutcome::InstalledNew,
        "{:?}",
        out.run.entries[0]
    );
    assert!(out.journal_error.is_none());
    assert!(
        out.journal_path
            .as_ref()
            .is_some_and(|j| j.starts_with(data.join("cheat-install-runs")))
    );
    assert_eq!(std::fs::read_to_string(&p.destination).unwrap(), p.text);

    // The same cheats again: nothing to add, the file as it is.
    let again = plan(&cheats, &content, &t, core()).unwrap();
    let m = present(&again);
    assert!(m.additions.is_empty() && m.duplicates.len() == 1);
    assert_eq!(again.text, p.text);

    // Another cheat: never written over the file without `update`.
    let more = [
        gb("Level time held", KIND_FREEZE, 0xcfe1, 2),
        gb("Tribesmen held", KIND_FREEZE, 0xc100, 9),
    ];
    let other = plan(&more, &content, &t, core()).unwrap();
    let source2 = d.path().join("staged2.cht");
    std::fs::write(&source2, &other.text).unwrap();
    let out = install(
        &other,
        &source2,
        &"ef".repeat(32),
        &data,
        "run-2",
        6,
        false,
        &|_| Ok(()),
    )
    .unwrap();
    assert_eq!(
        out.run.entries[0].outcome,
        CheatInstallOutcome::SkippedReplaceNotAllowed
    );
    assert_eq!(std::fs::read_to_string(&p.destination).unwrap(), p.text);
}

fn present(p: &Plan) -> &Merge {
    match &p.existing {
        Existing::Present(m) => m,
        other => panic!("{other:?}"),
    }
}

/// RetroArch's own rewrite of the exported file, as measured in the W8 run.
const REWRITTEN: &str = include_str!("testdata/retroarch-rewrite.cht");

/// The person's own file: RetroArch's layout, a code, a memory cheat that is
/// on, an unknown field and a comment.
const OWN: &str = "# my cheats\r\ncheat0_code = \"010ACFE1\"\r\ncheat0_desc = \"Code\"\r\n\
    cheat0_enable = \"true\"\r\ncheat0_handler = \"0\"\r\n\
    cheat1_address = \"0x20\"\r\ncheat1_cheat_type = \"1\"\r\ncheat1_desc = \"Mine\"\r\n\
    cheat1_enable = \"true\"\r\ncheat1_handler = \"1\"\r\n\
    cheat1_memory_search_size = \"4\"\r\ncheat1_repeat_add_to_address = \"1\"\r\n\
    cheat1_repeat_count = \"3\"\r\ncheat1_value = \"7\"\r\ncheat1_mystery = \"x\"\r\n\
    cheats = \"2\"";

/// W8.1: only the count changes and the new cheats (off) come after; what
/// is there stays, byte for byte.
#[test]
fn an_update_keeps_every_byte_but_the_count_and_appends_new_cheats_turned_off() {
    let new = gb("Level time held", KIND_FREEZE, 0xcfe1, 2);
    let (m, text) = merge(gb_rule(), OWN.as_bytes(), std::slice::from_ref(&new)).unwrap();
    assert_eq!(m.kept, [("Code".into(), true), ("Mine".into(), true)]);
    assert_eq!(m.additions, [new]);
    assert_eq!(m.not_compared, 1);
    let old = OWN.replace("cheats = \"2\"", "cheats = \"3\"");
    let added = text.strip_prefix(old.as_str()).unwrap();
    assert!(added.starts_with("\r\n\r\ncheat2_desc = \"Level time held\"\r\n"));
    assert!(added.contains("cheat2_enable = \"false\"\r\n"));
    assert!(!added.contains("true") && !added.replace("\r\n", "").contains('\n'));
}

/// RetroArch's rewritten file: our cheat is recognised and left on.
#[test]
fn a_file_retroarch_rewrote_is_recognised_and_added_to() {
    let held = gb("Level time held", KIND_FREEZE, 0xcfe1, 2);
    let more = gb("Tribesmen held", KIND_FREEZE, 0xc100, 9);
    let (m, text) = merge(gb_rule(), REWRITTEN.as_bytes(), &[held, more]).unwrap();
    assert_eq!(m.kept, [("Level time held".into(), true)]);
    assert!(m.duplicates[0].1.contains("(on)"), "{:?}", m.duplicates);
    assert_eq!(m.additions.len(), 1);
    assert!(text.contains("cheat0_enable = \"true\"") && text.contains("cheats = \"2\""));
    assert!(text.contains("cheat1_enable = \"false\""));
}

#[test]
fn duplicates_and_conflicts_are_found_and_stay_out() {
    let at = |name: &str, address, value| gb(name, KIND_FREEZE, address, value);
    let wanted = [
        at("Same place", 0xcfe1, 9),
        at("level  TIME held", 0xc300, 1),
        at("Other name", 0xcfe1, 2),
        at("New", 0xc100, 9),
        at("New again", 0xc100, 9),
        at("New but other", 0xc100, 8),
    ];
    let (m, _) = merge(gb_rule(), REWRITTEN.as_bytes(), &wanted).unwrap();
    let names = |l: &[Skipped]| l.iter().map(|(c, _)| c.name.clone()).collect::<Vec<_>>();
    assert_eq!(
        names(&m.conflicts),
        ["Same place", "level  TIME held", "New but other"]
    );
    assert_eq!(names(&m.duplicates), ["Other name", "New again"]);
    assert_eq!(m.additions.len(), 1);
    // A wide, repeated cheat covers the places after it too (3 x 2 bytes).
    let (m, _) = merge(
        gb_rule(),
        OWN.as_bytes(),
        &[at("Inside", 0xc025, 1), at("After", 0xc026, 1)],
    )
    .unwrap();
    assert_eq!(names(&m.conflicts), ["Inside"]);
    assert_eq!(m.additions[0].name, "After");
}

#[test]
fn a_file_that_cannot_be_read_with_certainty_is_refused() {
    let new = [gb("New", KIND_FREEZE, 0xc100, 9)];
    for bad in [
        "",
        "cheats = 2\n",
        "hello\n",
        "cheats = 0\ncheats = 1\n",
        "cheats = x\n",
        "cheat0_desc = \"a\"\n",
        "cheats = 1\ncheat0_desc = \"a\n",
        "cheats = 1\ncheat0_enable = \"maybe\"\n",
        "cheats = 1\ncheat0_value = \"1\"\ncheat0_value = \"2\"\n",
        "cheats = 1\ncheat1_desc = \"a\"\n",
        "Cheats = 0\n",
        "#include \"other.cht\"\ncheats = 0\n",
        "\u{feff}cheats = 0\n",
    ] {
        assert!(merge(gb_rule(), bad.as_bytes(), &new).is_err(), "{bad:?}");
    }
    assert!(merge(gb_rule(), b"cheats = 0\n\xff", &new).is_err());
    assert!(merge(gb_rule(), b"cheats = 0\n", &new).is_ok());
}

/// Through the installer: exact backup, replaced, and refused when the file
/// is no longer the previewed one.
#[test]
fn an_update_is_backed_up_and_refused_when_the_file_changed() {
    let d = tempfile::tempdir().unwrap();
    let t = target(d.path());
    let content = d.path().join("G.gb");
    let cheats = [gb("Level time held", KIND_FREEZE, 0xcfe1, 2)];
    let dest = t.cheat_root.join("Gambatte/G.cht");
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::write(&dest, OWN).unwrap();
    let data = d.path().join("data");
    let p = plan(&cheats, &content, &t, core()).unwrap();
    let source = d.path().join("staged.cht");
    std::fs::write(&source, &p.text).unwrap();
    let hash = "ef".repeat(32);

    std::fs::write(&dest, format!("{OWN}\r\n")).unwrap();
    let out = install(&p, &source, &hash, &data, "run-1", 5, true, &|_| Ok(())).unwrap();
    assert_eq!(
        out.run.entries[0].outcome,
        CheatInstallOutcome::SkippedDestinationChanged
    );
    assert_eq!(
        std::fs::read_to_string(&dest).unwrap(),
        format!("{OWN}\r\n")
    );

    std::fs::write(&dest, OWN).unwrap();
    let out = install(&p, &source, &hash, &data, "run-2", 6, true, &|_| Ok(())).unwrap();
    let e = &out.run.entries[0];
    assert_eq!(e.outcome, CheatInstallOutcome::ReplacedWithBackup, "{e:?}");
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), p.text);
    let backup = &e.backup_path.as_ref().unwrap().display;
    assert_eq!(std::fs::read_to_string(backup).unwrap(), OWN);
}

#[test]
fn a_changed_file_is_described_by_what_changed() {
    let wrote = render_cht(gb_rule(), &[gb("Level time held", KIND_FREEZE, 0xcfe1, 2)]);
    let off = REWRITTEN.replace("\"true\"", "\"false\"");
    let c = describe_change(wrote.as_bytes(), off.as_bytes());
    assert!(
        c.retroarch_like && c.lines[0].contains("only the layout"),
        "{c:?}"
    );
    let c = describe_change(wrote.as_bytes(), REWRITTEN.as_bytes());
    assert!(c.retroarch_like, "{c:?}");
    assert_eq!(c.lines, ["\"Level time held\" was turned on."]);
    // A cheat added by hand, a changed value, a removed cheat.
    let (_, added) = merge(
        gb_rule(),
        wrote.as_bytes(),
        &[gb("Mine", KIND_FREEZE, 0xc200, 1)],
    )
    .unwrap();
    let c = describe_change(wrote.as_bytes(), added.as_bytes());
    assert!(!c.retroarch_like);
    assert_eq!(c.lines, ["\"Mine\" was added."]);
    let c = describe_change(added.as_bytes(), wrote.as_bytes());
    assert_eq!(c.lines, ["\"Mine\" was removed."]);
    let edited = wrote.replace("value = \"2\"", "value = \"3\"");
    let c = describe_change(wrote.as_bytes(), edited.as_bytes());
    assert!(!c.retroarch_like);
    assert_eq!(c.lines, ["\"Level time held\" was changed."]);
    let c = describe_change(wrote.as_bytes(), b"nonsense");
    assert!(!c.retroarch_like && c.lines[0].contains("cannot be read"));
}

/// The installer's new per-core folder must be one plain folder name.
#[test]
fn an_unsafe_destination_folder_fails_closed() {
    let d = tempfile::tempdir().unwrap();
    let t = target(d.path());
    let cheats = [gb("Level time held", KIND_FREEZE, 0xcfe1, 2)];
    let p = plan(&cheats, &d.path().join("G.gb"), &t, core()).unwrap();
    let source = d.path().join("staged.cht");
    std::fs::write(&source, &p.text).unwrap();
    let entry = installer_entry(&p, &source, &"ef".repeat(32));
    for folder in ["../x", "a/b", "", ".."] {
        let options = CheatInstallOptions {
            destination_root: t.cheat_root.clone(),
            allow_replace_different: false,
            dry_run: false,
            confirmed: true,
            journal_directory: d.path().join("j"),
            backup_directory: d.path().join("b"),
            run_id: format!("r{}", folder.len()),
            started_at_unix_seconds: 1,
            catalogue_source: "t".into(),
            destination_folder: Some(folder.into()),
        };
        let out = execute_cheat_install_run(std::slice::from_ref(&entry), &options);
        assert_eq!(
            out.run.entries[0].reason_code, "destination_folder_unsafe",
            "{folder}"
        );
    }
    assert!(!p.destination.exists());
    assert!(!d.path().join("x").exists());
}

fn gb_rule() -> &'static ExportRule {
    rule_for(GAME_BOY_PROFILE).unwrap()
}

/// Stage A: every machine's folder and address, as measured with RetroArch.
#[test]
fn the_core_ram_machines_use_retroarchs_offsets() {
    for (profile, folder, first, last) in [
        (
            "mega-drive-genesis-plus-gx",
            "Genesis Plus GX",
            (0xFF_0000, 1),
            (0xFF_FFFF, 0xFFFE),
        ),
        (
            "mega-drive-picodrive",
            "PicoDrive",
            (0xFF_0000, 1),
            (0xFF_FFFF, 0xFFFE),
        ),
        (
            "snes-snes9x",
            "Snes9x",
            (0x7E_0000, 0),
            (0x7F_FFFF, 0x1_FFFF),
        ),
        (
            "pc-engine-mednafen-pce",
            "Beetle PCE",
            (0x1F_0000, 0),
            (0x1F_1FFF, 0x1FFF),
        ),
        (
            "pc-engine-mednafen-pce-fast",
            "Mednafen PCE Fast",
            (0x1F_0000, 0),
            (0x1F_1FFF, 0x1FFF),
        ),
        (
            "master-system-genesis-plus-gx",
            "Genesis Plus GX",
            (0xC000, 0),
            (0xDFFF, 0x1FFF),
        ),
        (
            "game-gear-genesis-plus-gx",
            "Genesis Plus GX",
            (0xC000, 0),
            (0xDFFF, 0x1FFF),
        ),
    ] {
        let rule = rule_for(profile).unwrap();
        assert_eq!(rule.folder, folder);
        for (address, offset) in [first, last] {
            assert_eq!(rule.cht_address(address), Some(offset), "{profile}");
        }
        for outside in [first.0 - 1, last.0 + 1, 0, u32::MAX] {
            assert_eq!(rule.cht_address(outside), None, "{profile}");
        }
        let mut c = gb("Lives", KIND_FREEZE, first.0, 9);
        c.profile = profile.into();
        let text = render_cht(rule, std::slice::from_ref(&c));
        assert!(text.contains(&format!("cheat0_address = \"{}\"", first.1)));
        assert!(text.contains("cheat0_enable = \"false\""));
        // Another machine's cheat never goes in.
        let chosen = choose(gb_rule(), std::slice::from_ref(&c), None);
        assert!(chosen.included.is_empty());
    }
    // One rule for each binding whose cheat file offsets were measured, and
    // none without a measurement; the others are named here (CALIBURN rows
    // whose .cht offsets are not measured yet).
    const EXPORT_NOT_MEASURED: &[&str] = &["nintendo-ds-noods", "nintendo-ds-desmume2015"];
    for b in core_ram::BINDINGS {
        assert_eq!(
            rule_for(b.profile_id).is_some(),
            !EXPORT_NOT_MEASURED.contains(&b.profile_id),
            "{}",
            b.profile_id
        );
    }
    assert_eq!(
        RULES.len(),
        core_ram::BINDINGS.len() - EXPORT_NOT_MEASURED.len() + 1
    );
    assert!(rule_for("spectrum-48k-fuse").is_none());
}

/// Stage B demo defect (2026-12-02): Play with cheats renders this file and
/// hands it to the canonical cheat launch. Its entries are RetroArch memory
/// cheats with no code, and the launch must accept them: every entry parses
/// as selectable, without blocking warnings, and is rendered back enabled
/// with its fields intact.
#[test]
fn every_rendered_cheat_is_a_selectable_retroarch_memory_cheat() {
    use crate::patch_manager::{ChtInstallEntry, parse_cht_text, render_cht_file};
    let text = render_cht(
        gb_rule(),
        &[
            gb("Level time held", KIND_FREEZE, 0xcfe1, 2),
            gb("Lives held", KIND_FREEZE, 0xcfe2, 9),
        ],
    );
    let doc = parse_cht_text(&text).unwrap();
    assert_eq!(doc.entries.len(), 2);
    for entry in &doc.entries {
        assert!(entry.is_memory_cheat(), "{entry:?}");
        assert!(entry.is_selectable(), "{:?}", entry.warnings);
        assert!(entry.warnings.is_empty(), "{:?}", entry.warnings);
    }
    let back = ChtInstallEntry::from_entry(&doc.entries[0], true).unwrap();
    let out = render_cht_file(&[back], &[]);
    for line in [
        "cheat0_code = \"\"",
        "cheat0_enable = true",
        "cheat0_handler = \"1\"",
        "cheat0_address = \"4065\"",
        "cheat0_value = \"2\"",
        "cheat0_memory_search_size = \"3\"",
        "cheat0_cheat_type = \"1\"",
    ] {
        assert!(
            out.lines().any(|l| l == line),
            "{line} missing from:\n{out}"
        );
    }
}

/// CALIBURN: a cheat of several changes is one entry per change, named
/// (1/n), from the gate's own run logic. The N64 (Swap32) places a 16-bit
/// big-endian value as one little-endian entry at the run's lowest offset,
/// as measured held in Super Mario 64 (cht-n64a); a value wider than the
/// gate was shown to change is refused, never split.
#[test]
fn each_change_is_one_entry_placed_by_the_gates_run_logic() {
    use crate::cheat_finder::cheat_store::Op;
    let mut n64 = gb("Lives and coins", KIND_FREEZE, 0x33_B21D, 9);
    n64.profile = "nintendo-64-parallel-n64".into();
    n64.more = vec![Op {
        address: 0x33_B218,
        ty: "u16be".into(),
        value: 50,
    }];
    let rule = rule_for("nintendo-64-parallel-n64").unwrap();
    assert_eq!(rule.folder, "ParaLLEl N64");
    assert_eq!(
        cht_writes(rule, &n64).unwrap(),
        [
            ChtWrite {
                address: 0x33_B21E,
                size: 3,
                big_endian: false,
                value: 9
            },
            // The measured entry: wire 0x33b21a, 16-bit, little-endian, 50.
            ChtWrite {
                address: 0x33_B21A,
                size: 4,
                big_endian: false,
                value: 50
            }
        ]
    );
    // 32-bit: wider than the N64 gate was shown to change.
    let mut wide = n64.clone();
    wide.more[0] = Op {
        address: 0x33_B21C,
        ty: "u32be".into(),
        value: 50,
    };
    assert!(cht_writes(rule, &wide).unwrap_err().contains("wider"));
    // Machines that change single bytes refuse any wider value, measured
    // entries or not.
    let mut c = gb("Lives and power", KIND_FREEZE, 0x7E_0010, 9);
    c.profile = "snes-snes9x".into();
    c.more = vec![Op {
        address: 0x7E_0012,
        ty: "u16le".into(),
        value: 0x1234,
    }];
    let snes = rule_for("snes-snes9x").unwrap();
    assert!(
        place(snes, &c, true, Use::Folder)
            .unwrap_err()
            .contains("wider")
    );
    assert!(cht_writes(snes, &c).is_err());
    let mut md = c.clone();
    md.profile = "mega-drive-genesis-plus-gx".into();
    md.address = 0xFF_0000;
    md.more[0] = Op {
        address: 0xFF_0002,
        ty: "u16be".into(),
        value: 0x1234,
    };
    let md_rule = rule_for("mega-drive-genesis-plus-gx").unwrap();
    assert!(place(md_rule, &md, true, Use::Folder).is_err());
    // Unaligned: refused, never split.
    n64.more[0].address = 0x33_B219;
    assert!(cht_writes(rule, &n64).is_err());
    // The file: one entry per change, named (1/2), (2/2), all off.
    let mut ok = gb("Pair", KIND_FREEZE, 0x7E_0010, 9);
    ok.profile = "snes-snes9x".into();
    ok.more = vec![Op {
        address: 0x7E_0011,
        ty: "u8".into(),
        value: 7,
    }];
    let text = render_cht(snes, &[ok.clone()]);
    assert!(text.starts_with("cheats = 2\n"), "{text}");
    assert!(text.contains("cheat0_desc = \"Pair (1/2)\""));
    assert!(text.contains("cheat1_desc = \"Pair (2/2)\""));
    assert!(text.contains("cheat1_address = \"17\""));
    assert!(!text.contains("\"true\""), "every entry off");
    // Adding to an existing file stays one-byte, one entry each.
    let existing = render_cht(snes, &[]);
    let (m, _) = merge(snes, existing.as_bytes(), &[ok]).unwrap();
    assert!(m.additions.is_empty());
    assert!(m.conflicts[0].1.contains("several changes"));
}

/// Codex review of #633: N64 and DS cartridges larger than 8 MiB are judged
/// by their header and real size (sparse files: nothing near the size is
/// read or written to disk), and the limits stay each platform's own.
#[test]
fn large_n64_and_ds_cartridges_are_judged_by_header_and_size() {
    use std::io::{Seek, SeekFrom, Write};
    let d = tempfile::tempdir().unwrap();
    let sparse = |name: &str, header: &[u8], size: u64| {
        let p = d.path().join(name);
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(header).unwrap();
        f.seek(SeekFrom::Start(size - 1)).unwrap();
        f.write_all(&[0]).unwrap();
        p
    };
    let n64 = rule_for("nintendo-64-parallel-n64").unwrap();
    let z64 = [0x80, 0x37, 0x12, 0x40];
    assert!(n64.allows(&sparse("a.z64", &z64, 16 << 20)), "16 MiB N64");
    assert!(n64.allows(&sparse("b.z64", &z64, 64 << 20)), "64 MiB N64");
    assert!(!n64.allows(&sparse("c.z64", &z64, 65 << 20)), "past 64 MiB");
    assert!(
        !n64.allows(&sparse("d.z64", &z64, (16 << 20) + 1)),
        "not whole MiB"
    );
    assert!(
        !n64.allows(&sparse("e.z64", &[0xE8, 0x48, 0xD3, 0x16], 16 << 20)),
        "64DD"
    );

    let mut h = vec![0u8; 0x200];
    h[..12].copy_from_slice(b"NEW MARIO   ");
    h[0x15C..0x15E].copy_from_slice(&0xCF56u16.to_le_bytes());
    let mut c: u16 = 0xFFFF;
    for &x in &h[..0x15E] {
        c ^= u16::from(x);
        for _ in 0..8 {
            c = if c & 1 == 1 {
                (c >> 1) ^ 0xA001
            } else {
                c >> 1
            };
        }
    }
    h[0x15E..0x160].copy_from_slice(&c.to_le_bytes());
    let nds = rule_for("nintendo-ds-melonds").unwrap();
    assert!(nds.allows(&sparse("a.nds", &h, 128 << 20)), "128 MiB DS");
    assert!(nds.allows(&sparse("b.nds", &h, 512 << 20)), "512 MiB DS");
    assert!(
        !nds.allows(&sparse("c.nds", &h, (512 << 20) + 1)),
        "past 512 MiB"
    );
    let mut bad = h.clone();
    bad[0] ^= 1;
    assert!(
        !nds.allows(&sparse("d.nds", &bad, 128 << 20)),
        "header checksum"
    );
    assert!(!nds.allows(&d.path().join("missing.nds")), "unreadable");
    // Other machines keep the whole-file rule and its 8 MiB bound.
    let md = rule_for("mega-drive-genesis-plus-gx").unwrap();
    let mut m = vec![0u8; 0x200];
    m[0x100..0x110].copy_from_slice(b"SEGA GENESIS    ");
    assert!(!md.allows(&sparse("a.md", &m, 16 << 20)));
}

/// Review of #715 (condition 2): work RAM bank 1 is writable in the finder
/// (with the measured map) but never gets a .cht address, at either edge;
/// bank 0's edges still do.
#[test]
fn game_boy_bank_1_never_gets_a_cht_address() {
    let rule = gb_rule();
    assert_eq!(rule.cht_address(0xD000), None);
    assert_eq!(rule.cht_address(0xD348), None);
    assert_eq!(rule.cht_address(0xDFFF), None);
    assert_eq!(rule.cht_address(0xC000), Some(0));
    assert_eq!(rule.cht_address(0xCFFF), Some(0xFFF));
    for address in [0xD000, 0xDFFF] {
        let chosen = choose(rule, &[gb("Money", KIND_FREEZE, address, 0x99)], core());
        assert!(chosen.included.is_empty(), "{address:#x}");
        assert!(
            chosen.left_out[0].1.contains("outside the work RAM"),
            "{address:#x}"
        );
    }
}

#[test]
fn play_with_cheats_places_bank_1_written_off_for_the_launch_check() {
    let rule = gb_rule();
    assert_eq!(rule.cht_address_in(0xD348, Use::Play), Some(0x1348));
    assert_eq!(rule.cht_address_in(0xE000, Use::Play), None);
    let money = gb("Money", KIND_FREEZE, 0xD348, 0x99);
    let lives = gb("Lives", KIND_FREEZE, 0xC100, 9);
    let chosen = choose_in(rule, &[money.clone(), lives.clone()], core(), Use::Play);
    assert_eq!(chosen.included.len(), 2, "{:?}", chosen.left_out);
    let writes = cht_writes_in(rule, &money, Use::Play).unwrap();
    assert_eq!(gb_bank1_wires(rule, &writes), vec![0x1348]);
    let writes = cht_writes_in(rule, &lives, Use::Play).unwrap();
    assert!(gb_bank1_wires(rule, &writes).is_empty());
    // RetroArch's own cheat folder still never gets it.
    assert!(choose(rule, &[money], core()).included.is_empty());
}

/// Measured 2026-12-13: the entry's address is the RAM address on all four.
#[test]
fn home_computer_cheats_use_the_ram_address_itself() {
    for (profile, folder, last) in [
        ("commodore-64-vice-x64sc", "VICE x64sc", 0xFFFF),
        ("amstrad-cpc-cap32", "cap32", 0x1_FFFF),
        ("msx-fmsx", "fMSX", 0x3_FFFF),
        ("atari-8bit-atari800", "Atari800", 0xFFFF),
    ] {
        let rule = rule_for(profile).unwrap();
        assert_eq!(rule.folder, folder);
        for address in [0, 0x600, last] {
            assert_eq!(rule.cht_address(address), Some(address), "{profile}");
        }
        assert_eq!(rule.cht_address(last + 1), None, "{profile}");
    }
}

/// The shared discovery skips links, so a check that relies on it never sees
/// the packages where one core stands in for another.
#[test]
fn a_core_that_is_a_link_is_in_the_list() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("mesen_libretro.so"), b"core").unwrap();
    std::fs::write(d.path().join("notes.txt"), b"").unwrap();
    for name in ["fceumm_libretro.so", "readme"] {
        std::os::unix::fs::symlink("mesen_libretro.so", d.path().join(name)).unwrap();
    }
    assert_eq!(
        linked_cores(d.path()),
        [("fceumm".to_string(), d.path().join("fceumm_libretro.so"))]
    );
    assert!(linked_cores(&d.path().join("gone")).is_empty());
}

#[test]
fn a_question_that_gets_no_answer_is_given_up() {
    let (hold, held) = std::sync::mpsc::channel::<()>();
    let limit = std::time::Duration::from_millis(50);
    assert_eq!(
        in_time(limit, move || held.recv().is_ok()),
        Err(NoAnswer::Late)
    );
    drop(hold);
    assert_eq!(in_time(std::time::Duration::from_secs(20), || 7), Ok(7));
    // Only a late answer is blamed on the drive being asked.
    assert!(
        NoAnswer::Late
            .said("RetroArch's core")
            .contains("drive with RetroArch's core")
    );
    let busy = NoAnswer::Busy.said("RetroArch's core");
    assert!(busy.contains("restart EmuWiz") && !busy.contains("RetroArch's core"));
}

/// Linked cores are listed for cheats only: Play has the same choice with and
/// without one, and would not if it were a core of its own.
#[test]
fn a_linked_core_does_not_change_which_core_play_uses() {
    use crate::emulator_environment::retroarch::{
        DiscoveryEnvironment, discover_retroarch_environment,
    };
    use crate::launch::{
        CanonicalIdentityStatus, LaunchContainerKind, LaunchContentRef, ResolvedIdentity,
        build_launch_plan,
    };
    let d = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(d.path()).unwrap();
    for dir in ["cores", "info", "config/retroarch"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(
        root.join("config/retroarch/retroarch.cfg"),
        format!(
            "libretro_directory = \"{}\"\nlibretro_info_path = \"{}\"\n",
            root.join("cores").display(),
            root.join("info").display()
        ),
    )
    .unwrap();
    for stem in ["mesen", "fceumm"] {
        std::fs::write(
            root.join(format!("info/{stem}_libretro.info")),
            "systemname = \"Nintendo - Nintendo Entertainment System\"\n\
             supported_extensions = \"nes\"\n",
        )
        .unwrap();
    }
    let mesen = root.join("cores/mesen_libretro.so");
    std::fs::write(&mesen, b"a stand-in core").unwrap();
    let play = || {
        let environment = DiscoveryEnvironment {
            home: Some(root.as_os_str().into()),
            xdg_config_home: Some(root.join("config").into()),
            path: None,
            explicit_executables: Vec::new(),
            user_flatpak_root: root.join("flatpak-user"),
            system_flatpak_root: root.join("flatpak-system"),
            app_image_search_roots: Vec::new(),
            desktop_file_roots: Vec::new(),
        };
        let found = discover_retroarch_environment(&HostReadOnlyFilesystem, &environment).unwrap();
        build_launch_plan(
            &CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: "NES".into(),
                game_key: "test".into(),
            }),
            &LaunchContentRef {
                kind: None,
                container: Some(LaunchContainerKind::PlainFile),
                resolved_path: Some(root.join("Game.nes")),
                requires_mount: false,
                provenance: "test".into(),
            },
            &[],
            &found,
            &[],
        )
    };
    let before = play();
    assert!(!before.candidates.is_empty(), "{before:?}");
    let linked = root.join("cores/fceumm_libretro.so");
    std::os::unix::fs::symlink(&mesen, &linked).unwrap();
    assert_eq!(linked_cores(&root.join("cores")).len(), 1);
    assert_eq!(play(), before);
    std::fs::remove_file(&linked).unwrap();
    std::fs::write(&linked, b"a stand-in core").unwrap();
    assert_ne!(play(), before);
}
