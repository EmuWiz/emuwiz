//! Synthetic saves in temporary folders only.

use super::*;
use archivefs_core::save_library::EmulatorProfile;
use archivefs_core::save_library::storage::Mounts;
use std::ffi::OsString;
use std::fs;
use std::time::Duration;

/// A DuckStation state with a 2×2 screenshot.
fn state_file(title: &str, serial: &str, game: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(0x4343_5544u32.to_le_bytes());
    bytes.extend(94u32.to_le_bytes());
    for (text, size) in [(title, 128), (serial, 32)] {
        let mut field = text.as_bytes().to_vec();
        field.resize(size, 0);
        bytes.extend(&field);
    }
    let length = game.len() as u32;
    for word in [length, 224, 0, 0, 2, 2, 16, 224 + length, 0, 0, 0, 0, 0, 0] {
        bytes.extend(u32::to_le_bytes(word));
    }
    bytes.extend(game.as_bytes());
    bytes.extend([120; 16]);
    bytes
}

struct Scene {
    _dir: tempfile::TempDir,
    root: PathBuf,
    ctx: egui::Context,
    state: State,
}

/// Artwork that finds nothing, so a test never reads a developer's own images.
fn no_artwork(ctx: &egui::Context) -> crate::gui_v2::artwork::Artwork {
    crate::gui_v2::artwork::Artwork::with_indexer(
        ctx.clone(),
        None,
        std::sync::Arc::new(|_| crate::gui_v2::media_sources::MediaIndex::default()),
    )
}

fn scene() -> Scene {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let duck = root.join("duck");
    fs::create_dir_all(duck.join("savestates")).unwrap();
    fs::create_dir_all(duck.join("memcards")).unwrap();
    fs::write(
        duck.join("savestates/SLES-03784_2.sav"),
        state_file("Star Racer", "SLES-03784", "/games/Star.chd"),
    )
    .unwrap();
    fs::write(
        duck.join("memcards/game.mcd"),
        super::super::memory_cards::tests::ps1_card(b"BASLUS-00067SAVE"),
    )
    .unwrap();
    let mut state = State::for_test(
        SearchRoots {
            profiles: vec![EmulatorProfile {
                emulator: StateEmulator::DuckStation,
                root: duck,
            }],
            ..SearchRoots::default()
        },
        Folders {
            card_backups: root.join("data/card-backups"),
            backups: root.join("data/backups"),
            exports: root.join("data/exports"),
            links: root.join("data/links.json"),
            journals: root.join("data/card-changes"),
            recoveries: root.join("data/kept-progress"),
            finder_sessions: None,
        },
    );
    let mut checker = DiscChecker::new(
        std::env::current_exe().unwrap(),
        [
            "--exact",
            "gui_v2::save_manager::tests::disc_check_entry",
            "--nocapture",
            "--test-threads=1",
        ]
        .map(OsString::from)
        .to_vec(),
    );
    checker
        .environment
        .push(("EMUWIZ_DISC_CHECK_CHILD".into(), "1".into()));
    state.checker = Some(checker);
    Scene {
        _dir: dir,
        root,
        ctx: egui::Context::default(),
        state,
    }
}

/// Not a test normally; the disc reader when a test starts it.
#[test]
fn disc_check_entry() {
    if std::env::var_os("EMUWIZ_DISC_CHECK_CHILD").is_some() {
        let mut arguments: Vec<OsString> = std::env::args_os().collect();
        let own = arguments.split_off(arguments.len() - 3);
        archivefs_core::save_library::disc_check::run_helper(&own).unwrap();
    }
}

fn wait(state: &mut State, ctx: &egui::Context) {
    // Only a guard against a worker that never finishes: on a busy CI runner
    // one of these waits can take more than 20 seconds.
    let end = Instant::now() + Duration::from_secs(120);
    let working = |state: &State| {
        state.job.is_some()
            || !state.disc_jobs.is_empty()
            || state.shots_job.is_some()
            || state.matching()
            || state.links_unsaved
            || state.links_job.is_some()
            || state.look_again
    };
    while working(state) {
        state.poll(ctx);
        assert!(Instant::now() < end, "the worker did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn originals(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for folder in ["duck/savestates", "duck/memcards"] {
        for entry in fs::read_dir(root.join(folder)).unwrap().flatten() {
            out.push((entry.path(), fs::read(entry.path()).unwrap()));
        }
    }
    out.sort();
    out
}

fn draw(scene: &mut Scene, width: f32) -> String {
    let mut texts = String::new();
    let state = &mut scene.state;
    let output = scene.ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width, 2400.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show(ui, state, &mut no_artwork(ui.ctx()));
            });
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
    for clipped in output.shapes {
        text(&clipped.shape, &mut texts);
    }
    texts
}

/// A floating area is only measured, not painted, on its first frame: shows
/// it once, so that the next frame has it.
fn measure_notice(scene: &mut Scene) {
    scene.state.message = Some((true, "measured".into()));
    draw(scene, 1300.0);
    assert!(draw(scene, 1300.0).contains("measured"));
    scene.state.message = None;
}

fn select(scene: &mut Scene, code: &str) -> GameSaves {
    let game = scene
        .state
        .games
        .iter()
        .find(|game| game.product_code.as_deref() == Some(code))
        .unwrap()
        .clone();
    scene.state.selected = Some(game.key());
    game
}

fn psx(id: i64, title: &str, path: &str) -> LibraryGame {
    LibraryGame {
        id,
        title: title.into(),
        path: path.into(),
        platform: CardPlatform::PlayStation,
        verified_codes: Vec::new(),
    }
}

#[test]
fn page_shows_saves_by_game_and_backs_up_and_exports_without_changing_them() {
    let mut scene = scene();
    let before = originals(&scene.root);
    scene
        .state
        .set_library(vec![psx(5, "Star Racer (Europe)", "/games/Star.chd")]);
    let ctx = scene.ctx.clone();
    scene.state.started = true;
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.games.len(), 2);

    // Before the app has its library, no save is called unmatched.
    let text = draw(&mut scene, 1300.0);
    assert!(text.contains("Your library is not loaded") && !text.contains("Not matched to"));
    scene.state.library_known = true;

    let star = select(&mut scene, "SLES-03784");
    draw(&mut scene, 1300.0);
    wait(&mut scene.state, &ctx);
    for width in [1300.0, 700.0] {
        let text = draw(&mut scene, width);
        for expected in [
            "Star Racer (Europe)",
            "SLES-03784",
            "Emulator recorded this game file",
            "Open game",
            "Check the disc",
            "Back up everything here (1)",
            "Save states (1)",
            "Slot 2",
            "Made with Star.chd",
            "Export a copy",
        ] {
            assert!(
                text.contains(expected),
                "no {expected:?} at {width}:\n{text}"
            );
        }
    }
    assert!(matches!(
        scene.state.textures.values().next(),
        Some(Some(_))
    ));

    scene.state.act(&ctx, Act::BackUp(star.entries.clone()));
    wait(&mut scene.state, &ctx);
    assert!(
        matches!(&scene.state.message, Some((true, text)) if text.contains("1 verified backup")),
        "{:?}",
        scene.state.message
    );
    assert_eq!(
        scene.state.kept.backups[0].title.as_deref(),
        Some("Star Racer (Europe)")
    );
    let backup = scene.state.kept.backups[0].clone();
    scene.state.check_backup(&ctx, &backup);
    wait(&mut scene.state, &ctx);
    assert!(scene.state.checks[&backup.location].contains("intact"));

    let card = select(&mut scene, "SLUS-00067");
    let text = draw(&mut scene, 1300.0);
    for expected in ["Not matched to a library game", "Export .mcs", "Test Save"] {
        assert!(text.contains(expected), "no {expected:?}:\n{text}");
    }
    scene.state.act(&ctx, Act::BackUp(card.entries.clone()));
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.kept.card_backups.len(), 1);
    for (act, count) in [
        (Act::ExportOne(card.entries[0]), 1),
        (Act::ExportOne(star.entries[0]), 2),
        (
            Act::ExportWhole(scene.root.join("duck/memcards/game.mcd")),
            3,
        ),
    ] {
        scene.state.act(&ctx, act);
        wait(&mut scene.state, &ctx);
        assert!(
            matches!(&scene.state.message, Some((true, _))),
            "{:?}",
            scene.state.message
        );
        assert_eq!(
            fs::read_dir(scene.root.join("data/exports"))
                .unwrap()
                .count(),
            count
        );
    }
    scene.state.tab = Tab::Backups;
    assert!(draw(&mut scene, 1300.0).contains("Backups (2)"));
    scene.state.tab = Tab::Cards;
    assert!(draw(&mut scene, 1300.0).contains("game.mcd"));
    assert_eq!(originals(&scene.root), before);

    // Exporting into an emulator's own folder is refused, and says why.
    scene.state.folders.as_mut().unwrap().exports = scene.root.join("duck/savestates");
    scene.state.act(&ctx, Act::ExportOne(star.entries[0]));
    wait(&mut scene.state, &ctx);
    assert!(
        matches!(&scene.state.message, Some((false, text)) if text.contains("keeps its saves")),
        "{:?}",
        scene.state.message
    );
    assert_eq!(originals(&scene.root), before);
}

