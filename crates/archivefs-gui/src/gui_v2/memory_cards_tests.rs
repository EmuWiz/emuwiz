//! Synthetic cards in temporary folders only.

use super::*;
use std::fs;
use std::time::{Duration, Instant};

/// A formatted PS1 card, with one one-block save when `name` is given.
pub(in crate::gui_v2) fn ps1_card(name: &[u8]) -> Vec<u8> {
    fn seal(frame: &mut [u8]) {
        frame[127] = frame[..127].iter().fold(0, |sum, byte| sum ^ byte);
    }
    let mut card = vec![0u8; 131_072];
    card[..2].copy_from_slice(b"MC");
    seal(&mut card[..128]);
    for slot in 1..=15 {
        let frame = &mut card[slot * 128..(slot + 1) * 128];
        frame[0] = 0xA0;
        frame[8] = 0xFF;
        frame[9] = 0xFF;
        seal(frame);
    }
    if !name.is_empty() {
        let frame = &mut card[128..256];
        frame[0] = 0x51;
        frame[4..8].copy_from_slice(&8192u32.to_le_bytes());
        frame[10..10 + name.len()].copy_from_slice(name);
        seal(frame);
        card[8192..8196].copy_from_slice(&[b'S', b'C', 0x11, 1]);
        card[8196..8205].copy_from_slice(b"Test Save");
    }
    card
}

struct Scene {
    _dir: tempfile::TempDir,
    game: PathBuf,
    empty: PathBuf,
    folders: Folders,
    state: State,
    ctx: egui::Context,
}

fn scene() -> Scene {
    let dir = tempfile::tempdir().unwrap();
    let cards = dir.path().join("cards");
    fs::create_dir(&cards).unwrap();
    let game = cards.join("game.mcd");
    let empty = cards.join("empty.mcd");
    fs::write(&game, ps1_card(b"BASLUS-00067SAVE")).unwrap();
    fs::write(&empty, ps1_card(b"")).unwrap();
    // Same size as a PS1 card, but another system's save: must not be listed.
    fs::write(cards.join("gba.srm"), vec![0xFFu8; 131_072]).unwrap();
    let folders = Folders {
        backups: dir.path().join("backups"),
        exports: dir.path().join("exports"),
        copies: dir.path().join("copies"),
    };
    Scene {
        state: State::for_folder(cards, folders.clone()),
        _dir: dir,
        game,
        empty,
        folders,
        // The page's text styles (card titles) come with the theme.
        ctx: {
            let ctx = egui::Context::default();
            crate::ui::theme::apply(&ctx);
            ctx
        },
    }
}

fn wait(state: &mut State) {
    let started = Instant::now();
    while state.job.is_some() {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "worker did not finish"
        );
        std::thread::sleep(Duration::from_millis(5));
        state.poll();
    }
}

fn done(state: &State) -> &str {
    match &state.message {
        Some((true, text)) => text,
        other => panic!("expected a success message, got {other:?}"),
    }
}

