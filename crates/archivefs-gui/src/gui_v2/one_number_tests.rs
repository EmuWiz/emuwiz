//! One library with games that are here, one whose file is gone, some on a
//! drive that is away and one an emulator installed: every page names the same
//! number of games.
use super::App;
use super::identity_review_page::summarize_platform;
use super::tests::{fixture, text};
use archivefs_core::dat::catalogue_selection::CatalogueInventoryInputs;
use archivefs_core::dat::collection_counts::collection_counts;
use archivefs_core::dat::workflow_status::{
    GameCounts, LastCount, StatusFacts, VerifiedNow, WorkflowStatus,
};
use archivefs_core::launch::installed_game::{
    InstalledGameIdentity, InstalledGameRecord, InstallerKind,
};
use archivefs_core::{Config, Database, InstalledInventory, scan_and_persist};
use eframe::egui;
use std::fs;
use std::path::Path;
use std::sync::Arc;

fn fill(folder: &Path, names: &[&str]) {
    fs::create_dir_all(folder).unwrap();
    for name in names {
        fs::write(folder.join(name), name.as_bytes()).unwrap();
    }
}

fn draw(app: &mut App, page: fn(&mut App, &mut egui::Ui)) -> Vec<String> {
    let context = egui::Context::default();
    super::readable_style(&context);
    let input = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 2400.0),
        )),
        ..Default::default()
    };
    let mut draw = || {
        context.run(input(), |context| {
            egui::CentralPanel::default().show(context, |ui| page(app, ui));
        })
    };
    let _ = draw();
    text(&draw())
}