#[test]
fn a_link_is_remembered_and_a_damaged_list_is_never_replaced() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let file = scene.root.join("mine.chd");
    fs::write(&file, b"x").unwrap();
    let games = vec![psx(9, "Some Game", &file.to_string_lossy())];
    scene.state.set_library(games);
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let game = select(&mut scene, "SLUS-00067");
    let at = |state: &State| {
        state
            .games
            .iter()
            .position(|candidate| candidate.key() == game.key())
            .unwrap()
    };
    scene.state.link(&game, &file);
    wait(&mut scene.state, &ctx);
    let position = at(&scene.state);
    assert_eq!(scene.state.strength(position), Strength::ChosenByYou);
    assert_eq!(scene.state.title(position), "Some Game");
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let position = at(&scene.state);
    assert_eq!(scene.state.strength(position), Strength::ChosenByYou);
    // A file with no disc code in it confirms nothing.
    let candidate = scene.state.library_games[0].clone();
    scene
        .state
        .check_disc(&ctx, &candidate, game.product_code.clone());
    wait(&mut scene.state, &ctx);
    assert!(scene.state.disc_notes[&9].contains("could not be read"));
    assert_eq!(scene.state.strength(position), Strength::ChosenByYou);
    scene.state.unlink(&game);
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.strength(position), Strength::NotInLibrary);

    let links = scene.root.join("data/links.json");
    fs::write(&links, b"damaged").unwrap();
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    scene.state.link(&game, &file);
    assert!(matches!(&scene.state.message, Some((false, _))));
    wait(&mut scene.state, &ctx);
    assert_eq!(fs::read(&links).unwrap(), b"damaged");
}

#[test]
fn a_card_alone_offers_to_find_check_or_link_its_game() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let retroarch = scene.root.join("retroarch");
    fs::create_dir_all(retroarch.join("playlists")).unwrap();
    let file = scene.root.join("renamed.chd");
    fs::write(&file, b"x").unwrap();
    scene.state.started = true;
    scene.state.library_known = true;
    scene
        .state
        .set_library(vec![psx(3, "Some Game (USA)", &file.to_string_lossy())]);
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let game = select(&mut scene, "SLUS-00067");
    assert!(draw(&mut scene, 1300.0).contains("Find the game…"));
    scene.state.linking = Some(game.key());
    scene.state.link_search = "some".into();
    let text = draw(&mut scene, 1300.0);
    assert!(text.contains("Check the disc") && text.contains("Link"));
    assert!(text.contains("renamed.chd"));
    scene.state.linking = None;

    fs::write(
        retroarch.join("playlists/Sony - PlayStation.lpl"),
        serde_json::json!({"items": [{"path": file, "crc32": "SLUS-00067|serial"}]}).to_string(),
    )
    .unwrap();
    scene.state.roots.as_mut().unwrap().retroarch_configs = vec![retroarch];
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let text = draw(&mut scene, 1300.0);
    for expected in [
        "Suggested, not confirmed",
        "Check the disc",
        "Find the game…",
    ] {
        assert!(text.contains(expected), "no {expected:?}:\n{text}");
    }
    let at = scene
        .state
        .games
        .iter()
        .position(|candidate| candidate.key() == game.key())
        .unwrap();
    assert!(!scene.state.strength(at).is_link());
}

#[test]
fn each_copy_shows_its_storage_and_a_check_names_the_exact_file() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let root = fs::canonicalize(&scene.root).unwrap();
    for folder in ["local", "mounted"] {
        fs::create_dir_all(root.join(folder)).unwrap();
        fs::write(root.join(folder).join("Star.chd"), b"x").unwrap();
    }
    scene.state.guard.fixed = Some(Mounts::parse(
        format!(
            "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - fuse FuseMount rw\n",
            root.join("mounted").display()
        )
        .as_bytes(),
    ));
    let local = psx(
        1,
        "Star Racer",
        &root.join("local/Star.chd").to_string_lossy(),
    );
    let mounted = psx(
        2,
        "Star Racer",
        &root.join("mounted/Star.chd").to_string_lossy(),
    );
    scene.state.started = true;
    scene.state.library_known = true;
    scene
        .state
        .set_library(vec![mounted.clone(), local.clone()]);
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    select(&mut scene, "SLES-03784");
    let text = draw(&mut scene, 1300.0);
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("no {needle:?}:\n{text}"))
    };
    assert!(at("local/Star.chd") < at("mounted/Star.chd"));
    at("Ratarmount / remote-backed");
    at("Check the disc (reads remote storage)");
    assert!(!text.contains("No local copy"));

    // The storage is checked again: here the real table disagrees.
    scene
        .state
        .check_disc(&ctx, &mounted, Some("SLES-03784".into()));
    assert!(scene.state.job.is_none());
    wait(&mut scene.state, &ctx);
    assert!(scene.state.disc_notes[&2].contains("mounted/Star.chd (Ratarmount"));
    assert!(scene.state.disc_notes[&2].contains("look again"));
    assert!(!scene.state.disc_notes.contains_key(&1));

    scene.state.set_library(vec![mounted]);
    wait(&mut scene.state, &ctx);
    let text = draw(&mut scene, 1300.0);
    assert!(text.contains("No local copy was found"), "{text}");
}

/// One frame: every text painted, where, and what of it can be seen; and how
/// soon the page asks for the next frame.
fn frame(
    scene: &mut Scene,
    size: egui::Vec2,
    events: Vec<egui::Event>,
) -> (Vec<(String, egui::Rect, egui::Rect)>, Duration) {
    fn texts(
        shape: &egui::epaint::Shape,
        clip: egui::Rect,
        out: &mut Vec<(String, egui::Rect, egui::Rect)>,
    ) {
        match shape {
            egui::epaint::Shape::Text(text) => {
                out.push((
                    text.galley.text().to_owned(),
                    shape.visual_bounding_rect(),
                    clip,
                ));
            }
            egui::epaint::Shape::Vec(shapes) => {
                shapes.iter().for_each(|shape| texts(shape, clip, out));
            }
            _ => {}
        }
    }
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
    let state = &mut scene.state;
    let output = scene.ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default()
                .show(ctx, |ui| show(ui, state, &mut no_artwork(ui.ctx())));
        },
    );
    let mut painted = Vec::new();
    for clipped in &output.shapes {
        let clip = clipped.clip_rect.intersect(screen);
        texts(&clipped.shape, clip, &mut painted);
    }
    let next = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
    (painted, next)
}

