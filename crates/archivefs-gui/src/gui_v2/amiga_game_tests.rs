use super::*;
use crate::multidisc_launch_view::DiscRow;
use archivefs_core::amiga_game_readiness::{
    AmigaMediaKind, AmigaProfileFacts, WhdloadPackageFacts, WhdloadSlaveFacts,
};
use archivefs_core::patch_manager::{AmigaEmulatorKind, AmigaKickstartState};
use std::path::Path;
use std::sync::Arc;

fn game(path: &Path, platform: &str) -> Game {
    let mut archive = super::super::tests::archive(9, "Disposable Amiga", Some(platform));
    archive.absolute_path = path.to_path_buf();
    archive.archive_kind = "direct_file".into();
    Game::from_archive(archive)
}

fn visible_text(output: &egui::FullOutput) -> String {
    fn collect(shape: &egui::epaint::Shape, text: &mut String) {
        match shape {
            egui::epaint::Shape::Text(t) => {
                text.push_str(t.galley.text());
                text.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, text)),
            _ => {}
        }
    }
    let mut text = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut text);
    }
    text
}

fn rendered(readiness: &AmigaGameReadiness) -> (String, Option<AmigaFixRoute>) {
    let context = egui::Context::default();
    let mut fix = None;
    let output = context.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            fix = render(ui, readiness, false).0;
        });
    });
    (visible_text(&output), fix)
}

fn fsuae(model: &str, kickstart: AmigaKickstartState) -> AmigaProfileFacts {
    AmigaProfileFacts {
        emulator: AmigaEmulatorKind::FsUae,
        profile_id: "fs-uae".into(),
        eligible: true,
        executable_found: true,
        kickstart,
        machine_model: Some(model.into()),
        chipset: None,
        whdload_support_present: true,
    }
}

fn facts(profiles: Vec<AmigaProfileFacts>) -> AmigaEnvironmentFacts {
    AmigaEnvironmentFacts {
        profiles,
        discovery_available: true,
        whdload: None,
        adf_identity: None,
        chosen_trouble: Vec::new(),
    }
}

#[test]
fn only_amiga_family_platforms_get_the_card() {
    let path = Path::new("/games/x.adf");
    assert_eq!(
        machine(&game(path, "Amiga")),
        Some(AmigaCdMachine::OrdinaryAmiga)
    );
    assert_eq!(
        machine(&game(Path::new("x.cue"), "AmigaCD32")),
        Some(AmigaCdMachine::Cd32)
    );
    assert_eq!(machine(&game(Path::new("x.iso"), "PSP")), None);
    assert_eq!(AmigaMediaKind::from_path(path), AmigaMediaKind::Adf);
}

#[test]
fn headline_shows_machine_format_and_disk_count() {
    let single = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        Path::new("a.adf"),
        false,
        None,
        None,
    );
    assert_eq!(headline(&single), "Amiga · ADF floppy image · 1 disk");
    let guidance = DiscGuidance {
        headline: "3-disk game · order verified".into(),
        order_verified: true,
        order_confirmed: false,
        discs: (1..=3)
            .map(|n| DiscRow {
                label: format!("Disk {n}"),
                path: Some(PathBuf::from(format!("d{n}.adf"))),
                this_entry: n == 1,
                start: n == 1,
            })
            .collect(),
        next_discs: vec!["Disk 2".into(), "Disk 3".into()],
        missing_media: Vec::new(),
        conflicts: Vec::new(),
        provenance: Vec::new(),
        selected_launch_disc: None,
        problems: Vec::new(),
        launch: None,
    };
    let set = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        Path::new("d1.adf"),
        false,
        disk_facts(Some(&guidance)),
        None,
    );
    assert_eq!(headline(&set), "Amiga · ADF floppy image · 3 disks");
    let cd = assess_amiga_game(AmigaCdMachine::Cd32, Path::new("g.cue"), false, None, None);
    assert_eq!(headline(&cd), "Amiga CD32 · CD image");
}

#[test]
fn missing_firmware_card_links_to_existing_pages_and_offers_no_play() {
    let readiness = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        Path::new("a.adf"),
        false,
        None,
        Some(&facts(vec![fsuae("A500", AmigaKickstartState::Missing)])),
    );
    let (text, fix) = rendered(&readiness);
    assert!(fix.is_none());
    assert!(text.contains("Amiga game"), "{text}");
    assert!(text.contains("Kickstart"));
    assert!(text.contains("Check firmware"));
    assert!(text.contains("Open Mods & Patches"));
    assert!(text.contains("Not available"));
    // The card's Play row is a status, never a button label of its own.
    assert!(!text.lines().any(|line| line.trim() == "Play now"));
}