#[test]
fn page_finds_reads_backs_up_exports_and_copies_without_changing_a_card() {
    let mut scene = scene();
    let (game_before, empty_before) = (
        fs::read(&scene.game).unwrap(),
        fs::read(&scene.empty).unwrap(),
    );
    let state = &mut scene.state;

    state.refresh(&scene.ctx);
    wait(state);
    let found: Vec<_> = state
        .cards
        .iter()
        .map(|card| {
            card.path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(found, ["empty.mcd", "game.mcd"]);

    state.open(&scene.ctx, scene.game.clone());
    wait(state);
    let report = state.report.as_ref().unwrap().as_ref().unwrap();
    assert_eq!(report.health, CardHealth::Healthy, "{:?}", report.notes);
    assert_eq!(report.saves[0].title.as_deref(), Some("Test Save"));
    assert_eq!(report.saves[0].product_code.as_deref(), Some("SLUS-00067"));

    state.back_up(&scene.ctx);
    wait(state);
    assert!(done(state).contains("Backup saved and verified"));
    assert_eq!(state.backups.len(), 1);
    assert_eq!(
        fs::read(&state.backups[0].backup_file).unwrap(),
        game_before
    );
    let record = state.backups[0].record_file();
    state.check(&scene.ctx, record.clone());
    wait(state);
    assert!(state.checks[&record].contains("intact"));

    state.export(&scene.ctx, "BASLUS-00067SAVE".into(), "mcs");
    wait(state);
    let exported = scene.folders.exports.join("BASLUS-00067SAVE.mcs");
    assert!(done(state).contains("Exported BASLUS-00067SAVE"));
    assert_eq!(fs::metadata(&exported).unwrap().len(), 128 + 8192);
    // A second export never overwrites the first.
    state.export(&scene.ctx, "BASLUS-00067SAVE".into(), "mcs");
    wait(state);
    assert!(
        scene
            .folders
            .exports
            .join("BASLUS-00067SAVE-2.mcs")
            .exists()
    );

    state.open(&scene.ctx, scene.empty.clone());
    wait(state);
    state.import_file = exported.display().to_string();
    state.import(&scene.ctx);
    wait(state);
    assert!(done(state).contains("The card you opened is unchanged"));
    let new_card = scene.folders.copies.join("empty-with-BASLUS-00067SAVE.mcd");
    let copy = manager::read_card(&new_card).unwrap();
    assert_eq!(copy.health, CardHealth::Healthy, "{:?}", copy.notes);
    assert_eq!(copy.saves[0].name, "BASLUS-00067SAVE");

    assert_eq!(fs::read(&scene.game).unwrap(), game_before);
    assert_eq!(fs::read(&scene.empty).unwrap(), empty_before);

    // A file that is not a save is refused in plain words; nothing is written.
    state.import_file = scene.game.display().to_string();
    state.import(&scene.ctx);
    wait(state);
    assert!(matches!(&state.message, Some((false, text)) if text.contains("No new card was made")));
    assert_eq!(fs::read_dir(&scene.folders.copies).unwrap().count(), 1);
}

#[test]
fn page_shows_the_card_its_saves_and_the_actions() {
    let mut scene = scene();
    scene.state.refresh(&scene.ctx);
    wait(&mut scene.state);
    scene.state.open(&scene.ctx, scene.game.clone());
    wait(&mut scene.state);
    scene.state.started = true;

    let output = scene.ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 1600.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut scene.state, None));
        },
    );
    fn text(shape: &egui::epaint::Shape, output: &mut String) {
        match shape {
            egui::epaint::Shape::Text(text) => {
                output.push_str(text.galley.text());
                output.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => shapes.iter().for_each(|shape| text(shape, output)),
            _ => {}
        }
    }
    let mut visible = String::new();
    for clipped in output.shapes {
        text(&clipped.shape, &mut visible);
    }
    for expected in [
        "Memory Cards",
        "See what is on your memory cards, and back them up.",
        "Cards found (2)",
        "Readable",
        "Details",
        "14 of 15 blocks free",
        "Test Save",
        "SLUS-00067",
        "America",
        "Back up this card",
        "Export .mcs",
        "Add a save to a copy of this card",
        "Make the new card",
        "Other card editors",
        "EmuWiz does not include or download them",
    ] {
        assert!(
            visible.contains(expected),
            "missing {expected:?} in:\n{visible}"
        );
    }
    assert!(!visible.contains("gba.srm"));
    // The technical items are one click away, not on the page.
    for hidden in ["BASLUS-00067SAVE", "two independent readers", "game.mcd"] {
        assert!(!visible.contains(hidden), "{hidden:?} is shown:\n{visible}");
    }
}

/// Where the tile headings land when the page is `width` wide.
fn tile_positions(scene: &mut Scene, width: f32) -> (Vec<(String, egui::Pos2)>, String) {
    fn collect(shape: &egui::epaint::Shape, found: &mut Vec<(String, egui::Pos2)>) {
        match shape {
            egui::epaint::Shape::Text(text) => {
                found.push((text.galley.text().to_string(), text.pos));
            }
            egui::epaint::Shape::Vec(shapes) => {
                shapes.iter().for_each(|shape| collect(shape, found))
            }
            _ => {}
        }
    }
    scene.state.started = true;
    let output = scene.ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 1600.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, &mut scene.state, None));
        },
    );
    let mut found = Vec::new();
    for clipped in output.shapes {
        collect(&clipped.shape, &mut found);
    }
    let all = found
        .iter()
        .map(|(text, _)| text.replace('\u{a0}', " "))
        .collect::<Vec<_>>()
        .join("\n");
    (found, all)
}

#[test]
fn tiles_wrap_into_rows_and_say_what_is_on_each_card() {
    let mut scene = scene();
    scene.state.refresh(&scene.ctx);
    wait(&mut scene.state);
    // Both tiles are headed by the card ("PlayStation card 1"...); the game on
    // the first is named beneath it. Tiles are painted in page order.
    let headings = |found: &[(String, egui::Pos2)]| {
        found
            .iter()
            .filter(|(text, _)| text.starts_with("PlayStation card "))
            .map(|(_, at)| at.y)
            .collect::<Vec<_>>()
    };
    let (wide, text) = tile_positions(&mut scene, 1400.0);
    assert!(text.contains("PlayStation (2)"), "{text}");
    assert!(text.contains("1 save · 128 KB"), "{text}");
    assert!(text.contains("Empty · 128 KB"), "{text}");
    assert!(
        text.contains("Test Save"),
        "the game is named beneath: {text}"
    );
    let wide = headings(&wide);
    assert_eq!(wide.len(), 2, "{wide:?}");
    assert_eq!(
        wide[0], wide[1],
        "two tiles fit side by side on a wide page"
    );
    let (narrow, _) = tile_positions(&mut scene, 330.0);
    // Cards with saves come first, so the empty card is the one that wraps.
    let narrow = headings(&narrow);
    assert_eq!(narrow.len(), 2, "{narrow:?}");
    assert!(
        narrow[1] > narrow[0],
        "a narrow page wraps the second tile onto its own row, the empty card last"
    );
}