/// The notice is placed by its size on the frame before, so it may be cut off
/// on the frame it grows on. On the next it must be whole, and usable.
#[test]
fn cancel_check_is_whole_and_usable_on_the_next_frame_whatever_the_length_of_the_path() {
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut cut_off_at_first = 0;
    for size in [
        egui::vec2(1300.0, 2400.0),
        egui::vec2(1300.0, 700.0),
        egui::vec2(640.0, 480.0),
    ] {
        for length in (1..=60).step_by(4).chain([80, 200]) {
            for shown_before in [false, true] {
                let case = format!("{size:?}, {length} characters, shown before: {shown_before}");
                let mut scene = scene();
                scene.state.started = true;
                scene.state.library_known = true;
                frame(&mut scene, size, vec![]);
                if shown_before {
                    scene.state.message = Some((true, "measured".into()));
                    frame(&mut scene, size, vec![]);
                    frame(&mut scene, size, vec![]);
                    scene.state.message = None;
                }
                // A check that does not end by itself while it is drawn.
                let (_sender, receiver) = mpsc::channel();
                let cancel = Arc::new(AtomicBool::new(false));
                scene.state.disc_jobs.push(DiscJob {
                    id: 2,
                    path: PathBuf::from(format!("/{}/mounted/Star.chd", "a".repeat(length))),
                    storage: Storage::Remote,
                    wanted: None,
                    started: Instant::now(),
                    cancel: Arc::clone(&cancel),
                    receiver,
                });
                let seen = |painted: &[(String, egui::Rect, egui::Rect)], needle: &str| {
                    painted
                        .iter()
                        .find(|(text, rect, clip)| {
                            text.contains(needle) && clip.contains_rect(*rect)
                        })
                        .map(|(_, rect, _)| rect.center())
                };
                let (painted, next) = frame(&mut scene, size, vec![]);
                if seen(&painted, "Cancel check").is_none() {
                    cut_off_at_first += 1;
                }
                assert!(
                    next < Duration::from_millis(100),
                    "{case}: next in {next:?}"
                );

                let (painted, _) = frame(&mut scene, size, vec![]);
                assert!(
                    seen(
                        &painted,
                        "mounted/Star.chd (Ratarmount / remote-backed)\u{2026} "
                    )
                    .is_some(),
                    "{case}: {painted:?}"
                );
                let at = seen(&painted, "Cancel check")
                    .unwrap_or_else(|| panic!("{case}: no whole button: {painted:?}"));

                let press = vec![egui::Event::PointerMoved(at), button(at, true)];
                frame(&mut scene, size, press);
                assert!(!cancel.load(Ordering::Relaxed), "{case}");
                frame(&mut scene, size, vec![button(at, false)]);
                assert!(
                    cancel.load(Ordering::Relaxed),
                    "{case}: the button does nothing"
                );
                frame(&mut scene, size, vec![]);
                let (painted, _) = frame(&mut scene, size, vec![]);
                assert!(
                    seen(&painted, "Stopping the check of").is_some(),
                    "{case}: {painted:?}"
                );
            }
        }
    }
    // Otherwise this would prove nothing about growing.
    assert!(cut_off_at_first > 0);
}

/// A reader that never answers for a file called `hung`; else a real one.
fn hang(scene: &mut Scene, time_limit: Duration) {
    let checker = scene.state.checker.as_mut().unwrap();
    let mut line: Vec<OsString> = vec![
        "-c".into(),
        "case \"$*\" in *hung*) exec sleep 600;; esac; exec \"$0\" \"$@\"".into(),
        checker.program.clone().into(),
    ];
    line.append(&mut checker.leading);
    checker.leading = line;
    checker.program = "/bin/sh".into();
    checker.time_limit = time_limit;
}

/// Games 1 and 2 local, 11 to 13 on a mount that hangs.
fn games_on_both(scene: &mut Scene) -> Vec<LibraryGame> {
    let root = fs::canonicalize(&scene.root).unwrap();
    for folder in ["local", "mounted"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    scene.state.guard.fixed = Some(Mounts::parse(
        format!(
            "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - fuse FuseMount rw\n",
            root.join("mounted").display()
        )
        .as_bytes(),
    ));
    let mut games = Vec::new();
    for id in [1, 2] {
        let file = root.join(format!("local/{id}.chd"));
        fs::write(&file, b"x").unwrap();
        games.push(psx(id, "Star Racer", &file.to_string_lossy()));
    }
    for id in [11, 12, 13] {
        let file = root.join(format!("mounted/hung {id}.chd"));
        games.push(psx(id, "Star Racer", &file.to_string_lossy()));
    }
    scene.state.started = true;
    scene.state.library_known = true;
    scene.state.set_library(games.clone());
    let ctx = scene.ctx.clone();
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    select(scene, "SLES-03784");
    games
}

#[test]
fn local_checks_go_on_while_remote_ones_hang_and_cancelling_frees_the_slots() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let games = games_on_both(&mut scene);
    hang(&mut scene, Duration::from_secs(300));
    for game in &games[2..] {
        scene.state.check_disc(&ctx, game, None);
    }
    // The third waits for a slot; the same file is never checked twice.
    assert_eq!(scene.state.disc_jobs.len(), OTHER_CHECKS);
    scene.state.check_disc(&ctx, &games[2], None);
    assert_eq!(scene.state.disc_jobs.len(), OTHER_CHECKS);
    assert!(scene.state.check_blocked(13, Storage::Remote).is_some());
    assert!(scene.state.check_blocked(13, Storage::Unknown).is_some());

    // Both local games are checked to the end meanwhile.
    for game in &games[..2] {
        assert_eq!(scene.state.check_blocked(game.id, Storage::Local), None);
        scene.state.check_disc(&ctx, game, None);
    }
    let end = Instant::now() + Duration::from_secs(30);
    while !(scene.state.disc_notes.contains_key(&1) && scene.state.disc_notes.contains_key(&2)) {
        scene.state.poll(&ctx);
        assert!(Instant::now() < end, "the local checks did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(scene.state.disc_notes[&1].contains("(Local)"));
    assert_eq!(scene.state.disc_jobs.len(), OTHER_CHECKS);
    assert!(scene.state.job.is_none());

    // Cancelling one frees its slot and says so; the other goes on.
    measure_notice(&mut scene);
    scene.state.disc_jobs[0]
        .cancel
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(draw(&mut scene, 1300.0).contains("Stopping the check of"));
    while scene.state.disc_jobs.len() == OTHER_CHECKS {
        scene.state.poll(&ctx);
        assert!(Instant::now() < end, "the check was not cancelled");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(scene.state.disc_notes[&11].contains("cancelled"));
    assert_eq!(scene.state.disc_jobs[0].id, 12);
    assert_eq!(scene.state.check_blocked(13, Storage::Remote), None);
    for job in &scene.state.disc_jobs {
        job.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.checker.as_ref().unwrap().stuck(), 0);
    assert!(games.iter().all(|game| {
        !scene.state.associations.iter().any(|found| {
            found
                .copies
                .iter()
                .any(|copy| copy.id == game.id && copy.strength == Strength::DiscChecked)
        })
    }));
}

#[test]
fn a_remote_check_without_an_answer_times_out_and_can_be_tried_again() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let games = games_on_both(&mut scene);
    hang(&mut scene, Duration::from_millis(300));
    for _ in 0..2 {
        scene.state.check_disc(&ctx, &games[2], None);
        assert_eq!(scene.state.disc_jobs.len(), 1);
        wait(&mut scene.state, &ctx);
        assert!(scene.state.disc_notes[&11].contains("did not answer"));
        assert!(scene.state.disc_notes[&11].contains("Nothing was confirmed"));
    }
    assert_eq!(scene.state.checker.as_ref().unwrap().stuck(), 0);
}

#[test]
fn saves_moved_to_remote_storage_are_not_copied_and_skipped_folders_are_shown() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    scene.state.started = true;
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let card = scene.state.library.cards[0].path.clone();
    let root = fs::canonicalize(&scene.root).unwrap();
    scene.state.guard.fixed = Some(Mounts::parse(
        format!(
            "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - nfs host:/x rw\n",
            root.join("duck/memcards").display()
        )
        .as_bytes(),
    ));
    for act in [
        Act::BackUpCard(card.clone()),
        Act::ExportWhole(card),
        Act::BackUp(vec![0, 1]),
    ] {
        scene.state.message = None;
        scene.state.act(&ctx, act);
        wait(&mut scene.state, &ctx);
        let (ok, text) = scene.state.message.clone().unwrap();
        assert!(!ok && text.contains("remote-backed storage"), "{text}");
    }
    assert!(!scene.root.join("data/exports").exists());

    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert!(scene.state.library.cards.is_empty());
    let text = draw(&mut scene, 1300.0);
    for expected in [
        "1 save location(s) skipped",
        "DuckStation memory cards",
        "duck/memcards",
        "Ratarmount / remote-backed",
    ] {
        assert!(text.contains(expected), "no {expected:?}:\n{text}");
    }
}

#[test]
fn search_and_filters_narrow_the_list_and_nothing_found_is_plain() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    scene
        .state
        .set_library(vec![psx(5, "Star Racer (Europe)", "/games/Star.chd")]);
    scene.state.started = true;
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.visible().len(), 2);
    scene.state.search = "racer (eu".into();
    assert_eq!(scene.state.visible().len(), 1);
    scene.state.search = "slus-00067".into();
    assert_eq!(scene.state.visible().len(), 1);
    scene.state.search.clear();
    scene.state.link = LinkFilter::Linked;
    assert_eq!(scene.state.visible().len(), 1);
    scene.state.platform = PlatformFilter::Ps2;
    assert!(scene.state.visible().is_empty());
    assert!(draw(&mut scene, 1300.0).contains("No saves match"));

    scene.state.roots = Some(SearchRoots::default());
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert!(draw(&mut scene, 1300.0).contains("No saves yet"));
}