#[test]
fn wrong_machine_and_missing_emulator_route_to_emulator_setup() {
    let readiness = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        Path::new("a.adf"),
        false,
        None,
        Some(&facts(vec![fsuae(
            "CD32",
            AmigaKickstartState::PresentUnverified,
        )])),
    );
    let (text, _) = rendered(&readiness);
    assert!(text.contains("Wrong machine"), "{text}");
    assert!(text.contains("Set up emulator"));
    assert_eq!(
        route(AmigaFixRoute::EmulatorSetup, 9),
        Route::Section(Section::Emulators)
    );
    assert_eq!(
        route(AmigaFixRoute::Firmware, 9),
        Route::Section(Section::Firmware)
    );
    assert_eq!(
        route(AmigaFixRoute::MultiDisk, 9),
        Route::Section(Section::MultiDisc)
    );
    assert_eq!(
        route(AmigaFixRoute::Trainers, 9),
        Route::Task {
            section: Section::Mods,
            game: 9
        }
    );
}

#[test]
fn whdload_trainers_are_never_described_as_active_at_launch() {
    let mut environment = facts(vec![fsuae("A1200", AmigaKickstartState::PresentUnverified)]);
    environment.whdload = Some(WhdloadPackageFacts::Slaves(vec![WhdloadSlaveFacts {
        member_path: "Game/Game.Slave".into(),
        requires_aga: true,
        requires_68020: true,
    }]));
    let readiness = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        Path::new("Game.lha"),
        false,
        None,
        Some(&environment),
    );
    let (text, _) = rendered(&readiness);
    assert!(text.contains("Slave Game/Game.Slave found"), "{text}");
    assert!(text.contains("AGA chipset"));
    assert!(text.contains("not passed to FS-UAE or Amiberry"));
    assert!(text.contains("launch card"));
}

#[test]
fn blue_game_details_shows_the_card_at_1024_wide_without_changing_the_game() {
    use super::super::{library::Library, media_sources::MediaIndex};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Disposable.adf");
    std::fs::write(&path, vec![0u8; 901_120]).unwrap();
    let before = std::fs::read(&path).unwrap();
    let context = egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    app.simple = super::super::simple_shell::ShellState::default();
    let mut archive = super::super::tests::archive(91, "Disposable Amiga", Some("Amiga"));
    archive.absolute_path = path.clone();
    archive.archive_kind = "direct_file".into();
    let record = archive.clone();
    app.library = Arc::new(Library::new(vec![archive]));
    app.artwork.index = Some(Arc::new(MediaIndex::default()));
    app.router.current = Route::Game(91);
    let output = context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 3000.0),
            )),
            ..Default::default()
        },
        |ctx| app.show(ctx),
    );
    let text = visible_text(&output);
    assert!(text.contains("Amiga game"), "{text}");
    assert!(text.contains("Amiga · ADF floppy image · 1 disk"));
    assert!(text.contains("Play"));
    assert_eq!(app.router.current, Route::Game(91));
    assert_eq!(app.library.game(91).unwrap().archive, record);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

/// The guidance the library builds for synthetic ADFs known only by name.
fn named_adf_guidance(label: &str, names: &[&str]) -> (DiscGuidance, PathBuf) {
    use crate::multidisc_launch_view::{MultiDiscLaunchContext, guidance, sets_from, tests};
    let root = tests::temp_root(label);
    let paths: Vec<PathBuf> = names.iter().map(|name| root.join(name)).collect();
    for path in &paths {
        std::fs::write(path, [0u8; 16]).unwrap();
    }
    let archives = tests::catalogue_archives(&paths);
    let sets = sets_from(&[], &archives);
    let context = MultiDiscLaunchContext::for_content(&sets, &paths[0], &archives)
        .expect("named disks form a set");
    (
        guidance(&context.sets[0], &paths[0], None),
        paths[0].clone(),
    )
}

