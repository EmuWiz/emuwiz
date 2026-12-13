use super::*;

const KEY: &str = "0123456789abcdef";

fn picture(folder: &Path, name: &str, width: u32, height: u32, colour: [u8; 3]) -> PathBuf {
    let path = folder.join(name);
    image::RgbImage::from_pixel(width, height, image::Rgb(colour))
        .save(&path)
        .unwrap();
    path
}

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::at(dir.path().join("books"));
    (dir, store)
}

fn places(names: &[&str]) -> Vec<(Slot, String)> {
    let files: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
    suggest_places(&files)
        .0
        .into_iter()
        .map(|(slot, file)| (slot, name_of(&file)))
        .collect()
}

#[test]
fn picodrive_names_are_obeyed_and_other_names_follow_reading_order() {
    assert_eq!(
        places(&["Game_pad.png", "Game_4.png", "Game_0.png", "Game_2.png"]),
        [
            (Slot::Cover, "Game_0.png".into()),
            (Slot::Page(2), "Game_2.png".into()),
            (Slot::Page(4), "Game_4.png".into()),
            (Slot::Pad, "Game_pad.png".into()),
        ]
    );
    assert_eq!(
        places(&["scan 10.jpg", "scan 2.jpg"]),
        [
            (Slot::Page(1), "scan 2.jpg".into()),
            (Slot::Page(2), "scan 10.jpg".into()),
        ]
    );
    assert_eq!(
        places(&["a.png", "cover.png"])[0],
        (Slot::Cover, "cover.png".into())
    );
    let seven = [
        "1.png", "2.png", "3.png", "4.png", "5.png", "6.png", "7.png",
    ];
    assert_eq!(places(&seven)[0], (Slot::Cover, "1.png".into()));
}

#[test]
fn a_collection_offers_each_games_pages_with_the_likely_one_first() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "MOON TALES S_0.png",
        "MOON TALES S_1.PNG",
        "Farm Day_0.png",
        "Farm Day_1.png",
        "pad.png",
    ] {
        fs::write(dir.path().join(name), b"x").unwrap();
    }
    let own_folder = dir.path().join("River Trip");
    fs::create_dir(&own_folder).unwrap();
    fs::write(own_folder.join("a.png"), b"x").unwrap();
    let sets = |title: &str| page_sets(dir.path(), &[title.to_string()]).unwrap();

    let found = sets("Pretty Moon Tales S - Adventure (Japan)");
    assert_eq!(found.len(), 3);
    assert_eq!(
        (found[0].name.as_str(), found[0].fit),
        ("MOON TALES S", Fit::Similar)
    );
    let (placed, left) = suggest_places(&found[0].files);
    let slots: Vec<Slot> = placed.iter().map(|(slot, _)| *slot).collect();
    assert_eq!(slots, [Slot::Cover, Slot::Page(1), Slot::Pad]);
    assert!(left.is_empty());

    assert_eq!(sets("Farm Day (USA) (Beta)")[0].fit, Fit::Same);
    assert_eq!(sets("River Trip (Europe)")[0].name, "River Trip");
    assert!(
        sets("Nothing Like It")
            .iter()
            .all(|set| set.fit == Fit::Other)
    );

    // One game's folder is taken as it is, whatever its files are called.
    let one = page_sets(&own_folder, &["Nothing Like It".into()]).unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].files.len(), 1);
    let empty = tempfile::tempdir().unwrap();
    assert!(page_sets(empty.path(), &[]).is_err());
}

#[test]
fn games_with_one_picture_each_stay_separate_choices() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["GameA_0.png", "gamea_1.png", "GameB_0.png", "loose.png"] {
        fs::write(dir.path().join(name), b"x").unwrap();
    }
    let sets = page_sets(dir.path(), &["GameB (Japan)".into()]).unwrap();
    assert_eq!((sets[0].name.as_str(), sets[0].files.len()), ("GameB", 1));
    let others: usize = sets[1..].iter().map(|set| set.files.len()).sum();
    // GameA has its two pictures, and the one named otherwise is not lost.
    assert_eq!((sets.len(), others), (3, 3));
}

