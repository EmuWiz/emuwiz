use std::fs;
use std::path::{Path, PathBuf};

use super::super::library_titles::title_receipts;
use super::*;
use crate::dat::rom_organisation::name_sources::{NameSource, RuleGame, preview_by_rule};
use crate::{Config, scan_and_persist};

fn doubt(name: &str, title: &str) -> Option<TitleDoubt> {
    let path = PathBuf::from(format!("/games/{name}"));
    let offer = InsideOffer {
        id: 1,
        path: &path,
        title,
    };
    inside_title_doubts(&[offer], &TitleFacts::default())
        .get(&1)
        .copied()
}

#[test]
fn a_title_that_agrees_with_the_file_name_is_used_and_a_different_one_is_not() {
    for (name, title) in [
        ("StuntTrackRacer_v1.0_1142.hdf", "Stunt Track Racer"),
        ("StuntTrackRacer2_v1.0.hdf", "Stunt Track Racer II"),
        ("StuntTrackRacerAGA_v1.0.hdf", "Stunt Track Racer"),
        (
            "StuntTrackRacerCD32_v1.hdf",
            "Stunt Track Racer CD\u{b3}\u{b2}",
        ),
        ("MadeUpsPool_v1.lha", "Made Up's Pool"),
        ("RacerOfTheHills_v1.hdf", "The Racer of the Hills"),
        ("Racer&Pilot_v1.hdf", "Racer and Pilot (2Mb chip)"),
        ("StuntRacer2_v1.hdf", "Stunt Racer 2: Son of Stunt"),
        ("PuzzleTitans_v1.hdf", "Somebody's: THE PUZZLE TITANS"),
        ("EmelynsSoccer_v1.hdf", "Emelyn's Socer"),
    ] {
        assert_eq!(doubt(name, title), None, "{name}: {title}");
    }
    for (name, title, why) in [
        (
            "StuntTrackRacer_v1.hdf",
            "Puzzle Titans",
            TitleDoubt::Differs,
        ),
        ("StuntRacer2_v1.hdf", "Stunt Racer 3", TitleDoubt::Numbers),
        ("StuntRacer2_v1.hdf", "Stunt Racer", TitleDoubt::Numbers),
        ("StuntRacerDemo_v1.hdf", "Stunt Racer", TitleDoubt::Demo),
        (
            "StuntRacer_v1.hdf",
            "S T U N T R A C E R",
            TitleDoubt::Written,
        ),
        (
            "StuntRacer_v1.hdf",
            "StuntRacer (DEBUG MODE)",
            TitleDoubt::Written,
        ),
        ("StuntRacer_v1.hdf", "", TitleDoubt::Differs),
    ] {
        assert_eq!(doubt(name, title), Some(why), "{name}: {title}");
    }
}

#[test]
fn lists_agree_on_a_title_when_only_a_release_number_differs() {
    let of = |names: &[&str]| {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        one_listed_title(&names).map(str::to_owned)
    };
    let title = Some("Stunt Racer (Europe)".to_owned());
    assert_eq!(of(&["Stunt Racer (Europe)"]), title);
    assert_eq!(of(&["Stunt Racer (Europe)", "Stunt Racer (Europe)"]), title);
    assert_eq!(
        of(&["0894 - Stunt Racer (Europe)", "Stunt Racer (Europe)"]),
        title
    );
    assert_eq!(of(&["Stunt Racer (Europe)", "Stunt Racer (USA)"]), None);
    assert_eq!(of(&["Stunt Racer", "Puzzle Titans"]), None);
    // A number that is the game's own, and two releases of one name.
    assert_eq!(of(&["1942 - The Game"]), Some("1942 - The Game".into()));
    assert_eq!(of(&["0001 - Stunt Racer", "0002 - Stunt Racer"]), None);
    assert_eq!(of(&[]), None);
}