#[test]
fn a_set_with_a_missing_disk_is_never_called_complete_or_only_unordered() {
    let facts = facts(vec![fsuae("A500", AmigaKickstartState::PresentUnverified)]);
    let mut wrong = Vec::new();
    for (label, names) in [
        ("amiga-lone", &["Game (Disk 1 of 3).adf"][..]),
        (
            "amiga-gap",
            &["Game (Disk 1 of 3).adf", "Game (Disk 3 of 3).adf"][..],
        ),
    ] {
        let (guidance, content) = named_adf_guidance(label, names);
        assert!(!guidance.missing_media.is_empty(), "{label}: {guidance:?}");
        let readiness = assess_amiga_game(
            AmigaCdMachine::OrdinaryAmiga,
            &content,
            false,
            disk_facts(Some(&guidance)),
            Some(&facts),
        );
        let row = readiness.check(AmigaCheckKind::Disks).unwrap();
        if row.state != AmigaCheckState::Blocked
            || !row.detail.contains("incomplete")
            || row.route != Some(AmigaFixRoute::MultiDisk)
        {
            wrong.push(format!("{label}: {row:?}"));
        }
        assert!(!readiness.launch_route_exists, "{label}");
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn a_complete_name_only_set_stays_a_warning_not_a_blocker() {
    let facts = facts(vec![fsuae("A500", AmigaKickstartState::PresentUnverified)]);
    let (guidance, content) = named_adf_guidance(
        "amiga-full",
        &["Game (Disk 1 of 2).adf", "Game (Disk 2 of 2).adf"],
    );
    assert!(guidance.missing_media.is_empty(), "{guidance:?}");
    let readiness = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        &content,
        false,
        disk_facts(Some(&guidance)),
        Some(&facts),
    );
    let row = readiness.check(AmigaCheckKind::Disks).unwrap();
    assert_eq!(row.state, AmigaCheckState::Warning, "{row:?}");
    assert!(row.detail.contains("not verified"), "{row:?}");
}

#[test]
fn a_dat_proven_disk_in_an_incomplete_name_group_keeps_both_claims_apart() {
    let (guidance, content) = named_adf_guidance(
        "amiga-proven-gap",
        &["Game (Disk 1 of 3).adf", "Game (Disk 3 of 3).adf"],
    );
    assert_eq!(guidance.missing_media.len(), 1, "{guidance:?}");
    assert!(!guidance.order_verified);
    let mut proven = facts(vec![fsuae("A500", AmigaKickstartState::PresentUnverified)]);
    proven.adf_identity = Some(Ok("Game (1990)(Publisher)".into()));
    let grouped = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        &content,
        false,
        disk_facts(Some(&guidance)),
        Some(&proven),
    );
    let alone = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        &content,
        false,
        None,
        Some(&proven),
    );
    let disks = grouped.check(AmigaCheckKind::Disks).unwrap();
    assert_eq!(disks.state, AmigaCheckState::Warning, "{disks:?}");
    assert_eq!(
        grouped.check(AmigaCheckKind::Play),
        alone.check(AmigaCheckKind::Play)
    );
    let (text, _) = rendered(&grouped);
    assert!(text.contains("The disk grouping puts this disk with other disk files and suggests 1 more disk is missing"), "{text}");
    assert!(text.contains("complete single-disk game"), "{text}");
    assert!(text.contains("Play uses this disk only"), "{text}");
    assert!(!text.contains("Play stays unavailable"), "{text}");
}