#[test]
fn every_page_names_the_same_number_of_games() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (here, away) = (root.join("here"), root.join("away"));
    fill(
        &here.join("nes"),
        &["a.nes", "b.nes", "c.nes", "d.nes", "gone.nes"],
    );
    fill(
        &away.join("nes"),
        &["e.nes", "f.nes", "g.nes", "not known.nes"],
    );
    let path = root.join("library.sqlite3");
    let mut db = Database::open_or_create(&path).unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![here.clone(), away.clone()],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "test").unwrap();
    // Both are marked missing; of the second nobody can know once its drive
    // is away.
    fs::remove_file(here.join("nes/gone.nes")).unwrap();
    fs::remove_file(away.join("nes/not known.nes")).unwrap();
    let missing = scan_and_persist(&mut db, &config, "test")
        .unwrap()
        .counts
        .archives_missing;
    assert_eq!(missing, 2);
    let installed = root.join("dev_hdd0/game");
    let one = InstalledGameRecord {
        identity: InstalledGameIdentity {
            installer: InstallerKind::Rpcs3,
            platform: "PS3".into(),
            stable_id: "NPEB00747".into(),
        },
        title: Some("An installed game".into()),
        version: None,
        install_folder: installed.join("NPEB00747"),
        startable: Ok(()),
    };
    fs::create_dir_all(&one.install_folder).unwrap();
    db.sync_installed_games(
        &installed,
        InstallerKind::Rpcs3,
        InstalledInventory::Read(&[one]),
    )
    .unwrap();
    drop(db);
    fs::rename(&away, root.join("unplugged")).unwrap();
    fs::write(&away, b"not a folder").unwrap();

    let library = super::backend::load_library_with_catalogues(&path, &Default::default()).unwrap();
    assert_eq!(library.games.len(), 10);
    assert_eq!(library.platforms.len(), 2, "{:?}", library.platforms);
    let ps3 = "PS3".to_string();
    let system = library.platforms.keys().find(|one| **one != ps3).unwrap();
    let system = system.clone();
    const OF_THE_SYSTEM: usize = 8;
    const GAMES: usize = OF_THE_SYSTEM + 1;
    assert_eq!(library.total(), GAMES);
    let counts = collection_counts(
        &path,
        CatalogueInventoryInputs {
            local_registry: &Default::default(),
            managed_sources: &Default::default(),
            managed_root: dir.path(),
            limits: Default::default(),
        },
    )
    .unwrap();
    let status = GameCounts::from_collection(&counts);
    assert_eq!((status.games, status.installed), (GAMES, 1), "status");
    let parts = status.verified
        + status.matched_before
        + status.arcade_sets
        + status.checked_without_match
        + status.need_choice
        + status.to_check
        + status.waiting
        + status.installed;
    assert_eq!(parts, GAMES, "the status: its parts");
    let says = "1 installed game, not checked against catalogues";
    let line = WorkflowStatus::new(StatusFacts {
        games: Some(status),
        ..Default::default()
    })
    .count_lines()[1]
        .clone();
    assert!(line.starts_with(&format!("{GAMES} games: ")), "{line}");
    assert!(line.contains(says), "{line}");
    let line = super::auto_identify::counts_text(&counts);
    assert!(line.contains(&format!("{GAMES} current games")), "{line}");
    assert!(line.contains(says), "{line}");

    // The first pictures of a start, before any storage was looked at: the
    // numbers are those of the lists, and nothing is taken away afterwards.
    let mut early = library.clone();
    early.mark_storage_pending();
    let all = super::library::Filter::default();
    let listed = early.filter(&all).len();
    assert_eq!((early.total(), listed), (GAMES - 1, GAMES - 1));
    assert_eq!(
        early.totals().map(|(_, games)| games).sum::<usize>(),
        listed
    );
    let lines = early.breakdown(listed, listed, false);
    assert_eq!((lines.filtered, lines.missing_hidden), (0, 2));
    assert_eq!(lines.accounted(), lines.records);
    let with_missing = super::library::Filter {
        show_missing: true,
        ..Default::default()
    };
    let listed = early.filter(&with_missing).len();
    let systems = early.systems(true).map(|(_, games)| games);
    assert_eq!(systems.sum::<usize>(), listed);
    let said = super::ask_wizzy_state::collection_summary(&early);
    assert_eq!(said.unavailable_games, None, "not known yet");
    early.set_storage(&[]);
    assert_eq!(early.left_out(None), 2, "both, once storage has answered");
    app.library = Arc::new(library);

    let by_size = vec![(system.clone(), OF_THE_SYSTEM), (ps3.clone(), 1)];
    for with_missing in [false, true] {
        app.filter.show_missing = with_missing;
        // What the person has: never with the missing one.
        assert_eq!(app.home_figures()[0].value, GAMES.to_string());
        let read = VerifiedNow::Known {
            verified: 0,
            games: GAMES,
        };
        assert_eq!(app.verified_now(), read, "catalogues and Identify Games");
        assert_eq!(app.largest_systems(4), by_size, "Home's cards");
        let mut systems: Vec<_> = app.library.totals().collect();
        systems.sort_by_key(|(_, games)| std::cmp::Reverse(*games));
        assert_eq!(systems, [(&system, OF_THE_SYSTEM), (&ps3, 1)], "Systems");
        let parts = summarize_platform(&app.library, &system);
        let sum = parts.verified
            + parts.matched
            + parts.need_choice
            + parts.not_checked
            + parts.no_data
            + parts.no_match;
        assert_eq!(sum, OF_THE_SYSTEM, "Identify Games: its parts");
        let shown = draw(&mut app, |app, ui| app.identify_system_cards(ui));
        assert!(
            shown.contains(&format!("{OF_THE_SYSTEM} games")),
            "{shown:?}"
        );

        // A list, and the numbers over it: as the person chose.
        let listed = GAMES + usize::from(with_missing);
        assert_eq!(app.library.filter(&app.filter).len(), listed, "Games");
        let here = OF_THE_SYSTEM + usize::from(with_missing);
        let mut rows = app.platform_rows();
        rows.sort_by_key(|(_, games)| std::cmp::Reverse(*games));
        let expected = [
            (String::new(), listed),
            (system.clone(), here),
            (ps3.clone(), 1),
        ];
        assert_eq!(rows, expected, "Big Picture");
        app.filter.platform = system.clone();
        let shown = draw(&mut app, |app, ui| app.games(ui)).join("\n");
        let name = archivefs_core::platform::display_name_for(&system).to_string();
        let says = format!("{name}: {here} catalogued games");
        assert!(shown.contains(&says), "{shown}");
        let shown = draw(&mut app, |app, ui| app.museum(ui)).join("\n");
        for says in [
            format!("{listed} catalogued games"),
            format!("All systems ({listed})"),
            format!("{name} ({here})"),
            format!("{here} title(s)"),
        ] {
            assert!(shown.contains(&says), "{says}: {shown}");
        }
        app.filter.platform.clear();
    }
    // Where all records are worked on, it says that a missing one is among them.
    assert_eq!(app.library.all_of(&system), "9, including 1 missing");
}

