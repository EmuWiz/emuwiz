//! One library with games that are here, one whose file is gone and some on a
//! drive that is away: every page names the same number of games.
use super::App;
use super::identity_review_page::summarize_platform;
use super::tests::{fixture, text};
use archivefs_core::dat::catalogue_selection::CatalogueInventoryInputs;
use archivefs_core::dat::collection_counts::collection_counts;
use archivefs_core::dat::workflow_status::GameCounts;
use archivefs_core::{Config, Database, scan_and_persist};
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
    drop(db);
    fs::rename(&away, root.join("unplugged")).unwrap();
    fs::write(&away, b"not a folder").unwrap();

    let library = super::backend::load_library_with_catalogues(&path, &Default::default()).unwrap();
    assert_eq!(library.games.len(), 9);
    assert_eq!(library.platforms.len(), 1, "{:?}", library.platforms);
    let system = library.platforms.keys().next().unwrap().clone();
    const GAMES: usize = 8;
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
    assert_eq!(GameCounts::from_collection(&counts).games, GAMES, "status");
    app.library = Arc::new(library);

    let of_the_system = vec![(system.clone(), GAMES)];
    for with_missing in [false, true] {
        app.filter.show_missing = with_missing;
        // What the person has: never with the missing one.
        assert_eq!(app.home_figures()[0].value, GAMES.to_string());
        assert_eq!(app.largest_systems(4), of_the_system, "Home's cards");
        let systems: Vec<_> = app.library.totals().collect();
        assert_eq!(systems, [(&system, GAMES)], "Systems");
        let parts = summarize_platform(&app.library, &system);
        let sum = parts.verified
            + parts.matched
            + parts.need_choice
            + parts.not_checked
            + parts.no_data
            + parts.no_match;
        assert_eq!(sum, GAMES, "Identify Games: its parts");
        let shown = draw(&mut app, |app, ui| app.identify_system_cards(ui));
        assert!(shown.contains(&format!("{GAMES} games")), "{shown:?}");

        // A list, and the numbers over it: as the person chose.
        let listed = GAMES + usize::from(with_missing);
        assert_eq!(app.library.filter(&app.filter).len(), listed, "Games");
        let rows = [(String::new(), listed), (system.clone(), listed)];
        assert_eq!(app.platform_rows(), rows, "Big Picture");
        app.filter.platform = system.clone();
        let shown = draw(&mut app, |app, ui| app.games(ui)).join("\n");
        let says = format!("{system}: {listed} catalogued games");
        assert!(shown.contains(&says), "{shown}");
        let shown = draw(&mut app, |app, ui| app.museum(ui)).join("\n");
        for says in [
            format!("{listed} catalogued games"),
            format!("All systems ({listed})"),
            format!("{system} ({listed})"),
            format!("{listed} title(s)"),
        ] {
            assert!(shown.contains(&says), "{says}: {shown}");
        }
        app.filter.platform.clear();
    }
    // Where all records are worked on, it says that a missing one is among them.
    assert_eq!(app.library.all_of(&system), "9, including 1 missing");
}