#[test]
fn a_console_filter_hides_the_other_consoles_cards() {
    let mut scene = scene();
    scene.state.refresh(&scene.ctx);
    wait(&mut scene.state);
    scene.state.filter = Some(super::super::card_picture::CardLook::Vmu);
    let (_, text) = tile_positions(&mut scene, 1400.0);
    assert!(!text.contains("empty") && !text.contains("game"), "{text}");
}

#[test]
fn the_empty_card_is_drawn_quieter_and_after_the_card_with_saves() {
    let mut scene = scene();
    scene.state.refresh(&scene.ctx);
    wait(&mut scene.state);
    assert_eq!(scene.state.gists[&scene.empty].saves, Some(0));
    assert_eq!(scene.state.gists[&scene.game].saves, Some(1));
    let (found, _) = tile_positions(&mut scene, 1400.0);
    let at = |name: &str| {
        found
            .iter()
            .find(|(text, _)| text.starts_with(name))
            .unwrap()
            .1
    };
    assert!(
        at("Test Save").x < at("PlayStation card").x,
        "the card with a save comes first"
    );
}

#[test]
fn the_picture_memory_of_save_icons_is_limited() {
    let ctx = egui::Context::default();
    let icon = VmuIcon {
        save_name: "x".into(),
        frames: vec![vec![255u8; 32 * 32 * 4]],
        speed: 0,
    };
    let mut pictures = super::super::save_icon::SaveIcons::default();
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(54.0));
            for at in 0..1500 {
                pictures.paint_in(ui, rect, &format!("card:{at}"), &icon);
            }
            assert!(pictures.held() <= 400, "{} held", pictures.held());
            assert!(pictures.held() > 0);
        });
    });
}

#[test]
fn a_card_is_named_in_the_players_words_never_by_its_file() {
    use super::super::card_art::Match;
    use super::super::card_picture::CardLook;
    let verified = Match {
        game: 1,
        title: "Resident Evil 4".into(),
        by_name: false,
    };
    let by_name = Match {
        by_name: true,
        ..verified.clone()
    };
    // The library's own name for a game whose code it verified.
    assert_eq!(
        card_name(
            CardLook::Ps2,
            Some("SYSTEM DATA"),
            std::slice::from_ref(&verified),
            1
        ),
        "Resident Evil 4"
    );
    // A picture chosen only by name does not name the card.
    assert_eq!(
        card_name(CardLook::Ps2, Some("SYSTEM DATA"), &[by_name], 1),
        "SYSTEM DATA"
    );
    // No game: the console and the place among its cards, not the file.
    assert_eq!(
        card_name(CardLook::Ps2, None, &[], 2),
        "PlayStation 2 card 2"
    );
    assert_eq!(card_name(CardLook::Vmu, None, &[], 1), "Dreamcast card 1");
    assert_eq!(card_name(CardLook::Other, None, &[], 3), "Memory card 3");
    assert_eq!(
        card_name(CardLook::Ps1, Some("  "), &[], 1),
        "PlayStation card 1"
    );
}

/// Review A2: listing program folders for card editors is one bounded job;
/// one that does not answer is given up, and simply no editor is offered.
#[test]
fn a_card_editor_search_that_does_not_answer_offers_no_editor() {
    let gate = std::sync::Arc::new(archivefs_core::bounded_paths::PathGate::new());
    let (release, held) = std::sync::mpsc::channel::<()>();
    let started = Instant::now();
    let tools = archivefs_core::bounded_paths::with_gate(&gate, || {
        card_editors_within(Duration::from_millis(300), move || {
            let _ = held.recv();
            Vec::new()
        })
    });
    assert!(started.elapsed() < Duration::from_secs(2), "held up");
    assert!(tools.is_empty());
    assert_eq!(gate.jobs_not_answering(), [CARD_EDITORS_JOB.to_string()]);
    let _ = release.send(());
}