#[test]
fn a_dat_proven_disk_with_an_unavailable_sibling_keeps_its_play_claim() {
    use crate::multidisc_launch_view::{MultiDiscLaunchContext, guidance, sets_from, tests};
    let guidance_fn = guidance;
    let root = tests::temp_root("amiga-proven-unavailable");
    let paths: Vec<PathBuf> = ["Game (Disk 1 of 2).adf", "Game (Disk 2 of 2).adf"]
        .iter()
        .map(|name| root.join(name))
        .collect();
    for path in &paths {
        std::fs::write(path, [0u8; 16]).unwrap();
    }
    let archives = tests::catalogue_archives(&paths);
    let sets = sets_from(&[], &archives);
    let context = MultiDiscLaunchContext::for_content(&sets, &paths[0], &archives).unwrap();
    // The sibling disappears after the library scan.
    std::fs::remove_file(&paths[1]).unwrap();
    let guidance = guidance(&context.sets[0], &paths[0], None);
    assert_eq!(guidance.problems.len(), 1, "{guidance:?}");
    assert!(guidance.missing_media.is_empty(), "{guidance:?}");

    let mut proven = facts(vec![fsuae("A500", AmigaKickstartState::PresentUnverified)]);
    proven.adf_identity = Some(Ok("Game (1990)(Publisher)".into()));
    let grouped = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        &paths[0],
        false,
        disk_facts(Some(&guidance)),
        Some(&proven),
    );
    let alone = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        &paths[0],
        false,
        None,
        Some(&proven),
    );
    assert_eq!(
        grouped.check(AmigaCheckKind::Disks).map(|row| row.state),
        Some(AmigaCheckState::Warning)
    );
    assert_eq!(
        grouped.check(AmigaCheckKind::Play),
        alone.check(AmigaCheckKind::Play)
    );
    let (text, _) = rendered(&grouped);
    assert!(text.contains("1 disk file that is not available"), "{text}");
    assert!(text.contains("complete single-disk game"), "{text}");
    assert!(!text.contains("Play stays unavailable"), "{text}");

    assert!(!text.contains("File names"), "{text}");

    // If this disk itself is the one that vanished, the card blocks again.
    std::fs::write(&paths[1], [0u8; 16]).unwrap();
    std::fs::remove_file(&paths[0]).unwrap();
    let guidance_self = guidance_fn(&context.sets[0], &paths[0], None);
    let facts_self = disk_facts(Some(&guidance_self)).unwrap();
    assert!(facts_self.this_disk_unavailable, "{guidance_self:?}");
    let gone = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        &paths[0],
        false,
        Some(facts_self),
        Some(&proven),
    );
    assert_eq!(
        gone.check(AmigaCheckKind::Disks).map(|row| row.state),
        Some(AmigaCheckState::Blocked)
    );
    std::fs::write(&paths[0], [0u8; 16]).unwrap();
    std::fs::remove_file(&paths[1]).unwrap();

    // Without DAT proof the unavailable sibling still blocks the card.
    let unproven = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        &paths[0],
        false,
        disk_facts(Some(&guidance)),
        Some(&facts(vec![fsuae(
            "A500",
            AmigaKickstartState::PresentUnverified,
        )])),
    );
    assert_eq!(
        unproven.check(AmigaCheckKind::Disks).map(|row| row.state),
        Some(AmigaCheckState::Blocked)
    );
}

#[test]
fn a_verified_disk_set_never_promises_disk_swapping() {
    let guidance = DiscGuidance {
        headline: "2-disk game · order verified".into(),
        order_verified: true,
        order_confirmed: false,
        discs: (1..=2)
            .map(|n| DiscRow {
                label: format!("Disk {n}"),
                path: Some(PathBuf::from(format!("d{n}.adf"))),
                this_entry: n == 1,
                start: n == 1,
            })
            .collect(),
        next_discs: vec!["Disk 2".into()],
        missing_media: Vec::new(),
        conflicts: Vec::new(),
        provenance: Vec::new(),
        selected_launch_disc: None,
        problems: Vec::new(),
        launch: None,
    };
    let readiness = assess_amiga_game(
        AmigaCdMachine::OrdinaryAmiga,
        Path::new("d1.adf"),
        false,
        disk_facts(Some(&guidance)),
        Some(&facts(vec![fsuae(
            "A500",
            AmigaKickstartState::PresentUnverified,
        )])),
    );
    let (text, _) = rendered(&readiness);
    assert!(!text.contains("F12"), "{text}");
    assert!(!text.to_lowercase().contains("change disks"), "{text}");
    assert!(
        text.contains("does not start multi-disk Amiga games"),
        "{text}"
    );
    assert!(!readiness.launch_route_exists);
}

fn zipped(machine: AmigaCdMachine, copy: PreparedCopy) -> AmigaGameReadiness {
    let mut readiness = assess_amiga_game(machine, Path::new("g.zip"), false, None, None);
    apply_prepared_copy(&mut readiness, copy);
    readiness
}

fn row(
    readiness: &AmigaGameReadiness,
    kind: AmigaCheckKind,
) -> &archivefs_core::amiga_game_readiness::AmigaCheck {
    readiness
        .checks
        .iter()
        .find(|check| check.kind == kind)
        .expect("the row is present")
}

#[test]
fn a_zipped_cd32_disc_with_a_prepared_copy_is_shown_as_ready_from_it() {
    let readiness = zipped(AmigaCdMachine::Cd32, PreparedCopy::Ready);
    let media = row(&readiness, AmigaCheckKind::Media);
    assert_eq!(media.state, AmigaCheckState::Ready);
    assert_eq!(media.detail, PREPARED_COPY_READY);
    let play = row(&readiness, AmigaCheckKind::Play);
    assert_eq!(play.state, AmigaCheckState::Warning);
    assert_eq!(play.detail, PREPARED_COPY_PLAY);
    let (text, _) = rendered(&readiness);
    assert!(text.contains("Ready from a prepared copy"), "{text}");
    assert!(!text.contains("not started from inside a ZIP"), "{text}");
    assert!(!text.contains("Extract the disc image"), "{text}");

    // With no FS-UAE or Amiberry set up, an unprepared disc says so; a
    // prepared one, which those emulators do not start, shows no red row.
    let none_set_up = facts(Vec::new());
    let mut unprepared = assess_amiga_game(
        AmigaCdMachine::Cd32,
        Path::new("g.zip"),
        false,
        None,
        Some(&none_set_up),
    );
    let mut prepared = unprepared.clone();
    apply_prepared_copy(&mut unprepared, PreparedCopy::Missing);
    assert_eq!(
        row(&unprepared, AmigaCheckKind::Emulator).state,
        AmigaCheckState::Blocked
    );
    apply_prepared_copy(&mut prepared, PreparedCopy::Ready);
    assert!(
        prepared
            .checks
            .iter()
            .all(|check| check.state != AmigaCheckState::Blocked),
        "{prepared:?}"
    );
}