#[test]
fn a_damaged_book_is_set_aside_with_its_pictures_when_new_ones_are_chosen() {
    let (dir, store) = store();
    let old = picture(dir.path(), "old.png", 400, 200, [200, 0, 0]);
    let book = store.import(KEY, &[old]).unwrap().book;
    let kept = store
        .picture_path(KEY, &book.pictures[&Slot::Page(1)])
        .unwrap();
    let file = kept.with_file_name("book.json");
    let damaged = format!("{}!", fs::read_to_string(&file).unwrap());
    fs::write(&file, &damaged).unwrap();
    assert!(store.load(KEY).is_err());

    let bad = dir.path().join("bad.png");
    fs::write(&bad, b"not a picture").unwrap();
    assert!(store.import(KEY, &[bad]).is_err());
    assert!(kept.is_file());

    let new = picture(dir.path(), "new.png", 400, 200, [0, 0, 200]);
    let book = store.import(KEY, &[new]).unwrap().book;
    assert_eq!(store.load(KEY).unwrap(), book);
    let aside = file.with_file_name("book-aside-1.json");
    assert_eq!(fs::read_to_string(aside).unwrap(), damaged);
    assert!(kept.is_file());
}

#[test]
fn the_name_inside_the_cartridge_helps_to_find_its_pages() {
    let dir = tempfile::tempdir().unwrap();
    let game = dir.path().join("Long Name (Japan).md");
    let mut rom = vec![b' '; 0x400];
    rom[0x150..0x15a].copy_from_slice(b"MOON  TALE");
    fs::write(&game, &rom).unwrap();
    let titles = titles_of(&game);
    assert_eq!(titles[0], "Long Name (Japan)");
    assert!(titles.contains(&"MOON  TALE".to_string()));
}

#[test]
fn a_chosen_book_is_kept_reordered_and_forgotten_without_touching_the_players_files() {
    let (dir, store) = store();
    let first = picture(dir.path(), "one.png", 400, 200, [200, 0, 0]);
    let second = picture(dir.path(), "two.png", 400, 200, [0, 0, 200]);
    let before = fs::read(&first).unwrap();
    let imported = store.import(KEY, &[second.clone(), first.clone()]).unwrap();
    assert!(imported.left_out.is_empty());
    let book = store.load(KEY).unwrap();
    assert_eq!(book, imported.book);
    assert_eq!(book.pictures[&Slot::Page(1)].original_name, "one.png");

    let book = store.swap(KEY, Slot::Page(1), Slot::Page(2)).unwrap();
    assert_eq!(book.pictures[&Slot::Page(1)].original_name, "two.png");
    assert_eq!(book.pictures[&Slot::Page(2)].original_name, "one.png");
    let book = store.swap(KEY, Slot::Page(2), Slot::Cover).unwrap();
    assert_eq!(book.pictures.len(), 2);
    assert_eq!(store.load(KEY).unwrap(), book);

    let gone = store
        .picture_path(KEY, &book.pictures[&Slot::Cover])
        .unwrap();
    assert!(gone.is_file());
    store.remove(KEY, Slot::Cover).unwrap();
    assert!(!gone.exists(), "EmuWiz's own copy goes with the page");
    assert_eq!(fs::read(&first).unwrap(), before);
    assert!(second.is_file());
}

#[test]
fn pictures_that_cannot_be_used_are_named_and_never_replace_a_good_book() {
    let (dir, store) = store();
    let good = picture(dir.path(), "good.png", 400, 200, [1, 2, 3]);
    let bad = dir.path().join("bad.png");
    fs::write(&bad, b"not a picture").unwrap();
    let imported = store.import(KEY, &[good, bad.clone()]).unwrap();
    assert_eq!(imported.book.pictures.len(), 1);
    assert_eq!(imported.left_out.len(), 1);
    assert!(imported.left_out[0].starts_with("bad.png"));
    assert!(store.import(KEY, &[bad]).is_err());
    let book = store.load(KEY).unwrap();
    assert_eq!(book, imported.book);
    let kept = book.pictures.values().next().unwrap();
    assert!(store.picture_path(KEY, kept).unwrap().is_file());
}

#[test]
fn a_page_fills_the_area_the_pen_is_measured_over_and_a_single_page_keeps_its_shape() {
    let white = image::DynamicImage::from(image::RgbImage::from_pixel(
        900,
        420,
        image::Rgb([255, 255, 255]),
    ));
    let spread = for_screen(&white, 320, 160).to_rgb8();
    assert_eq!(spread.dimensions(), (320, 160));
    assert_eq!(spread.get_pixel(0, 0).0, [255, 255, 255]);
    let tall = image::DynamicImage::from(image::RgbImage::from_pixel(
        300,
        600,
        image::Rgb([255, 255, 255]),
    ));
    let single = for_screen(&tall, 320, 160).to_rgb8();
    assert_eq!(single.dimensions(), (320, 160));
    assert_eq!(single.get_pixel(0, 80).0, [0, 0, 0]);
    assert_eq!(single.get_pixel(160, 80).0, [255, 255, 255]);
}