/// A Wii U update or DLC is shown under its game, never as a game of its own,
/// and stays listed when its game is not in the list.
#[test]
fn wii_u_updates_and_dlc_are_shown_under_their_game() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let here = root.join("here");
    fill(
        &here.join("wiiu"),
        &[
            "Made Up Game [000500001011AA00].7z",
            "Made Up Game [0005000E1011AA00] [UPDATE v16].7z",
            "Made Up Game [0005000C1011AA00] [DLC].7z",
            "Alone [0005000E1022BB00] [UPDATE v16].7z",
            "Other Game [000500001033CC00].7z",
        ],
    );
    let path = root.join("library.sqlite3");
    let mut db = Database::open_or_create(&path).unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![here],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "test").unwrap();
    drop(db);
    let library = super::backend::load_library_with_catalogues(&path, &Default::default()).unwrap();
    assert_eq!((library.games.len(), library.total()), (5, 2));
    assert_eq!(library.updates_and_dlc(None, false), 3);
    app.library = std::sync::Arc::new(library);
    let titles = |app: &mut super::App| -> Vec<String> {
        let all = app.browse_play_indices();
        let rows = app.updates_under_their_game(all);
        let again = app.browse_play_indices();
        assert!(std::sync::Arc::ptr_eq(
            &rows,
            &app.updates_under_their_game(again)
        ));
        rows.iter()
            .map(|at| app.library.games[*at].shown_title())
            .collect()
    };
    let mut listed = titles(&mut app);
    listed.sort();
    assert_eq!(
        listed,
        ["Alone \u{b7} Update", "Made Up Game", "Other Game"]
    );
    // Searched for by itself, it is there: nothing disappears.
    app.filter.search = "[DLC]".into();
    assert_eq!(titles(&mut app), ["Made Up Game \u{b7} DLC"]);
    app.filter.search.clear();

    let mut page = |title: &str, end: &str| {
        let library = app.library.clone();
        let game = library
            .games
            .iter()
            .find(|game| game.title.starts_with(title) && game.list_title().ends_with(end))
            .unwrap();
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| app.updates_and_dlc_panel(ui, game));
        });
        let mut said = String::new();
        for shape in &output.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                said.push_str(text.galley.text());
                said.push('\n');
            }
        }
        said
    };
    let base = page("Made Up Game", "AA00]");
    assert!(base.contains("Updates and DLC"), "{base}");
    assert!(
        base.contains("\u{b7} Update") && base.contains("\u{b7} DLC"),
        "{base}"
    );
    assert!(page("Made Up Game", "DLC").contains("It belongs to:"));
    assert!(page("Alone", "Update").contains("is not in your library"));
    assert_eq!(page("Other Game", "]"), "");
}

/// Switch updates and DLC are in the lists, marked, and in no number of games:
/// the pages and the catalogue count leave out the same ones and say so.
#[test]
fn updates_and_dlc_are_listed_and_said_beside_the_number_of_games() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let here = root.join("here");
    fill(
        &here.join("switch"),
        &[
            "Made Up Game [0100AAAAAAAA8000][v0].nsp",
            "Made Up Game [0100AAAAAAAA8800][v65536].nsp",
            "Made Up Game [0100AAAAAAAA9001][v0].nsp",
            "No ID In Its Name.nsp",
        ],
    );
    let path = root.join("library.sqlite3");
    let mut db = Database::open_or_create(&path).unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![here],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "test").unwrap();
    drop(db);
    let library = super::backend::load_library_with_catalogues(&path, &Default::default()).unwrap();
    const GAMES: usize = 2;
    const EXTRA: usize = 2;
    let all = super::library::Filter::default();
    assert_eq!(library.filter(&all).len(), GAMES + EXTRA, "all are listed");
    assert_eq!(library.total(), GAMES);
    assert_eq!(library.updates_and_dlc(None, false), EXTRA);
    assert_eq!(
        library.totals().map(|(_, games)| games).sum::<usize>(),
        GAMES
    );
    let marked = |end: &str| {
        let ends = |title: &String| title.ends_with(end);
        let titles = library.games.iter();
        let titles: Vec<_> = titles.map(|game| game.list_title()).filter(ends).collect();
        titles.len()
    };
    assert_eq!((marked(" Update"), marked(" DLC")), (1, 1));

    let counts = collection_counts(
        &path,
        CatalogueInventoryInputs {
            local_registry: &Default::default(),
            managed_sources: &Default::default(),
            managed_root: dir.path(),
            limits: Default::default(),
        },
    )
    .unwrap();
    let status = GameCounts::from_collection(&counts);
    assert_eq!((status.games, status.updates_and_dlc), (GAMES, EXTRA));
    let says = "2 games, plus 2 updates and DLC: ";
    let line = WorkflowStatus::new(StatusFacts {
        games: Some(status),
        ..Default::default()
    })
    .count_lines()[1]
        .clone();
    assert!(line.starts_with(says), "{line}");
    let line = super::auto_identify::counts_text(&counts);
    let says = "2 current games, plus 2 updates and DLC: ";
    assert!(line.contains(says), "{line}");

    let system = library.platforms.keys().next().unwrap().clone();
    let parts = summarize_platform(&library, &system);
    let sum = parts.verified
        + parts.matched
        + parts.need_choice
        + parts.not_checked
        + parts.no_data
        + parts.no_match;
    assert_eq!(sum, GAMES, "Identify Games: its parts");
    app.library = Arc::new(library);
    app.loaded = true;
    let figure = &app.home_figures()[0];
    assert_eq!(figure.value, GAMES.to_string());
    assert_eq!(figure.note.as_deref(), Some("plus 2 updates and DLC"));
    app.filter.platform = system;
    for page in [
        draw(&mut app, |app, ui| app.games(ui)),
        draw(&mut app, |app, ui| app.museum(ui)),
    ] {
        let says = "2 catalogued games, plus 2 updates and DLC";
        assert!(page.join("\n").contains(says), "{page:?}");
    }
}