/// Storage that does not answer, until the result is dropped.
fn held<'a>(hold: &'a Arc<std::sync::Mutex<()>>) -> std::sync::MutexGuard<'a, ()> {
    hold.lock().unwrap()
}

/// As if the work under way had gone on for long.
fn long_ago<T>(job: &mut Option<Worker<T>>) {
    job.as_mut().unwrap().started -= SLOW;
}

#[test]
fn the_page_never_waits_for_storage_while_matching_linking_or_drawing() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let games = games_on_both(&mut scene);
    let game = select(&mut scene, "SLUS-00067");
    let hold = Arc::clone(&scene.state.hold);
    let answers = held(&hold);
    // None of these come back before the storage does, if they wait for it.
    let mut fewer = games.clone();
    fewer.truncate(2);
    scene.state.set_library(fewer);
    scene.state.linking = Some(game.key());
    scene.state.link_search = "star".into();
    let text = draw(&mut scene, 1300.0);
    assert!(text.contains("Matching these saves"), "{text}");
    assert!(!text.contains("Not matched to"));
    scene.state.check_disc(&ctx, &games[0], None);
    assert!(scene.state.disc_jobs.is_empty());
    let file = games[0].path.clone();
    scene.state.link(&game, &file);
    draw(&mut scene, 1300.0);
    assert!(scene.state.matching() && scene.state.links_job.is_some());
    assert!(!scene.root.join("data/links.json").exists());

    // Given up on for the newer turn after a while, a bounded number of times.
    for _ in 0..5 {
        if scene.state.match_job.is_some() {
            long_ago(&mut scene.state.match_job);
        }
        scene.state.match_again();
        draw(&mut scene, 1300.0);
    }
    assert_eq!(scene.state.given_up.len(), MAX_GIVEN_UP);
    let text = draw(&mut scene, 1300.0);
    assert!(text.contains("does not answer"), "{text}");
    scene.state.act(&ctx, Act::BackUp(game.entries.clone()));
    assert!(matches!(&scene.state.message, Some((false, text)) if text == NOT_ANSWERING));
    assert!(scene.state.job.is_none());

    // It answers: everything is caught up with, and the last turn counts.
    drop(answers);
    wait(&mut scene.state, &ctx);
    assert!(
        scene
            .state
            .given_up
            .iter()
            .all(|alive| alive.strong_count() == 0)
    );
    let at = scene
        .state
        .games
        .iter()
        .position(|candidate| candidate.key() == game.key())
        .unwrap();
    assert_eq!(scene.state.strength(at), Strength::ChosenByYou);
    assert!(scene.root.join("data/links.json").exists());
    scene.state.act(&ctx, Act::BackUp(game.entries));
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.kept.card_backups.len(), 1);
}

#[test]
fn a_look_that_does_not_come_back_can_be_given_up() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let hold = Arc::clone(&scene.state.hold);
    let answers = held(&hold);
    assert!(!draw(&mut scene, 1300.0).contains("Stop waiting"));
    assert!(scene.state.job.is_some());
    long_ago(&mut scene.state.job);
    assert!(draw(&mut scene, 1300.0).contains("Stop waiting"));
    scene.state.stop_waiting();
    assert!(scene.state.job.is_none() && scene.state.busy.is_none());
    draw(&mut scene, 1300.0);
    drop(answers);
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.games.len(), 2);
}

#[test]
fn a_link_made_while_the_list_is_read_is_not_lost() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let games = games_on_both(&mut scene);
    let game = select(&mut scene, "SLUS-00067");
    let hold = Arc::clone(&scene.state.hold);
    let answers = held(&hold);
    scene.state.refresh(&ctx);
    let file = games[0].path.clone();
    scene.state.link(&game, &file);
    drop(answers);
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.links.chosen(&game), Some(&*file));
    let saved = Links::load(&scene.root.join("data/links.json")).unwrap();
    assert_eq!(saved.chosen(&game), Some(&*file));
}

#[test]
fn a_card_is_opened_only_while_it_is_on_local_storage() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    scene.state.started = true;
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let card = scene.state.library.cards[0].path.clone();
    scene.state.open_card(&ctx, card.clone());
    wait(&mut scene.state, &ctx);
    assert_eq!(
        scene.state.request.take(),
        Some(Request::OpenCard(card.clone()))
    );
    let root = fs::canonicalize(&scene.root).unwrap();
    scene.state.guard.fixed = Some(Mounts::parse(
        format!(
            "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - nfs host:/x rw\n",
            root.join("duck/memcards").display()
        )
        .as_bytes(),
    ));
    scene.state.open_card(&ctx, card);
    wait(&mut scene.state, &ctx);
    assert!(scene.state.request.is_none());
    assert!(
        matches!(&scene.state.message, Some((false, text)) if text.contains("was not read")),
        "{:?}",
        scene.state.message
    );
}

#[test]
fn backups_are_listed_and_compared_on_local_storage_only() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    scene.state.started = true;
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    for code in ["SLUS-00067", "SLES-03784"] {
        let game = select(&mut scene, code);
        scene.state.act(&ctx, Act::BackUp(game.entries));
        wait(&mut scene.state, &ctx);
    }
    let (card, state) = (
        scene.state.kept.card_backups[0].clone(),
        scene.state.kept.backups[0].clone(),
    );
    let root = fs::canonicalize(&scene.root).unwrap();
    let away = |folder: &str| {
        Some(Mounts::parse(
            format!(
                "1 1 0:1 / / rw - ext4 /dev/a rw\n2 1 0:2 / {} rw - nfs host:/x rw\n",
                root.join(folder).display()
            )
            .as_bytes(),
        ))
    };
    scene.state.guard.fixed = away("duck");
    scene.state.check_card_backup(&ctx, &card);
    wait(&mut scene.state, &ctx);
    scene.state.check_backup(&ctx, &state);
    wait(&mut scene.state, &ctx);
    for at in [card.record_file(), state.location] {
        assert!(scene.state.checks[&at].contains("not compared"));
    }
    scene.state.guard.fixed = away("data");
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert!(scene.state.kept.card_backups.is_empty() && scene.state.kept.backups.is_empty());
    assert!(draw(&mut scene, 1300.0).contains("EmuWiz backups"));
    // Nor is the list of links replaced by an empty one.
    assert!(scene.state.links_problem.is_some());
    scene.state.guard.fixed = None;
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert!(scene.state.links_problem.is_none());
    assert_eq!(scene.state.kept.backups.len(), 1);
}