/// Review A3: cards only a given-up emulator search found are kept, marked
/// "not checked", and the page does not say no cards were found; GameCube
/// cards and N64 paks are kept when their search was given up (A1).
#[test]
fn cards_of_a_given_up_emulator_search_are_kept_and_marked() {
    use archivefs_core::memory_card_manager::CardFormat;
    use archivefs_core::memory_card_manager::seen_cards::{SeenCard, SeenDevice};
    use archivefs_core::persistent_state_inventory::StateEmulator;
    let card = |path: &str, emulator: &str| FoundCard {
        path: PathBuf::from(path),
        emulator: Some(emulator.to_string()),
        format: CardFormat::Ps1Raw,
        size_bytes: 131_072,
    };
    let before = vec![
        // The names the card search really gives (review: not made up).
        card("/cards/ds/a.mcd", StateEmulator::DuckStation.as_str()),
        card("/cards/pcsx2/b.mcd", StateEmulator::Pcsx2.as_str()),
    ];
    let gc = SeenCard {
        path: PathBuf::from("/gc/Card A.raw"),
        emulator: "Dolphin",
        device: SeenDevice::GameCube { blocks: 59 },
        size_bytes: 524_288,
        contents: None,
        lines: Vec::new(),
    };
    let mut cards = Vec::new();
    let mut seen = Vec::new();
    let not_checked = keep_from_last_search(
        &mut cards,
        before,
        &mut seen,
        vec![gc],
        &[],
        &[
            // The name the DuckStation discovery job is given up under.
            StateEmulator::DuckStation.as_str().to_string(),
            discovery::SEEN_CARDS_JOB.to_string(),
        ],
    );
    let kept: Vec<_> = cards.iter().map(|c| c.path.clone()).collect();
    assert_eq!(
        kept,
        [PathBuf::from("/cards/ds/a.mcd")],
        "PCSX2 answered: its card is gone"
    );
    assert_eq!(seen.len(), 1);
    assert!(not_checked.contains(&PathBuf::from("/cards/ds/a.mcd")));
    assert!(not_checked.contains(&PathBuf::from("/gc/Card A.raw")));
}

/// A5 (review of #1378): a card that was opened, whose drive then stops
/// answering: Back up, Export and Import refuse at once, plainly, and
/// nothing is written anywhere (no backup, export or new card).
#[test]
fn an_open_card_on_a_silent_drive_refuses_every_step_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let drive = dir.path().join("drive");
    fs::create_dir(&drive).unwrap();
    let card = drive.join("card.mcd");
    fs::write(&card, vec![0u8; 128 * 1024]).unwrap();
    let save_file = dir.path().join("save.mcs");
    fs::write(&save_file, b"save").unwrap();
    let folders = Folders {
        backups: dir.path().join("backups"),
        exports: dir.path().join("exports"),
        copies: dir.path().join("copies"),
    };
    archivefs_core::bounded_paths::pretend_not_answering_for_tests(&drive);
    let started = Instant::now();
    let refused = |result: &Result<_, String>| match result {
        Err(why) => assert!(
            why.contains("is not answering, so nothing was changed"),
            "{why}"
        ),
        Ok(_) => panic!("not refused"),
    };
    match backup_job(&card, &folders) {
        Outcome::Backup(result, _) => refused(&result.map(|_| ())),
        _ => panic!("not a backup outcome"),
    }
    match export_job(&card, &folders, "SAVE", "mcs") {
        Outcome::Export(result) => refused(&result.map(|_| ())),
        _ => panic!("not an export outcome"),
    }
    match import_job(&card, &folders, &save_file, true) {
        Outcome::Import(result) => refused(&result.map(|_| ())),
        _ => panic!("not an import outcome"),
    }
    assert!(started.elapsed() < Duration::from_secs(2), "held up");
    for folder in [&folders.backups, &folders.exports, &folders.copies] {
        assert!(!folder.exists(), "{} was written", folder.display());
    }
    assert_eq!(fs::read_dir(&drive).unwrap().count(), 1);
}

/// Owner 2026-12-25: a card marked Empty showed a game's cover. An empty card
/// named after a game says so in words; a card with saves or one not read
/// says nothing of the kind.
#[test]
fn an_empty_card_names_its_game_in_words_and_never_as_a_save() {
    use super::super::card_art::Match;
    let covers = [Match {
        game: 7,
        title: "Made-Up Racer".into(),
        by_name: true,
    }];
    assert_eq!(
        empty_card_for(0, true, &covers).as_deref(),
        Some("Card for Made-Up Racer · nothing saved on it yet")
    );
    assert_eq!(empty_card_for(1, true, &covers), None);
    assert_eq!(empty_card_for(0, false, &covers), None);
    assert_eq!(empty_card_for(0, true, &[]), None);
}