/// A made-up Switch package with nothing but a ticket, which is named after
/// the title ID.
fn switch_package(title_id: &str) -> Vec<u8> {
    let name = format!("{title_id}0000000000000010.tik\0");
    let mut bytes = b"PFS0".to_vec();
    bytes.extend(1_u32.to_le_bytes());
    bytes.extend((name.len() as u32).to_le_bytes());
    bytes.extend([0; 4 + 24]);
    bytes.extend(name.as_bytes());
    bytes
}

/// A Switch update whose name does not say so is one by its own contents: it
/// stays listed, marked, and is in no number of games. Where the name and the
/// contents disagree, the game's page shows both and nothing is decided.
#[test]
fn a_switch_update_is_known_by_its_own_contents() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let here = root.join("here");
    let folder = here.join("switch");
    fs::create_dir_all(&folder).unwrap();
    for (name, title_id) in [
        ("Made Up Game v1.4.nsp", "0100aaaaaaaa8800"),
        ("Two Answers [0100BBBBBBBB8000].nsp", "0100bbbbbbbb8800"),
    ] {
        fs::write(folder.join(name), switch_package(title_id)).unwrap();
    }
    fs::write(folder.join("Broken.nsp"), b"PFS0\xff\xff\xff\xff").unwrap();
    let path = root.join("library.sqlite3");
    let mut db = Database::open_or_create(&path).unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![here],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "test").unwrap();
    drop(db);
    let library = super::backend::load_library_with_catalogues(&path, &Default::default()).unwrap();
    let all = super::library::Filter::default();
    assert_eq!(library.filter(&all).len(), 3, "all are listed");
    assert_eq!(library.total(), 2);
    assert_eq!(library.updates_and_dlc(None, false), 1);
    app.library = Arc::new(library);
    let mut page = |title: &str| {
        let library = app.library.clone();
        let game = (library.games.iter())
            .find(|game| game.title.starts_with(title))
            .unwrap();
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| app.updates_and_dlc_panel(ui, game));
        });
        let said: Vec<_> = (output.shapes.iter())
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        (game.list_title(), said.join("\n"))
    };
    let (title, said) = page("Made Up Game");
    assert!(title.ends_with("\u{b7} Update"), "{title}");
    assert!(
        said.contains("Update (from the file's own contents)"),
        "{said}"
    );
    assert!(said.contains("not a game of its own"), "{said}");
    let (title, said) = page("Two Answers");
    assert!(!title.contains('\u{b7}'), "{title}");
    assert!(said.contains("Base game [0100BBBBBBBB8000]"), "{said}");
    assert!(said.contains("Update [0100BBBBBBBB8800]"), "{said}");
    assert_eq!(page("Broken").1, "");
}