#[test]
fn another_game_or_a_cue_sheet_is_not_offered_for_a_check_or_a_link() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let root = fs::canonicalize(&scene.root).unwrap();
    let mut games = Vec::new();
    for (id, name) in [(1, "right.chd"), (2, "verified.chd"), (3, "sheet.cue")] {
        let path = root.join(name);
        fs::write(&path, b"x").unwrap();
        games.push(psx(id, "Some Game", &path.to_string_lossy()));
    }
    games[1].verified_codes = vec!["SLUS-99999".into()];
    scene.state.started = true;
    scene.state.library_known = true;
    scene.state.set_library(games.clone());
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let game = select(&mut scene, "SLUS-00067");
    scene.state.linking = Some(game.key());
    scene.state.link_search = "some".into();
    let text = draw(&mut scene, 1300.0);
    assert!(text.contains("right.chd") && text.contains("sheet.cue"));
    assert!(!text.contains("verified.chd"), "{text}");
    scene.state.link(&game, &games[1].path);
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.links.chosen(&game), None);
    assert!(matches!(&scene.state.message, Some((false, text)) if text.contains("another game")));

    let why = scene.state.check_blocked(3, Storage::Local).unwrap();
    assert!(why.contains(".cue"));
    scene
        .state
        .check_disc(&ctx, &games[2], game.product_code.clone());
    assert!(scene.state.disc_jobs.is_empty());
    assert_eq!(scene.state.check_blocked(1, Storage::Local), None);
}

#[test]
fn only_the_newest_screenshots_of_the_shown_game_are_held() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    for number in 10..10 + MAX_SHOTS + 20 {
        fs::write(
            scene
                .root
                .join(format!("duck/savestates/SLES-03784_{number}.sav")),
            state_file("Star Racer", "SLES-03784", "/games/Star.chd"),
        )
        .unwrap();
    }
    scene.state.started = true;
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    select(&mut scene, "SLES-03784");
    let text = draw(&mut scene, 1300.0);
    assert!(text.contains("Screenshots are shown for the newest"));
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.textures.len(), MAX_SHOTS);
    assert!(scene.state.textures.values().all(Option::is_some));
    select(&mut scene, "SLUS-00067");
    draw(&mut scene, 1300.0);
    assert!(scene.state.textures.is_empty());

    // Going from game to game starts no more than a few readers.
    let hold = Arc::clone(&scene.state.hold);
    let answers = held(&hold);
    for _ in 0..4 {
        for code in ["SLES-03784", "SLUS-00067"] {
            select(&mut scene, code);
            draw(&mut scene, 1300.0);
        }
    }
    assert_eq!(scene.state.old_shots.len(), MAX_GIVEN_UP);
    drop(answers);
    wait(&mut scene.state, &ctx);
}

#[test]
fn a_mended_list_is_taken_up_even_if_a_link_was_made_meanwhile() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let games = games_on_both(&mut scene);
    let game = select(&mut scene, "SLUS-00067");
    let other = select(&mut scene, "SLES-03784");
    let file = games[0].path.clone();
    scene.state.link(&game, &file);
    wait(&mut scene.state, &ctx);
    let links = scene.root.join("data/links.json");
    let whole = fs::read(&links).unwrap();
    fs::write(&links, b"damaged").unwrap();
    // As a page that never saw the list.
    scene.state.links = Links::default();
    scene.state.links_on_disk = Links::default();
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert!(scene.state.links_problem.is_some());

    fs::write(&links, &whole).unwrap();
    let hold = Arc::clone(&scene.state.hold);
    let answers = held(&hold);
    scene.state.refresh(&ctx);
    scene.state.link(&other, &file);
    drop(answers);
    wait(&mut scene.state, &ctx);
    assert!(scene.state.links_problem.is_none());
    scene.state.link(&other, &file);
    wait(&mut scene.state, &ctx);
    assert_eq!(Links::load(&links).unwrap().chosen(&game), Some(&*file));
    assert_eq!(scene.state.links.chosen(&game), Some(&*file));
}

#[test]
fn a_list_that_changed_or_got_damaged_while_a_link_waits_is_kept() {
    for now in [
        &b"damaged"[..],
        br#"{"format_version":1,"chosen":{"x":"/theirs"},"checked":{}}"#,
    ] {
        let mut scene = scene();
        let ctx = scene.ctx.clone();
        let games = games_on_both(&mut scene);
        let game = select(&mut scene, "SLUS-00067");
        let links = scene.root.join("data/links.json");
        let hold = Arc::clone(&scene.state.hold);
        let answers = held(&hold);
        scene.state.link(&game, &games[0].path);
        scene.state.poll(&ctx);
        assert!(scene.state.links_job.is_some());
        fs::create_dir_all(links.parent().unwrap()).unwrap();
        fs::write(&links, now).unwrap();
        drop(answers);
        wait(&mut scene.state, &ctx);
        assert_eq!(fs::read(&links).unwrap(), now);
        assert!(scene.state.links_problem.is_some());
        assert!(
            matches!(&scene.state.message, Some((false, text)) if text.contains("not remembered"))
        );
    }
}

#[test]
fn a_link_made_while_another_is_written_is_saved_without_the_page() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    let games = games_on_both(&mut scene);
    let first = select(&mut scene, "SLUS-00067");
    let second = select(&mut scene, "SLES-03784");
    let file = games[0].path.clone();
    let hold = Arc::clone(&scene.state.hold);
    let answers = held(&hold);
    scene.state.link(&first, &file);
    scene.state.poll(&ctx);
    scene.state.link(&second, &file);
    scene.state.poll(&ctx);
    if let Some(job) = &mut scene.state.links_job {
        job.worker.started -= SLOW;
    }
    assert!(draw(&mut scene, 1300.0).contains("not saved yet"));
    drop(answers);
    // The page is never looked at again.
    scene.state.links_job = None;
    let saved = Links::load(&scene.root.join("data/links.json")).unwrap();
    assert_eq!(saved.chosen(&first), Some(&*file));
    assert_eq!(saved.chosen(&second), Some(&*file));
}

#[test]
fn choosing_a_folder_is_not_storage_that_does_not_answer() {
    let mut job: Worker<()> = Worker::start(&egui::Context::default(), || ());
    job.started -= SLOW;
    assert!(job.slow());
    job.unhurried = true;
    assert!(!job.slow());
}

#[test]
fn a_card_found_after_the_person_left_the_page_is_not_opened() {
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    let card = scene.state.library.cards[0].path.clone();
    scene.state.open_card(&ctx, card);
    scene.state.shown = Instant::now().checked_sub(Duration::from_secs(5));
    while scene.state.job.is_some() {
        if scene.state.job.as_ref().unwrap().alive.strong_count() == 0 {
            scene.state.poll(&ctx);
        }
    }
    assert!(scene.state.request.is_none());
}

struct Emulators(archivefs_core::save_snapshots::tree_restore::safety::EmulatorQuiescence);
impl QuiescenceProvider for Emulators {
    fn observe(
        &self,
        _: &archivefs_core::save_snapshots::tree_restore::safety::DirectorySaveBinding,
    ) -> archivefs_core::save_snapshots::tree_restore::safety::EmulatorQuiescence {
        self.0
    }
}

/// The page holds a restore question; if not, says what the page and the
/// engine say instead.
fn shown_question(scene: &Scene, backup: &CardBackup, place: Option<&Path>) {
    let state = &scene.state;
    assert!(
        state.restoring.is_some(),
        "no question. message: {:?}; busy: {:?}; job: {}; engine: {:?}",
        state.message,
        state.busy,
        state.job.is_some(),
        restore::preview(&backup.record_file(), place, &state.guard).err()
    );
}

