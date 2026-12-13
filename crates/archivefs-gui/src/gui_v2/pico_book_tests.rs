use super::*;
use crate::gui_v2::tests::{archive, fixture, frame, text};

fn page(dir: &Path, name: &str, size: (u32, u32), shade: u8) -> PathBuf {
    let path = dir.join(name);
    image::RgbImage::from_pixel(size.0, size.1, image::Rgb([shade, 40, 90]))
        .save(&path)
        .unwrap();
    path
}

fn settle(panel: &mut Panel, ctx: &egui::Context) {
    for _ in 0..1000 {
        panel.poll(ctx);
        if panel.job.is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the pictures were never read");
}

fn names(panel: &Panel) -> Vec<(Slot, String)> {
    let book = panel.book.as_ref().unwrap();
    book.pictures
        .iter()
        .map(|(slot, picture)| (*slot, picture.original_name.clone()))
        .collect()
}

#[test]
fn a_player_chooses_reorders_and_finds_the_book_again() {
    archivefs_core::test_environment::isolate_test_data();
    let ctx = egui::Context::default();
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("Made Up.md");
    std::fs::write(&game, vec![7u8; 0x4000]).unwrap();
    let scans = dir.path().join("scans");
    std::fs::create_dir(&scans).unwrap();
    page(&scans, "cover.png", (320, 200), 10);
    page(&scans, "scan1.png", (320, 160), 20);
    page(&scans, "scan2.png", (100, 200), 30);

    let mut panel = Panel::default();
    panel.select(&ctx, (1, game.clone()));
    settle(&mut panel, &ctx);
    assert_eq!(panel.error, None);
    assert!(panel.book.as_ref().unwrap().pictures.is_empty());

    panel.start(&ctx, Action::Folder(scans));
    settle(&mut panel, &ctx);
    assert_eq!(panel.error, None);
    assert_eq!(
        names(&panel),
        [
            (Slot::Cover, "cover.png".to_string()),
            (Slot::Page(1), "scan1.png".to_string()),
            (Slot::Page(2), "scan2.png".to_string()),
        ]
    );
    assert_eq!(panel.textures.len(), 3);

    panel.start(&ctx, Action::Swap(Slot::Page(1), Slot::Page(2)));
    settle(&mut panel, &ctx);
    assert_eq!(names(&panel)[1], (Slot::Page(1), "scan2.png".to_string()));

    // The same game under another name has the same book.
    let renamed = dir.path().join("Renamed.md");
    std::fs::rename(&game, &renamed).unwrap();
    let mut later = Panel::default();
    later.select(&ctx, (2, renamed));
    settle(&mut later, &ctx);
    assert_eq!(names(&later), names(&panel));
}

#[test]
fn a_collection_folder_changes_nothing_until_the_player_picks_a_game() {
    archivefs_core::test_environment::isolate_test_data();
    let ctx = egui::Context::default();
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("Farm Day (USA).md");
    std::fs::write(&game, vec![9u8; 0x4000]).unwrap();
    let scans = dir.path().join("collection");
    std::fs::create_dir(&scans).unwrap();
    for name in ["Aaa_0.png", "Aaa_1.png", "Farm Day_0.png", "Farm Day_1.png"] {
        page(&scans, name, (320, 160), name.len() as u8);
    }
    let mut panel = Panel::default();
    panel.select(&ctx, (1, game));
    settle(&mut panel, &ctx);
    panel.start(&ctx, Action::Folder(scans));
    settle(&mut panel, &ctx);
    assert_eq!(panel.error, None);
    assert!(panel.book.as_ref().unwrap().pictures.is_empty());
    assert_eq!(panel.offers.len(), 2);
    assert_eq!(panel.offers[0].fit, Fit::Same);

    let files = panel.offers[0].files.clone();
    panel.start(&ctx, Action::Files(files));
    settle(&mut panel, &ctx);
    assert!(panel.offers.is_empty());
    assert_eq!(names(&panel)[0], (Slot::Cover, "Farm Day_0.png".into()));
}

#[test]
fn a_damaged_book_leaves_the_player_able_to_choose_its_pictures_again() {
    archivefs_core::test_environment::isolate_test_data();
    let ctx = egui::Context::default();
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("Made Up.md");
    std::fs::write(&game, vec![5u8; 0x4000]).unwrap();
    let key = archivefs_core::pico_storyware::game_key(&game).unwrap();
    let store = Store::open_default().unwrap();
    let first = page(dir.path(), "first.png", (320, 160), 10);
    let book = store.import(&key, &[first]).unwrap().book;
    let kept = store
        .picture_path(&key, book.pictures.values().next().unwrap())
        .unwrap();
    std::fs::write(kept.with_file_name("book.json"), "damaged").unwrap();

    let mut panel = Panel::default();
    panel.select(&ctx, (1, game));
    settle(&mut panel, &ctx);
    assert!(panel.error.is_some());
    // The choose buttons are on once the game is known.
    assert_eq!(panel.key, Some(key));

    let again = page(dir.path(), "again.png", (320, 160), 20);
    panel.start(&ctx, Action::Files(vec![again]));
    settle(&mut panel, &ctx);
    assert_eq!(panel.error, None);
    assert_eq!(names(&panel), [(Slot::Page(1), "again.png".to_string())]);
}

#[test]
fn the_view_opens_the_page_the_game_turned_to_and_lets_the_player_look_elsewhere() {
    let mut panel = Panel::default();
    panel.follow(Some(0));
    panel.follow(Some(3));
    assert_eq!(panel.shown, Slot::Page(3));
    panel.shown = Slot::Page(1);
    panel.follow(Some(3));
    assert_eq!(panel.shown, Slot::Page(1));
    panel.follow(Some(4));
    assert_eq!(panel.shown, Slot::Page(4));
    panel.follow(None);
    assert_eq!(panel.shown, Slot::Page(4));
}

#[test]
fn a_pico_game_s_details_offer_the_book_and_other_games_do_not() {
    for (platform, offered) in [("Sega Pico", true), ("SNES", false)] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.library = Arc::new(super::super::library::Library::new(vec![archive(
            51,
            "Made Up Game",
            Some(platform),
        )]));
        app.router.current = super::super::routes::Route::Game(51);
        let strings = text(&frame(&context, &mut app, [1400.0, 5200.0]));
        let has = |wanted: &str| strings.iter().any(|value| value.contains(wanted));
        assert_eq!(has("Picture book"), offered, "{platform}");
        assert_eq!(has("Choose a folder of pages"), offered, "{platform}");
    }
}

/// Blue: the book comes before the game's facts in a narrow or enlarged
/// window, and is drawn once at every size.
#[test]
fn blue_shows_the_book_once_and_above_the_facts_when_narrow() {
    for (size, narrow) in [([1900.0, 5200.0], false), ([900.0, 5200.0], true)] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.simple.enabled = true;
        app.library = Arc::new(super::super::library::Library::new(vec![archive(
            51,
            "Made Up Game",
            Some("Sega Pico"),
        )]));
        app.router.current = super::super::routes::Route::Game(51);
        frame(&context, &mut app, size);
        let strings = text(&frame(&context, &mut app, size));
        let at = |wanted: &str| strings.iter().position(|value| value == wanted);
        let books = strings.iter().filter(|value| *value == "Picture book");
        assert_eq!(books.count(), 1, "{size:?}: {strings:?}");
        if narrow {
            assert!(at("Picture book") < at("At a glance"), "{strings:?}");
        }
    }
}