/// An ordinary game gets its listed title. One that reads the same is left,
/// and one whose file name says more goes to review.
#[test]
fn a_file_name_that_says_more_than_the_list_is_not_replaced() {
    let of = |file: &str, name: &str| {
        let names = [name.to_owned()];
        match listed_title(file, &names) {
            Listed::Same => "same".to_owned(),
            Listed::Set(title) => format!("set {title}"),
            Listed::Review(_, why) => format!("{why:?}"),
        }
    };
    for (file, name) in [
        ("1_Racer (1992)(Maker)[cr Us]", "Racer (1992)(Maker)[cr Us]"),
        ("StntRcr", "Stunt Racer (1989)(Maker)"),
        (
            "Stunt Rcr (Disk 2 of 3)",
            "Stunt Racer (1989)(Disk 02 of 03)",
        ),
        ("Stunt Rcr (v1.1)", "Stunt Racer v1.1 (1989)(Maker)"),
        ("Stunt Rcr Rev 1 (JP)", "Stunt Racer (Japan) (Rev 1)"),
    ] {
        assert_eq!(of(file, name), format!("set {name}"), "{file}");
    }
    for (file, name) in [
        ("Stunt Racer (EU)", "Stunt Racer (Europe) (En,Fr)"),
        (
            "Stunt Racer (World) (v1.1)",
            "Stunt Racer v1.1 (2021)(Maker)",
        ),
        ("Stunt Racer (Disk 2)", "Stunt Racer"),
        ("Stunt - Racer [FD] [Set 1]", "Stunt Racer"),
        ("Stunt Racer (1990)(Maker)", "stuntrcr"),
        ("007 - Stunt Racer (EU)", "007 - Stunt Racer (Europe)"),
    ] {
        assert_eq!(of(file, name), "same", "{file}");
    }
    for (file, name) in [
        ("Stunt Rcr [T-En by Us]", "Stunt Racer (Japan)"),
        ("Stunt Rcr (v1.2)", "Stunt Racer (Japan)"),
        ("Stunt Rcr (Rev A)", "Stunt Racer (Japan) (Rev B)"),
        ("Stunt Rcr (Disk 2)", "Stunt Racer"),
        ("Stunt Rcr Side B", "Stunt Racer"),
        ("Stunt Rcr [h Us]", "Stunt Racer"),
        ("Stunt Racer - The Long Way Home", "Stunt Racer (Europe)"),
    ] {
        assert_eq!(of(file, name), "More", "{file}");
    }
}

#[test]
fn of_files_that_claim_one_title_only_the_one_named_so_keeps_it() {
    let paths = [
        "/g/StuntRacer_v1.hdf",
        "/g/StuntRacerExtraCircuits_v1.hdf",
        "/g/StuntRacerAGA_v2.hdf",
    ]
    .map(PathBuf::from);
    let offers: Vec<InsideOffer<'_>> = paths
        .iter()
        .zip(1..)
        .map(|(path, id)| InsideOffer {
            id,
            path,
            title: "Stunt Racer",
        })
        .collect();
    let doubts = inside_title_doubts(&offers, &TitleFacts::default());
    assert_eq!(doubts, HashMap::from([(2, TitleDoubt::Shared)]));
}

struct Fixture {
    root: tempfile::TempDir,
    database: Database,
    game: PathBuf,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("amiga");
    fs::create_dir(&source).unwrap();
    let game = source.join("StuntRacer_v1.lha");
    fs::write(&game, b"image").unwrap();
    let config = Config {
        source_folders: vec![source],
        mount_root: root.path().join("mount"),
        ratarmount_bin: "ratarmount".to_string(),
        master_rom_root: None,
        configured_source_roots: None,
    };
    let mut database = Database::open_or_create(root.path().join("library.sqlite3")).unwrap();
    scan_and_persist(&mut database, &config, "test").unwrap();
    Fixture {
        root,
        database,
        game,
    }
}

impl Fixture {
    fn receipts(&self) -> PathBuf {
        self.root.path().join("title-changes")
    }
    fn row(&self) -> (i64, String) {
        let archive = self.database.load_archives().unwrap().remove(0);
        (archive.id, archive.display_name)
    }
    fn set(&mut self) -> String {
        let request = TitleRequest {
            path: self.game.clone(),
            seen_title: self.row().1,
            new_title: "Stunt Racer".into(),
            origin: TitleOrigin::DetectedFromFile("the game's own file".into()),
        };
        let receipts = self.receipts();
        let done = self
            .database
            .apply_automatic_titles(&receipts, "Amiga", &[request])
            .unwrap();
        assert_eq!(done.changed, 1);
        done.receipt_id.unwrap()
    }
}

/// An earlier EmuWiz reads the receipt, undoes it, and writes it back without
/// what it does not know: the title is still undone here.
#[test]
fn an_undone_title_stays_undone_also_after_a_rename_and_an_older_version() {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct OlderReceipt {
        id: String,
        created_at_unix: u64,
        state: TitleState,
        changes: Vec<super::super::library_titles::TitleChange>,
    }
    let mut f = fixture();
    let id = f.set();
    let (game, title) = f.row();
    assert_eq!(title, "Stunt Racer");
    let facts = TitleFacts::beside(f.database.path());
    assert!(facts.any_automatic() && !facts.set_by_a_person(game));
    assert_eq!(facts.source_of(game, &title), Some("the game's own file"));
    assert!(!facts.was_undone(game, &f.game));
    assert!(
        super::super::library_titles::titles_set_by_the_person(f.database.path()).is_empty(),
        "nobody chose it"
    );

    let receipts = f.receipts();
    f.database.undo_title_changes(&receipts, &id).unwrap();
    assert_ne!(f.row().1, "Stunt Racer");
    let file = receipts.join(format!("{id}.json"));
    let older: OlderReceipt = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    fs::write(&file, serde_json::to_string(&older).unwrap()).unwrap();

    let facts = TitleFacts::beside(f.database.path());
    let renamed = Path::new("/elsewhere/Another Name.lha");
    let moved = Path::new("/elsewhere/StuntRacer_v1.lha");
    assert!(facts.was_undone(game, renamed), "renamed");
    assert!(facts.was_undone(game + 7, moved), "moved");
    assert!(!facts.is_automatic(game, "Stunt Racer"));
    assert!(!facts.any_automatic(), "the older version dropped the mark");
}