/// A card that is backed up and then played on, with its backup listed.
fn played_card() -> (Scene, PathBuf, Vec<u8>, Vec<u8>) {
    use archivefs_core::save_snapshots::tree_restore::safety::EmulatorQuiescence;
    let mut scene = scene();
    scene.state.emulators = Some(Arc::new(Emulators(EmulatorQuiescence::Closed)));
    let card = scene.root.join("duck/memcards/game.mcd");
    let before = fs::read(&card).unwrap();
    let after = super::super::memory_cards::tests::ps1_card(b"BASLUS-00999LATE");
    let ctx = scene.ctx.clone();
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    scene.state.act(&ctx, Act::BackUpCard(card.clone()));
    wait(&mut scene.state, &ctx);
    fs::write(&card, &after).unwrap();
    scene.state.tab = Tab::Backups;
    // Shown once, as in the window: its first look for saves is finished
    // before anything is pressed, while the buttons are enabled.
    draw(&mut scene, 1400.0);
    wait(&mut scene.state, &ctx);
    (scene, card, before, after)
}

#[test]
fn a_card_is_restored_from_its_backup_and_undone_on_the_page() {
    let (mut scene, card, before, after) = played_card();
    let ctx = scene.ctx.clone();
    assert!(draw(&mut scene, 1400.0).contains("Restore…"));
    let backup = scene.state.kept.card_backups[0].clone();
    scene
        .state
        .preview_restore(&ctx, &backup, Some(card.clone()));
    wait(&mut scene.state, &ctx);
    shown_question(&scene, &backup, Some(&card));
    let text = draw(&mut scene, 1400.0);
    for part in [
        "Saves on it afterwards: BASLUS-00067SAVE",
        "not in the backup, and go: BASLUS-00999LATE",
        "Back up and restore",
        "every game on this card",
        "Save states are not changed",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    // Shown only.
    assert_eq!(fs::read(&card).unwrap(), after);

    // As the question's button does.
    view::answer_restore(&mut scene.state, &ctx, Some(true));
    wait(&mut scene.state, &ctx);
    scene.state.poll(&ctx);
    wait(&mut scene.state, &ctx);
    assert_eq!(fs::read(&card).unwrap(), before);
    // Its saves were read again.
    let names = |scene: &Scene| -> Vec<String> {
        let names = scene.state.library.entries.iter();
        names
            .filter_map(|entry| match &entry.kind {
                EntryKind::CardSave { name, .. } => Some(name.clone()),
                EntryKind::State { .. } => None,
            })
            .collect()
    };
    assert_eq!(names(&scene), ["BASLUS-00067SAVE"]);
    assert_eq!(scene.state.kept.card_backups.len(), 2);
    // Keep Progress was never used here, so it has no folder. That must not
    // take away the Undo, or the hold on the backup the Undo needs.
    assert!(!scene.root.join("data/kept-progress").exists());
    let text = draw(&mut scene, 1400.0);
    wait(&mut scene.state, &ctx);
    assert!(
        text.contains("Card changes") && text.contains("restored from a backup; Undo available"),
        "{text}"
    );
    assert!(
        scene
            .state
            .kept
            .holds
            .values()
            .any(|holds| !holds.is_empty())
    );

    let journal = scene.state.kept.changes.records[0].path.clone();
    scene.state.act(&ctx, Act::Undo(journal));
    wait(&mut scene.state, &ctx);
    scene.state.poll(&ctx);
    wait(&mut scene.state, &ctx);
    assert_eq!(fs::read(&card).unwrap(), after);
    assert_eq!(names(&scene), ["BASLUS-00999LATE"]);
    let (good, said) = scene.state.message.clone().unwrap();
    assert!(
        good && said.contains(card.to_str().unwrap()) && said.contains("as it was before"),
        "{said}"
    );
    let text = draw(&mut scene, 1400.0);
    assert!(text.contains("undone"), "{text}");
}

#[test]
fn the_question_waits_while_other_work_runs_and_cancel_writes_nothing() {
    let (mut scene, card, _, after) = played_card();
    let ctx = scene.ctx.clone();
    let backup = scene.state.kept.card_backups[0].clone();
    scene
        .state
        .preview_restore(&ctx, &backup, Some(card.clone()));
    wait(&mut scene.state, &ctx);
    assert!(scene.state.restoring.is_some());
    // Other work is running: the answer does nothing and the question stays.
    let hold = Arc::clone(&scene.state.hold);
    let shut = held(&hold);
    scene.state.refresh(&ctx);
    assert!(scene.state.job.is_some());
    view::answer_restore(&mut scene.state, &ctx, Some(true));
    assert!(scene.state.restoring.is_some());
    drop(shut);
    wait(&mut scene.state, &ctx);
    assert_eq!(fs::read(&card).unwrap(), after);
    assert!(scene.state.kept.changes.records.is_empty());
    // Cancel closes it and writes nothing.
    scene
        .state
        .preview_restore(&ctx, &backup, Some(card.clone()));
    wait(&mut scene.state, &ctx);
    view::answer_restore(&mut scene.state, &ctx, None);
    assert!(scene.state.restoring.is_some());
    view::answer_restore(&mut scene.state, &ctx, Some(false));
    assert!(scene.state.restoring.is_none());
    wait(&mut scene.state, &ctx);
    assert_eq!(fs::read(&card).unwrap(), after);
    assert!(scene.state.kept.changes.records.is_empty());
}

#[test]
fn every_folder_that_will_be_made_is_named() {
    let one = view::missing_folders(&[PathBuf::from("/m/a")]);
    assert!(
        one.contains("Its folder is missing too") && one.contains("/m/a"),
        "{one}"
    );
    let two = view::missing_folders(&[PathBuf::from("/m/a"), PathBuf::from("/m/a/b")]);
    assert!(two.contains("/m/a, /m/a/b"), "{two}");
}

#[test]
fn a_restore_the_engine_refuses_says_why_and_changes_nothing() {
    use archivefs_core::save_snapshots::tree_restore::safety::EmulatorQuiescence;
    let (mut scene, card, _, after) = played_card();
    let ctx = scene.ctx.clone();
    scene.state.emulators = Some(Arc::new(Emulators(EmulatorQuiescence::Running)));
    let backup = scene.state.kept.card_backups[0].clone();
    scene
        .state
        .preview_restore(&ctx, &backup, Some(card.clone()));
    wait(&mut scene.state, &ctx);
    let preview = scene.state.restoring.take().unwrap();
    scene.state.act(&ctx, Act::Restore(preview));
    wait(&mut scene.state, &ctx);
    let (good, text) = scene.state.message.clone().unwrap();
    assert!(!good && text.contains("PCSX2 is running"), "{text}");
    assert_eq!(fs::read(&card).unwrap(), after);

    fs::write(&backup.backup_file, b"damaged").unwrap();
    scene
        .state
        .preview_restore(&ctx, &backup, Some(card.clone()));
    wait(&mut scene.state, &ctx);
    assert!(scene.state.restoring.is_none());
    let (good, text) = scene.state.message.clone().unwrap();
    assert!(
        !good && text.contains("no longer matches its record"),
        "{text}"
    );
}

#[test]
fn a_missing_card_and_its_folder_are_put_back_after_the_question_names_them() {
    let (mut scene, card, before, _) = played_card();
    let ctx = scene.ctx.clone();
    let folder = card.parent().unwrap().to_path_buf();
    fs::rename(&folder, scene.root.join("gone")).unwrap();
    let backup = scene.state.kept.card_backups[0].clone();
    assert!(draw(&mut scene, 1400.0).contains("Restore to…"));
    scene.state.preview_restore(&ctx, &backup, None);
    wait(&mut scene.state, &ctx);
    // Only where this machine can tell which drive the test folder is on.
    let known = backup.source_storage.as_ref();
    if known.and_then(|storage| storage.filesystem_id).is_none() {
        let (good, text) = scene.state.message.clone().unwrap();
        assert!(!good && text.contains("“Restore to…”"), "{text}");
        assert!(!folder.exists());
        return;
    }
    shown_question(&scene, &backup, None);
    let text = draw(&mut scene, 1400.0);
    for part in [
        card.to_str().unwrap(),
        "Its folder is missing too and will be created",
        "Create the folder and put the card there",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!folder.exists());
    // As the question's button does: it names the folder, so it confirms it.
    view::answer_restore(&mut scene.state, &ctx, Some(true));
    wait(&mut scene.state, &ctx);
    assert_eq!(fs::read(&card).unwrap(), before);
    let (good, text) = scene.state.message.clone().unwrap();
    assert!(good && !text.contains("kept as a backup"), "{text}");
    let journal = scene.state.kept.changes.records[0].path.clone();
    scene.state.act(&ctx, Act::Undo(journal));
    wait(&mut scene.state, &ctx);
    assert!(!card.exists() && folder.is_dir());
    let (good, said) = scene.state.message.clone().unwrap();
    assert!(
        good && said.contains("taken away again; its folder stays"),
        "{said}"
    );
}

fn ps2_game_with_serials(serials: &[&str], scan_finished: bool) -> super::super::library::Game {
    use archivefs_core::game_identity::{
        GameIdentityReport, IdentityConfidence, IdentityEvidence, IdentityImageFormat,
        IdentityKind, IdentityPlatform, IdentityProvenance, IdentityStatus,
    };
    let mut archive = super::super::tests::archive(41, "Disposable PS2 Game", Some("PS2"));
    archive.identity_report = Some(GameIdentityReport {
        archive_path: archive.absolute_path.clone(),
        platform: IdentityPlatform::PlayStation2,
        format: IdentityImageFormat::Iso,
        evidence: serials
            .iter()
            .map(|serial| IdentityEvidence {
                kind: IdentityKind::Ps2Serial,
                status: IdentityStatus::Verified,
                value: Some((*serial).to_owned()),
                confidence: IdentityConfidence::StructuredMetadata,
                provenance: IdentityProvenance {
                    archive_path: archive.absolute_path.clone(),
                    member_path: None,
                    member_index: None,
                    method: "test".into(),
                },
                diagnostic: String::new(),
            })
            .collect(),
        warnings: vec![],
        bytes_read: 1,
        archive_members_inspected: 0,
        metadata_paths_inspected: 0,
        nested_container_depth: 0,
        complete: true,
    });
    let mut game = super::super::library::Game::from_archive(archive);
    game.inspection_incomplete = !scan_finished;
    game
}

#[test]
fn a_verified_serial_from_a_finished_scan_is_offered_for_matching() {
    let games = library_games(&[ps2_game_with_serials(&["SLES-50001"], true)]);
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].verified_codes, vec!["SLES-50001".to_string()]);
}