#[test]
fn a_loose_game_with_a_book_gets_a_private_copy_with_its_pages_and_one_without_does_not() {
    let (dir, store) = store();
    let games = dir.path().join("games");
    fs::create_dir(&games).unwrap();
    let rom = games.join("Book (Japan).md");
    let mut bytes = vec![7u8; 0x400];
    bytes[0x100..0x110].copy_from_slice(b"SEGA PICO       ");
    fs::write(&rom, &bytes).unwrap();
    let safe = || Ok(());
    assert!(stage_loose_from(&store, &rom, SEGA_PICO_PLATFORM, safe, |_| true).is_none());

    let key = game_key(&rom).unwrap();
    let page = picture(dir.path(), "x_1.png", 640, 320, [10, 20, 30]);
    let pad = picture(dir.path(), "x_pad.png", 640, 480, [10, 20, 30]);
    store.import(&key, &[page, pad]).unwrap();
    assert!(stage_loose_from(&store, &rom, "MegaDrive", safe, |_| true).is_none());
    assert!(stage_loose_from(&store, &rom, SEGA_PICO_PLATFORM, safe, |_| false).is_none());
    // Unsafe save folders: no temporary copy, and the reason is kept.
    let refused = || Err("saves are kept beside the game".to_string());
    assert!(stage_loose_from(&store, &rom, SEGA_PICO_PLATFORM, refused, |_| true).is_none());
    assert!(live::state(&key).note.unwrap().contains("saves are kept"));

    let staged = stage_loose_from(&store, &rom, SEGA_PICO_PLATFORM, safe, |_| true).unwrap();
    assert_eq!(fs::read(staged.path()).unwrap(), bytes);
    let folder = staged.path().parent().unwrap().to_path_buf();
    assert_ne!(folder, games);
    assert!(folder.join("Book (Japan)_1.png").is_file());
    let pad = image::open(folder.join("Book (Japan)_pad.png")).unwrap();
    assert_eq!((pad.width(), pad.height()), (320, 224));
    assert_eq!(
        fs::read_dir(&games).unwrap().count(),
        1,
        "nothing beside the game"
    );

    // A renamed game keeps its book.
    let renamed = games.join("Other name.md");
    fs::rename(&rom, &renamed).unwrap();
    assert_eq!(game_key(&renamed).unwrap(), key);
    drop(staged);
    assert!(!folder.exists(), "the temporary copy is removed");
}

#[test]
fn the_page_is_followed_from_picodrives_own_messages_and_ends_with_the_game() {
    let mut state = live::State::default();
    for (line, page, on_screen) in [
        ("[INFO] [Environ] SET_MESSAGE: Page 1", Some(1), false),
        (
            "[INFO] [Environ] SET_MESSAGE: Input: Pen on Storyware",
            Some(1),
            true,
        ),
        ("[INFO] [Environ]: SET_MESSAGE: Page 2", Some(2), true),
        (
            "[INFO] [Environ] SET_MESSAGE: Input: Pen on Pad",
            Some(2),
            false,
        ),
        ("[INFO] Page 5", Some(2), false),
        ("[INFO] [Environ] SET_MESSAGE: Test Page", None, false),
    ] {
        live::heard_line(&mut state, line);
        assert_eq!(
            (state.page, state.book_on_screen),
            (page, on_screen),
            "{line}"
        );
    }

    let key = "00000000000000aa";
    let rom = Path::new("/tmp/emuwiz-zip-rom-test/Book.md");
    live::begin(key, rom);
    let output = b"noise\n[INFO] [Environ] SET_MESSAGE: Page 3\nmore".as_slice();
    let mut followed = live::follow(output, &["-L".into(), rom.into()]);
    assert_eq!(live::state(key).page, Some(0));
    let mut through = Vec::new();
    followed.read_to_end(&mut through).unwrap();
    assert_eq!(through, output, "the captured output is unchanged");
    assert_eq!(live::state(key).page, Some(3));
    assert!(live::state(key).playing);
    drop(followed);
    assert!(!live::state(key).playing);
    assert_eq!(live::state(key).page, None);
}