/// While the catalogue results are being read, and when they cannot be, no
/// page says that none is verified. A 0 that was read is said.
#[test]
fn no_page_says_none_is_verified_before_that_is_known() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let game = super::tests::archive(1, "Alpha", Some("SNES"));
    let read = super::library::Library::new(vec![game]);
    assert!(read.total() > 0 && read.settled());
    let mut reading = read.clone();
    reading.mark_checks_pending();
    let mut failed = reading.clone();
    failed.checks_failed();
    let games = read.total();
    let zero = format!("0 of {games} game");
    const LAST: &str = "15 of 20 games verified. Last known:";
    let last = LastCount {
        games: GameCounts {
            games: 20,
            verified: 15,
            ..Default::default()
        },
        ..Default::default()
    };
    for (library, now, home, first, later) in [
        (
            reading,
            VerifiedNow::Reading,
            "Checking\u{2026}",
            "Checking\u{2026} EmuWiz is reading",
            LAST,
        ),
        (
            failed,
            VerifiedNow::NotRead,
            "Not read",
            "EmuWiz could not read which of your games are verified.",
            LAST,
        ),
        (
            read,
            VerifiedNow::Known { verified: 0, games },
            "0",
            zero.as_str(),
            zero.as_str(),
        ),
    ] {
        app.library = Arc::new(library);
        app.loaded = true;
        assert_eq!(app.verified_now(), now);
        let figures = app.home_figures();
        let figure = figures.iter().find(|figure| figure.label == "Verified");
        assert_eq!(figure.unwrap().value, home);
        let told = super::ask_wizzy_state::collection_summary(&app.library).verified_games;
        let known = matches!(now, VerifiedNow::Known { .. });
        assert_eq!(told, known.then_some(0), "Mr Wizzy");
        let facts = super::ask_wizzy_state::collection_summary(&app.library);
        let says = archivefs_core::facts::about_collection(&facts);
        let confirmed = says.iter().any(|fact| fact.statement.contains("confirmed"));
        assert_eq!(confirmed, known, "Mr Wizzy: {says:?}");
        let shown = draw(&mut app, |app, ui| app.home_figure_row(ui));
        assert!(shown.iter().any(|line| line == home), "Home: {shown:?}");
        for (count, says) in [(None, first), (Some(last.clone()), later)] {
            app.auto_identify.last_count_for_test(count.clone());
            let card = draw(&mut app, |app, ui| app.show_auto_identify(ui));
            let page = WorkflowStatus::new(StatusFacts {
                games_last_known: count.is_some(),
                games: count.map(|last| last.games),
                ..Default::default()
            })
            .verified_line(app.verified_now());
            assert!(card.iter().any(|line| line.starts_with(says)), "{card:?}");
            assert!(page.starts_with(says), "{page}");
            if !known {
                assert!(
                    !card.iter().any(|line| line.starts_with("0 of")),
                    "{card:?}"
                );
            }
        }
    }
    app.loaded = false;
    assert_eq!(app.verified_now(), VerifiedNow::Reading, "a first start");
}

/// The fifth state: games that were verified wait for a drive that is not
/// connected. Every page that takes the shared state says so, never "0 of N".
#[test]
fn verified_games_on_a_drive_that_is_away_are_said_never_counted_as_none() {
    use archivefs_core::catalogue_health::FolderState;
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let game = super::tests::archive(1, "Alpha", Some("SNES"));
    let mut library = super::library::Library::new(vec![game]);
    library.games[0].storage = Some(FolderState::Away);
    library.games[0].dat_state = Some(archivefs_core::LibraryDatState::Verified);
    library.recount_away();
    let games = library.total();
    app.library = Arc::new(library);
    app.loaded = true;
    let now = app.verified_now();
    assert_eq!(
        now,
        VerifiedNow::Waiting {
            verified: 0,
            games,
            waiting: 1
        }
    );
    let page = WorkflowStatus::new(StatusFacts::default()).verified_line(now);
    assert!(page.contains("wait for their drive"), "{page}");
    assert!(!page.starts_with("0 of"), "{page}");
    let figures = app.home_figures();
    let verified = figures.iter().find(|f| f.label == "Verified").unwrap();
    assert_eq!(verified.value, "Waiting");
    // Mr Wizzy is not told "0 are confirmed" while the drive is away.
    let summary = super::ask_wizzy_state::collection_summary(&app.library);
    assert_eq!(summary.verified_games, None);
    let says = archivefs_core::facts::about_collection(&summary);
    assert!(
        !says.iter().any(|fact| fact.statement.contains("confirmed")),
        "{says:?}"
    );
}

/// A game on the away drive that is already counted as verified is not also
/// counted as waiting ("300 more" would be wrong).
#[test]
fn a_game_is_never_counted_as_verified_and_as_waiting() {
    use archivefs_core::catalogue_health::FolderState;
    let mut library =
        super::library::Library::new(vec![super::tests::archive(1, "Alpha", Some("SNES"))]);
    library.games[0].storage = Some(FolderState::Away);
    library.games[0].dat_exact = Some(None);
    library.verification = super::library::VerificationCounts::of(&library.games);
    assert_eq!(library.verification.verified, 1);
    assert_eq!(library.verification.away_matched, 0, "not counted twice");
    library.recount_away();
    assert_eq!(library.verification.away_matched, 0);
}