#[test]
fn an_unfinished_scan_offers_no_serial() {
    let games = library_games(&[ps2_game_with_serials(&["SLES-50001"], false)]);
    assert!(games[0].verified_codes.is_empty());
}

#[test]
fn two_different_verified_serials_offer_neither() {
    let games = library_games(&[ps2_game_with_serials(&["SLES-50001", "SLUS-20001"], true)]);
    assert!(games[0].verified_codes.is_empty());
}

/// A PS2 card with one save named `BASLUS-00001TEST` (another game's), and
/// `.psu` files of saves with other names made from it.
struct Ps2Saves {
    card: PathBuf,
    build: PathBuf,
    turn: std::cell::Cell<usize>,
}

impl Ps2Saves {
    fn new(root: &Path) -> Self {
        let players = root.join("players");
        let build = root.join("build");
        fs::create_dir_all(&players).unwrap();
        fs::create_dir_all(&build).unwrap();
        let card = players.join("Mcd001.ps2");
        fs::write(&card, crate::pcsx2_page::ps2_inventory_fixture()).unwrap();
        Self {
            card,
            build,
            turn: Default::default(),
        }
    }

    fn next(&self) -> usize {
        let n = self.turn.get();
        self.turn.set(n + 1);
        n
    }

    /// A copy of `card` with a save named `name` (16 characters) added.
    fn with(&self, card: &Path, name: &str) -> PathBuf {
        use archivefs_core::memory_card_manager::{export_save, import_save_into_copy};
        let n = self.next();
        let psu = self.build.join(format!("{n}.psu"));
        export_save(&self.card_template(), "BASLUS-00001TEST", &psu).unwrap();
        let mut bytes = fs::read(&psu).unwrap();
        bytes[0x40..0x50].copy_from_slice(name.as_bytes());
        fs::write(&psu, bytes).unwrap();
        let next = self.build.join(format!("{n}.ps2"));
        import_save_into_copy(card, &psu, &next).unwrap();
        next
    }

    fn card_template(&self) -> PathBuf {
        let template = self.build.join("template.ps2");
        if !template.exists() {
            fs::write(&template, crate::pcsx2_page::ps2_inventory_fixture()).unwrap();
        }
        template
    }

    fn saves(&self) -> Vec<String> {
        let (_, saves) =
            archivefs_core::memory_card_manager::read_card_with_fingerprints(&self.card).unwrap();
        saves.into_keys().collect()
    }
}