#[test]
fn a_zipped_cd32_disc_without_a_usable_copy_keeps_its_warning_and_points_to_game_recovery() {
    // Never prepared, or prepared and since gone stale: the lookup answers
    // "missing" for both (the journey tests prove the stale half on disk).
    let readiness = zipped(AmigaCdMachine::Cd32, PreparedCopy::Missing);
    let media = row(&readiness, AmigaCheckKind::Media);
    assert_eq!(media.state, AmigaCheckState::Blocked);
    assert!(media.detail.contains("not started from inside a ZIP"));
    assert!(media.detail.contains("Game recovery"), "{}", media.detail);
    assert_eq!(
        row(&readiness, AmigaCheckKind::Play).state,
        AmigaCheckState::Blocked
    );
    let (text, _) = rendered(&readiness);
    assert!(!text.contains("Ready from a prepared copy"), "{text}");
}

#[test]
fn a_prepared_copy_changes_nothing_for_other_amiga_entries() {
    let cases: [(AmigaCdMachine, &str); 5] = [
        (AmigaCdMachine::OrdinaryAmiga, "g.zip"),
        (AmigaCdMachine::OrdinaryAmiga, "a.adf"),
        (AmigaCdMachine::OrdinaryAmiga, "g.lha"),
        (AmigaCdMachine::Cd32, "g.cue"),
        (AmigaCdMachine::Cd32, "a.adf"),
    ];
    for (machine, name) in cases {
        let plain = assess_amiga_game(machine, Path::new(name), false, None, None);
        for copy in [
            PreparedCopy::Ready,
            PreparedCopy::Missing,
            PreparedCopy::NotApplicable,
        ] {
            let mut changed = plain.clone();
            apply_prepared_copy(&mut changed, copy);
            assert_eq!(changed, plain, "{machine:?} {name} {copy:?}");
        }
    }
    // Game recovery has nothing for a CDTV ZIP: its refusal stays as it was.
    let cdtv = assess_amiga_game(AmigaCdMachine::Cdtv, Path::new("g.zip"), false, None, None);
    let mut same = cdtv.clone();
    apply_prepared_copy(&mut same, PreparedCopy::NotApplicable);
    assert_eq!(same, cdtv);
    // Nor would the card change it if it were ever told a copy is ready.
    for copy in [PreparedCopy::Ready, PreparedCopy::Missing] {
        let mut same = cdtv.clone();
        apply_prepared_copy(&mut same, copy);
        assert_eq!(same, cdtv, "{copy:?}");
    }
    assert_eq!(
        prepared_copy(Path::new("/nowhere/g.zip"), "Amiga", false),
        PreparedCopy::NotApplicable
    );
    assert_eq!(
        prepared_copy(Path::new("/nowhere/g.cue"), "AmigaCD32", false),
        PreparedCopy::NotApplicable
    );
}

#[test]
fn a_cd32_zip_whose_scan_did_not_finish_keeps_its_scan_warning() {
    // The Launch page does not use a prepared copy for such a file, so the
    // card must not call it ready or point at game recovery either.
    assert_eq!(
        prepared_copy(Path::new("/nowhere/g.zip"), "AmigaCD32", true),
        PreparedCopy::NotApplicable
    );
    let unfinished = assess_amiga_game(AmigaCdMachine::Cd32, Path::new("g.zip"), true, None, None);
    let media = row(&unfinished, AmigaCheckKind::Media);
    assert_eq!(media.state, AmigaCheckState::Blocked);
    assert!(media.detail.contains("could not finish reading"));
    let mut shown = unfinished.clone();
    apply_prepared_copy(&mut shown, PreparedCopy::NotApplicable);
    assert_eq!(shown, unfinished);
}