/// Cut off in the middle, a batch is there whole or not at all: the second
/// title cannot be written, so the first one is not there either, and no
/// change is listed. The next pass does all of it.
#[test]
fn a_batch_cut_off_in_the_middle_leaves_no_title_behind() {
    let mut f = fixture();
    let second = f.game.with_file_name("Second.lha");
    fs::write(&second, b"second").unwrap();
    let config = Config {
        source_folders: vec![f.game.parent().unwrap().to_path_buf()],
        mount_root: f.root.path().join("mount"),
        ratarmount_bin: "ratarmount".to_string(),
        master_rom_root: None,
        configured_source_roots: None,
    };
    scan_and_persist(&mut f.database, &config, "test").unwrap();
    let titles = |f: &Fixture| {
        let mut all: Vec<(PathBuf, String)> = (f.database.load_archives().unwrap().into_iter())
            .map(|archive| (archive.absolute_path, archive.display_name))
            .collect();
        all.sort();
        all
    };
    let before = titles(&f);
    assert_eq!(before.len(), 2);
    let requests: Vec<TitleRequest> = (before.iter().rev())
        .zip(["First Title", "Cut Off Here"])
        .map(|((path, seen), new)| TitleRequest {
            path: path.clone(),
            seen_title: seen.clone(),
            new_title: new.into(),
            origin: TitleOrigin::DetectedFromFile("the game's own file".into()),
        })
        .collect();
    f.database
        .connection
        .execute_batch(
            "CREATE TEMP TRIGGER cut BEFORE UPDATE OF display_name ON archives \
             WHEN NEW.display_name = 'Cut Off Here' \
             BEGIN SELECT RAISE(ABORT, 'cut off'); END;",
        )
        .unwrap();
    let receipts = f.receipts();
    let cut = (f.database).apply_automatic_titles(&receipts, "Amiga", &requests);
    assert!(cut.is_err());
    assert_eq!(titles(&f), before);
    assert!(title_receipts(&receipts).is_empty());

    f.database
        .connection
        .execute_batch("DROP TRIGGER cut")
        .unwrap();
    let done = (f.database)
        .apply_automatic_titles(&receipts, "Amiga", &requests)
        .unwrap();
    assert_eq!(done.changed, 2);
}

#[test]
fn a_person_s_title_an_answer_and_an_undone_title_are_never_replaced() {
    let game = |id| Untitled {
        id,
        path: format!("/g/game{id}.zip").into(),
        title: format!("game{id}"),
        system: "Arcade".into(),
    };
    let offer = |title: &str| {
        Some((
            title.to_owned(),
            TitleOrigin::SuggestedCatalogue("a list".into()),
        ))
    };
    let change = |id: i64, title: &str| super::super::library_titles::TitleChange {
        archive_id: id,
        path: format!("/g/game{id}.zip").into(),
        old_title: format!("game{id}"),
        old_search: String::new(),
        new_title: title.into(),
        origin: TitleOrigin::Manual,
    };
    let receipt = |at, state, changes| TitleReceipt {
        id: format!("r{at}"),
        created_at_unix: at,
        state,
        automatic: None,
        unfinished: false,
        changes,
    };
    // Newest first, as they are read.
    let facts = TitleFacts::of(vec![
        receipt(2, TitleState::Undone, vec![change(2, "Game Two")]),
        receipt(1, TitleState::Applied, vec![change(1, "Mine")]),
    ]);
    let mut sorted = Sorted::default();
    sorted.take(game(1), offer("Game One"), None, &facts, false);
    sorted.take(game(2), offer("Game Two"), None, &facts, false);
    sorted.take(game(3), offer("Game Three"), None, &facts, true);
    sorted.take(
        game(4),
        offer("Game Four"),
        Some(TitleDoubt::OtherSet),
        &facts,
        false,
    );
    sorted.take(game(5), None, None, &facts, false);
    sorted.take(game(6), offer("Game Six"), None, &facts, false);
    assert_eq!(sorted.own["Arcade"], 2);
    assert_eq!(sorted.none["Arcade"], 1);
    assert_eq!(
        sorted
            .for_review
            .keys()
            .map(|(_, why)| *why)
            .collect::<Vec<_>>(),
        [TitleDoubt::OtherSet, TitleDoubt::Undone]
    );
    assert_eq!(sorted.to_set(), 1);
    assert_eq!(sorted.set["Arcade"][0].new_title, "Game Six");
}