#[test]
fn waiting_cheat_finder_saves_are_kept_from_the_save_manager_and_newer_saves_stay() {
    use archivefs_core::cheat_finder::pine::keep;
    use archivefs_core::cheat_finder::standalone::Progress;
    use archivefs_core::save_snapshots::tree_restore::safety::EmulatorQuiescence;
    let mut scene = scene();
    let ctx = scene.ctx.clone();
    scene.state.emulators = Some(Arc::new(Emulators(EmulatorQuiescence::Closed)));
    let folders = scene.state.folders.clone().unwrap();
    let ps2 = Ps2Saves::new(&scene.root);
    // A Cheat Finder session with Keep Progress: its card gained a save
    // under a code that is not the disc's, so it waits.
    let baseline = keep::Baseline::of(&ps2.card).unwrap();
    let session = scene.root.join("session.ps2");
    fs::copy(ps2.with(&ps2.card, "BASLUS-21000CLSS"), &session).unwrap();
    fs::create_dir_all(&folders.recoveries).unwrap();
    let work = scene.root.join("work");
    fs::create_dir_all(&work).unwrap();
    let guard = Guard::default();
    let closed = Emulators(EmulatorQuiescence::Closed);
    let said = keep::keep_progress(
        &Progress {
            session_file: session,
            original: ps2.card.clone(),
            label: "Memory card 1".into(),
            left_by_itself: true,
        },
        &baseline,
        &keep::Keeping {
            serial: "SCUS-97472".into(),
            work,
            card_backups: folders.card_backups.clone(),
            journals: folders.journals.clone(),
            records: folders.recoveries.clone(),
            guard: &guard,
            quiescence: &closed,
            space: &archivefs_core::save_snapshots::tree_restore::safety::FilesystemSpace,
            keep_automatic: 3,
            unix_seconds: 1_000,
        },
    )
    .unwrap();
    assert!(
        said.contains("BASLUS-21000CLSS") && said.contains("Waiting for your decision"),
        "the closing note does not say what the test expects"
    );
    // After the session the player saves another game on the real card.
    let newer = ps2.with(&ps2.card, "BESLES-55555NEWR");
    fs::copy(newer, &ps2.card).unwrap();

    // As after a restart: a new page finds the recovery on disk.
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert_eq!(scene.state.kept.recoveries.len(), 1);
    scene.state.tab = Tab::Recovery;
    let text = draw(&mut scene, 1400.0);
    // Drawing may start a look of its own; let it finish first.
    wait(&mut scene.state, &ctx);
    for part in [
        "Cheat Finder saves (1)",
        "waiting for your decision",
        "BASLUS-21000CLSS",
        "SLUS-21000, not SCUS-97472",
        "Keep selected",
        "Decide later",
        "Discard…",
        "Advanced: replace the whole card",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let record = scene.state.kept.recoveries[0].listed.record.clone();
    assert_eq!(
        scene.state.kept.recoveries[0].losses,
        Ok(vec!["BESLES-55555NEWR".to_string()])
    );

    scene.state.act(
        &ctx,
        Act::Recovery(RecoveryAction::Keep {
            record,
            names: vec!["BASLUS-21000CLSS".into()],
            session_copy: Vec::new(),
        }),
    );
    wait(&mut scene.state, &ctx);
    scene.state.poll(&ctx);
    wait(&mut scene.state, &ctx);
    let (good, said) = scene.state.message.clone().unwrap();
    assert!(good && said.contains("Cheat Finder saves"), "{said}");
    assert!(
        said.contains("copy was removed"),
        "the recovery copy goes: {said}"
    );
    assert_eq!(
        ps2.saves(),
        ["BASLUS-00001TEST", "BASLUS-21000CLSS", "BESLES-55555NEWR"],
        "the kept save is added and the newer save stays"
    );
    assert!(scene.state.kept.recoveries.is_empty());

    // The player saves yet another game: Undo of the whole card can no
    // longer succeed, so it is not offered, but the kept save's own Undo is.
    let later = ps2.with(&ps2.card, "BESLES-66666LATR");
    fs::copy(later, &ps2.card).unwrap();
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    assert!(scene.state.kept.undo_ok.is_empty());
    assert_eq!(scene.state.kept.kept_saves.len(), 1);
    scene.state.tab = Tab::Recovery;
    let text = draw(&mut scene, 1400.0);
    // Drawing may start a look of its own; let it finish first.
    wait(&mut scene.state, &ctx);
    for part in [
        "Saves Keep Progress kept",
        "Undo available",
        "Undo selected",
        "Undo of the whole card is not available",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    // No backup an Undo or a recovery needs offers Delete.
    let held: Vec<_> = scene
        .state
        .kept
        .holds
        .iter()
        .filter(|(_, holds)| !holds.is_empty())
        .collect();
    assert!(!held.is_empty());

    let record = scene.state.kept.kept_saves[0].record.clone();
    scene.state.act(
        &ctx,
        Act::Recovery(RecoveryAction::UndoSaves {
            record,
            names: vec!["BASLUS-21000CLSS".into()],
            even_if_changed: Vec::new(),
        }),
    );
    wait(&mut scene.state, &ctx);
    scene.state.poll(&ctx);
    wait(&mut scene.state, &ctx);
    let (good, said) = scene.state.message.clone().unwrap();
    assert!(good && said.starts_with("Undone"), "{said}");
    assert_eq!(
        ps2.saves(),
        ["BASLUS-00001TEST", "BESLES-55555NEWR", "BESLES-66666LATR"],
        "only the kept save is undone; both newer saves stay"
    );
    assert!(scene.state.kept.kept_saves.is_empty());

    // A backup nothing holds can be deleted from Backups.
    let free = scene
        .state
        .kept
        .holds
        .iter()
        .find(|(_, holds)| holds.is_empty())
        .map(|(file, _)| file.clone())
        .unwrap();
    scene.state.act(&ctx, Act::DeleteBackup(free.clone()));
    wait(&mut scene.state, &ctx);
    scene.state.poll(&ctx);
    wait(&mut scene.state, &ctx);
    let (good, said) = scene.state.message.clone().unwrap();
    assert!(good && said.contains("freed"), "{said}");
    assert!(!free.exists());
}

/// "Where are my saves?" from the page's held lists: no answer before the
/// page has looked (the asker says "open Saves first", never "no saves"),
/// then the game's places, confirmed, without reading anything again.
#[test]
fn where_are_saves_answers_only_from_what_the_page_has_looked_at() {
    let mut scene = scene();
    scene
        .state
        .set_library(vec![psx(5, "Star Racer (Europe)", "/games/Star.chd")]);
    assert!(scene.state.where_are_saves(5, &[]).is_none());
    let ctx = scene.ctx.clone();
    scene.state.started = true;
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    scene.state.library_known = true;
    draw(&mut scene, 1300.0);
    wait(&mut scene.state, &ctx);
    let answer = scene
        .state
        .where_are_saves(5, &[])
        .expect("held once the page has looked and matched");
    assert!(answer.exists, "{answer:?}");
    assert_eq!(
        answer.certainty,
        archivefs_core::save_library::by_game::Certainty::Confirmed
    );
    assert!(!answer.spots.is_empty());
    // A game the page does not look after (not PS1 or PS2, here not in the
    // library at all) is "not covered", never "no saves".
    let other = scene.state.where_are_saves(999, &[]).unwrap();
    assert!(!other.covered && !other.exists && other.spots.is_empty());
    assert!(answer.covered);
    // A look that is running, or was stopped, gives no answer at all: the
    // page was told to stop waiting, not that there are no saves.
    scene.state.refresh(&ctx);
    assert!(scene.state.where_are_saves(5, &[]).is_none());
    scene.state.stop_waiting();
    assert!(scene.state.job.is_none());
    assert!(scene.state.where_are_saves(5, &[]).is_none());
}

/// Drawing the page marks it started, and a first look that fails finishes
/// nothing: once matching has settled there is still no answer, because
/// nothing was looked at.
#[test]
fn where_are_saves_has_no_answer_before_a_look_has_finished() {
    let mut scene = scene();
    scene
        .state
        .set_library(vec![psx(5, "Star Racer (Europe)", "/games/Star.chd")]);
    scene.state.library_known = true;
    scene.state.started = true;
    scene.state.finish(Outcome::Failed(
        "the save folders could not be found".into(),
    ));
    let ctx = scene.ctx.clone();
    wait(&mut scene.state, &ctx);
    assert!(
        !scene.state.matching() && scene.state.job.is_none(),
        "matching has settled, so only the failed look can hold the answer back"
    );
    assert!(scene.state.where_are_saves(5, &[]).is_none());
}

/// A look that fails after a good one withdraws the answer: the saves may
/// have changed and were not looked at again.
#[test]
fn a_failed_look_after_a_good_one_gives_no_answer() {
    let mut scene = scene();
    scene
        .state
        .set_library(vec![psx(5, "Star Racer (Europe)", "/games/Star.chd")]);
    let ctx = scene.ctx.clone();
    scene.state.started = true;
    scene.state.refresh(&ctx);
    wait(&mut scene.state, &ctx);
    scene.state.library_known = true;
    draw(&mut scene, 1300.0);
    wait(&mut scene.state, &ctx);
    assert!(scene.state.where_are_saves(5, &[]).is_some());
    scene.state.refresh(&ctx);
    scene.state.job = None;
    scene.state.finish(Outcome::Failed(
        "the save folders could not be found".into(),
    ));
    wait(&mut scene.state, &ctx);
    assert!(scene.state.where_are_saves(5, &[]).is_none());
}

/// Review L2: where to look is worked out inside the page's gate, so a
/// look it makes at a drive that hangs (a launcher in ~/.local/bin linked
/// onto it) is given up in a few seconds instead of holding the page.
#[test]
fn where_to_look_is_worked_out_inside_the_gate() {
    use archivefs_core::bounded_paths::{Looked, PathGate, current_gate, look};
    use archivefs_core::repair::duplicate_storage::StorageMap;
    let gate = std::sync::Arc::new(PathGate::with(
        StorageMap::from_mountinfo(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:54 / /net-l2-test rw - nfs4 a:/x rw\n",
        ),
        Duration::from_millis(200),
        Duration::MAX,
    ));
    let (release, held) = std::sync::mpsc::channel::<()>();
    let _ = gate.ask(std::path::Path::new("/net-l2-test/x"), move || {
        held.recv().is_ok()
    });
    let started = std::time::Instant::now();
    let mut inside = false;
    let library = search_through_gate(&gate, || {
        inside = current_gate().is_some();
        assert!(matches!(
            look(std::path::Path::new("/net-l2-test/bin/pcsx2"), || true),
            Looked::NotAnswering
        ));
        SearchRoots::default()
    });
    assert!(inside, "the roots were worked out outside the gate");
    assert!(started.elapsed() < Duration::from_secs(2), "held up");
    assert!(library.entries.is_empty());
    let _ = release.send(());
}