/// A template may use the library title: one EmuWiz set by itself never gets
/// into a file name that way; one the person chose does, as before.
#[test]
fn a_title_set_by_itself_never_becomes_a_file_name() {
    let mut f = fixture();
    f.set();
    let proposed = |f: &Fixture| {
        let game = RuleGame {
            path: f.game.clone(),
            title: f.row().1,
            platform: "Amiga".into(),
        };
        let rows = preview_by_rule(
            &f.database,
            &[game],
            &NameSource::Template("{title} x".into()),
            &HashMap::new(),
            &HashMap::new(),
            1,
            &Default::default(),
            false,
        );
        rows[0].proposed.as_ref().map(|name| name.stem.clone())
    };
    assert_eq!(proposed(&f).as_deref(), Some("StuntRacer_v1 x"));
    let chosen = TitleRequest {
        path: f.game.clone(),
        seen_title: "Stunt Racer".into(),
        new_title: "My Racer".into(),
        origin: TitleOrigin::Manual,
    };
    let receipts = f.receipts();
    f.database
        .apply_title_changes(&receipts, &[chosen])
        .unwrap();
    assert_eq!(proposed(&f).as_deref(), Some("My Racer x"));
}

/// A list that words the title another way does not bring an undone title
/// back, and neither does undoing a title somebody typed. Choosing one does.
#[test]
fn an_undone_title_does_not_return_in_other_words() {
    let mut f = fixture();
    let id = f.set();
    let receipts = f.receipts();
    f.database.undo_title_changes(&receipts, &id).unwrap();
    let held = |f: &Fixture, title: &str| {
        let (id, shown) = f.row();
        let mut sorted = Sorted::default();
        let game = Untitled {
            id,
            path: f.game.clone(),
            title: shown,
            system: "Amiga".into(),
        };
        let from = TitleOrigin::SuggestedCatalogue("a newer list".into());
        let facts = TitleFacts::beside(f.database.path());
        sorted.take(game, Some((title.into(), from)), None, &facts, false);
        assert_eq!(sorted.to_set(), 0);
        sorted.for_review.into_keys().next().map(|(_, why)| why)
    };
    assert_eq!(held(&f, "Stunt Racer (New)"), Some(TitleDoubt::Undone));

    let typed = TitleRequest {
        path: f.game.clone(),
        seen_title: f.row().1,
        new_title: "Mine".into(),
        origin: TitleOrigin::Manual,
    };
    let done = (f.database)
        .apply_title_changes(&receipts, &[typed])
        .unwrap();
    assert_eq!(
        held(&f, "Stunt Racer (New)"),
        None,
        "their own title stands"
    );
    let id = done.receipt_id.unwrap();
    f.database.undo_title_changes(&receipts, &id).unwrap();
    assert_eq!(held(&f, "Stunt Racer (New)"), Some(TitleDoubt::Undone));
}

/// What was undone is not known when a receipt cannot be read.
#[test]
fn a_receipt_that_cannot_be_read_holds_every_title_back() {
    let f = fixture();
    let receipts = f.receipts();
    fs::create_dir(&receipts).unwrap();
    assert!(!TitleFacts::read(&receipts).unread());
    fs::write(receipts.join("titles-1.json"), "{ cut off").unwrap();
    let facts = TitleFacts::read(&receipts);
    assert!(facts.unread());
    assert_eq!(facts.held_back(1, &f.game), Some(TitleDoubt::Unread));
    assert!(!TitleFacts::read(&f.root.path().join("none yet")).unread());
}

#[test]
fn the_same_question_is_noted_and_a_new_game_or_list_asks_again() {
    let root = tempfile::tempdir().unwrap();
    let receipts = root.path().join("title-changes");
    let key = asked_key([3, 1].into_iter(), "lists");
    assert!(!was_asked(&receipts, &key));
    note_asked(&receipts, &key);
    assert!(was_asked(
        &receipts,
        &asked_key([1, 3].into_iter(), "lists")
    ));
    assert!(!was_asked(&receipts, &asked_key([1].into_iter(), "lists")));
    assert!(!was_asked(&receipts, &asked_key([1, 3].into_iter(), "new")));
}
