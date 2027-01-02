use super::*;
use crate::database::Database;

fn d64() -> &'static str {
    systems_using("d64")[0]
}

fn adf() -> &'static str {
    systems_using("adf")[0]
}

struct Lib {
    _temp: tempfile::TempDir,
    root: PathBuf,
    db: Database,
    store: PathBuf,
}

impl Lib {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(&root).unwrap();
        let db_path = temp.path().join("lib.sqlite3");
        let mut db = Database::open_or_create(&db_path).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let store = folders::store_path(&db_path);
        Lib {
            _temp: temp,
            root,
            db,
            store,
        }
    }

    fn game(&mut self, relative: &str, system: Option<(&str, &str)>) {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, relative.as_bytes()).unwrap();
        let id = self.record(relative);
        if let Some((platform, source)) = system {
            self.db.assign_platform(id, Some(platform), source).unwrap();
        }
    }

    /// Lists the file that is there, as a scan would.
    fn record(&mut self, relative: &str) -> i64 {
        let path = self.root.join(relative);
        let folder = self.db.list_source_folders().unwrap()[0].id;
        let archive = crate::Archive::from_path_in_root(&path, &self.root).unwrap();
        self.db
            .upsert_archive(folder, &self.root, &archive)
            .unwrap()
            .archive_id
    }

    /// Where choices are saved by content, beside the library.
    fn store_for_choices(&self) -> PathBuf {
        crate::manual_platform_choices::store_path(&self.store.with_file_name("lib.sqlite3"))
    }

    fn read(&self) -> Unsystemed {
        unsystemed_folders(
            &self.db,
            &self.store,
            &crate::source_availability::SourceProber::live(),
        )
        .unwrap()
    }
}

#[test]
fn a_folder_of_disks_with_no_system_gets_a_row_and_is_called_mixed() {
    let mut lib = Lib::new();
    lib.game("Disks/Disk Dash.d64", None);
    lib.game("Disks/Amiga Ants.adf", None);
    lib.game("Disks/Tape Tales.dsk", None);
    let found = lib.read();
    assert_eq!(found.folders.len(), 1);
    let folder = &found.folders[0];
    assert_eq!(folder.games, 3);
    assert_eq!(folder.kinds.len(), 3);
    assert!(folder.mixed(), "d64, adf and dsk share no single system");
    assert!(folder.reach == Some(Reach::Reachable));
    assert_eq!(found.total_games, 3);
}

#[test]
fn a_folder_of_one_kind_can_be_one_system() {
    let mut lib = Lib::new();
    lib.game("Tapes/a.d64", None);
    lib.game("Tapes/b.d64", None);
    let folder = &lib.read().folders[0];
    assert!(!folder.mixed());
    assert!(!folder.together.is_empty());
    assert!(folder.together.iter().any(|id| id.contains("64")));
}

#[test]
fn games_that_already_have_a_system_from_evidence_are_not_listed() {
    let mut lib = Lib::new();
    lib.game("NES/a.nes", Some(("nes", "folder_alias")));
    lib.game("Roms/b.nes", Some(("nes", "header")));
    assert!(lib.read().folders.is_empty());
}

#[test]
fn a_system_that_was_only_guessed_from_the_path_is_offered_with_that_system_first() {
    let mut lib = Lib::new();
    let nes = systems_using("nes")[0];
    lib.game("Saves/x.nes", Some((nes, GUESS_SOURCE)));
    lib.game("Saves/y.nes", Some((nes, GUESS_SOURCE)));
    let found = lib.read();
    assert_eq!(found.folders.len(), 1);
    assert_eq!(found.folders[0].guessed, 2);
    assert_eq!(found.folders[0].suggested.as_deref(), Some(nes));
}

#[test]
fn a_folder_the_person_already_confirmed_is_not_asked_about_again() {
    let mut lib = Lib::new();
    lib.game("Disks/a.d64", None);
    let folder = lib.root.join("Disks");
    folders::confirm(&mut lib.db, &lib.store, &[(folder, d64().into())]).unwrap();
    assert!(lib.read().folders.is_empty());
}

#[test]
fn every_folder_is_listed_however_many_there_are() {
    let mut lib = Lib::new();
    for n in 0..65 {
        lib.game(&format!("F{n:03}/g.d64"), None);
    }
    let found = lib.read();
    assert_eq!(found.folders.len(), 65);
    assert_eq!(found.total_games, 65);
}

fn id_of(lib: &Lib, relative: &str) -> i64 {
    lib.db
        .find_archive_id_by_absolute_path(&lib.root.join(relative))
        .unwrap()
        .unwrap()
}

#[test]
fn what_the_row_says_is_what_confirming_changes_including_subfolders() {
    let mut lib = Lib::new();
    lib.game("Disks/a.d64", None);
    lib.game("Disks/b.d64", None);
    lib.game("Disks/More/c.d64", None);
    lib.game("Disks/More/d.d64", Some((d64(), GUESS_SOURCE)));
    lib.game("Disks/More/e.d64", Some(("nes", "header_identity")));
    let folder = lib.root.join("Disks");
    let effect = confirm_effect(&lib.db, &lib.store, &folder, d64()).unwrap();
    assert_eq!(effect.here, 2);
    assert_eq!(effect.in_subfolders, 2);
    assert_eq!(effect.guessed, 1);
    assert_eq!(effect.kept, 1);
    folders::confirm(&mut lib.db, &lib.store, &[(folder, d64().into())]).unwrap();
    let changed = lib
        .db
        .all_folder_games()
        .unwrap()
        .iter()
        .filter(|game| {
            game.current
                .as_ref()
                .is_some_and(|(_, source)| source == crate::database::CONFIRMED_FOLDER_SOURCE)
        })
        .count();
    assert_eq!(changed, effect.changed(), "shown = changed");
}

#[test]
fn a_game_identified_since_the_list_was_drawn_is_left_alone_and_counted() {
    let mut lib = Lib::new();
    lib.game("Disks/a.d64", None);
    lib.game("Disks/b.d64", None);
    let a = id_of(&lib, "Disks/a.d64");
    lib.db
        .assign_platform(a, Some("nes"), "header_identity")
        .unwrap();
    let paths = vec![lib.root.join("Disks/a.d64"), lib.root.join("Disks/b.d64")];
    let done = choose_system(&mut lib.db, &lib.store, &paths, d64()).unwrap();
    assert_eq!((done.set, done.skipped), (1, 1));
    let rows = lib.db.manual_choice_rows().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].path.ends_with("b.d64"));
}

#[test]
fn two_choices_are_listed_apart_and_each_is_undone_alone_after_a_reload() {
    let mut lib = Lib::new();
    for name in ["a.d64", "b.d64", "c.adf", "d.adf", "own.d64"] {
        lib.game(&format!("Disks/{name}"), None);
    }
    // One game set by hand first, in its own moment.
    let own = id_of(&lib, "Disks/own.d64");
    lib.db
        .set_manual_platform_for_archives(&[own], d64())
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let path = |name: &str| lib.root.join("Disks").join(name);
    choose_system(
        &mut lib.db,
        &lib.store,
        &[path("a.d64"), path("b.d64")],
        d64(),
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    choose_system(
        &mut lib.db,
        &lib.store,
        &[path("c.adf"), path("d.adf")],
        adf(),
    )
    .unwrap();

    // A reload: a fresh connection to the same file.
    let db_path = lib.store.with_file_name("lib.sqlite3");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let batches = choice_batches(&db).unwrap();
    assert_eq!(batches.len(), 3, "the hand choice and two batches");
    let amiga = batches
        .iter()
        .find(|batch| batch.platform == adf())
        .unwrap();
    assert_eq!(amiga.archive_ids.len(), 2);
    assert_eq!(
        undo_choice(&mut db, &lib.store, &amiga.archive_ids, &amiga.assigned_at)
            .unwrap()
            .taken,
        2
    );

    let db = Database::open_or_create(&db_path).unwrap();
    let left = choice_batches(&db).unwrap();
    assert_eq!(left.len(), 2, "the other batch and the hand choice stay");
    assert!(left.iter().all(|batch| batch.platform == d64()));
    let mut db = db;
    let c64 = left
        .iter()
        .find(|batch| batch.archive_ids.len() == 2)
        .unwrap();
    undo_choice(&mut db, &lib.store, &c64.archive_ids, &c64.assigned_at).unwrap();
    let rows = db.manual_choice_rows().unwrap();
    assert_eq!(rows.len(), 1, "the game set by hand is never taken back");
    assert!(rows[0].path.ends_with("own.d64"));
}

#[test]
fn a_choice_saved_by_content_does_not_come_back_at_the_next_scan_after_undo() {
    let mut lib = Lib::new();
    lib.game("Disks/a.d64", None);
    let path = lib.root.join("Disks/a.d64");
    let id = id_of(&lib, "Disks/a.d64");
    // Chosen in the game's own panel: the library and the saved record.
    lib.db
        .set_manual_platform_for_archives(&[id], d64())
        .unwrap();
    crate::manual_platform_choices::remember(&lib.store_for_choices(), &path, d64()).unwrap();
    let batch = choice_batches(&lib.db).unwrap().remove(0);
    let store = lib.store_for_choices();
    undo_choice(&mut lib.db, &store, &batch.archive_ids, &batch.assigned_at).unwrap();
    // The scan that follows restores saved choices: nothing comes back.
    assert_eq!(
        crate::manual_platform_choices::restore(&mut lib.db, &store).unwrap(),
        0
    );
    assert!(lib.db.manual_choice_rows().unwrap().is_empty());
}

impl Lib {
    /// A record of `relative` that came from the game folder `source`.
    fn record_from(&mut self, source: &Path, relative: &str) -> i64 {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, relative.as_bytes()).unwrap();
        let folder = self
            .db
            .list_source_folders()
            .unwrap()
            .into_iter()
            .find(|folder| folder.path == source)
            .unwrap()
            .id;
        let archive = crate::Archive::from_path_in_root(&path, source).unwrap();
        self.db
            .upsert_archive(folder, source, &archive)
            .unwrap()
            .archive_id
    }

    /// One folder with a game of the folder in use, and of a removed game
    /// folder one game whose file is still there and one old record.
    fn with_a_removed_game_folder() -> (Self, PathBuf) {
        let mut lib = Lib::new();
        let (root, disks) = (lib.root.clone(), lib.root.join("Disks"));
        std::fs::create_dir_all(&disks).unwrap();
        lib.db
            .register_source_folders(&[root.clone(), disks.clone()])
            .unwrap();
        lib.record_from(&root, "Disks/a.d64");
        lib.record_from(&disks, "Disks/still-there.d64");
        lib.record_from(&disks, "Disks/gone.d64");
        std::fs::remove_file(disks.join("gone.d64")).unwrap();
        lib.db.register_source_folders(&[root]).unwrap();
        (lib, disks)
    }
}

#[test]
fn a_folder_with_games_and_an_old_record_shows_the_same_numbers_everywhere() {
    let (mut lib, disks) = Lib::with_a_removed_game_folder();
    let found = lib.read();
    assert_eq!((found.folders.len(), found.total_games), (1, 2));
    assert_eq!(found.folders[0].games, 2, "the card");
    let paths = &found.folders[0].kinds[0].paths;
    assert!(!paths.contains(&disks.join("gone.d64")));
    let effect = confirm_effect(&lib.db, &lib.store, &disks, d64()).unwrap();
    assert_eq!(effect.changed(), 2, "the sentence says what the card says");
    assert_eq!(effect.old_records, 1, "and names the old record apart");
    let applied =
        folders::confirm(&mut lib.db, &lib.store, &[(disks.clone(), d64().into())]).unwrap();
    assert_eq!(applied.confirmed, effect.changed() + effect.old_records);
    // Undo takes all of it back, the old record too.
    assert_eq!(
        folders::undo(&mut lib.db, &lib.store, &[disks]).unwrap(),
        applied.confirmed
    );
    assert_eq!(lib.read().total_games, 2);
}

/// The rule for old records is asked with the short list of the library. It
/// must answer as it does with the whole one.
#[test]
fn the_short_list_of_the_library_gives_the_same_old_records() {
    let (lib, _) = Lib::with_a_removed_game_folder();
    let short = lib.db.load_archives_without_reports().unwrap();
    let whole = lib.db.load_archives().unwrap();
    assert_eq!(short.len(), whole.len());
    let old = |rows: &[_]| crate::dat::reaudit::old_location_rows(&lib.db, &lib.store, rows);
    assert_eq!(old(&short).unwrap(), old(&whole).unwrap());
    assert_eq!(old(&short).unwrap().len(), 1);
}

#[test]
fn a_removed_game_folder_added_again_has_its_games_listed_again() {
    let (mut lib, disks) = Lib::with_a_removed_game_folder();
    assert_eq!(lib.read().total_games, 2);
    let both = [lib.root.clone(), disks.clone()];
    lib.db.register_source_folders(&both).unwrap();
    assert_eq!(lib.read().total_games, 3);
    let effect = confirm_effect(&lib.db, &lib.store, &disks, d64()).unwrap();
    assert_eq!((effect.changed(), effect.old_records), (3, 0));
}

#[test]
fn a_choice_for_some_games_leaves_an_old_record_at_the_same_place_alone() {
    let (mut lib, disks) = Lib::with_a_removed_game_folder();
    let root = lib.root.clone();
    // The game folder in use knows the same place, on a drive that is away.
    let now = lib.record_from(&root, "Disks/gone.d64");
    std::fs::remove_file(disks.join("gone.d64")).unwrap();
    let found = lib.read();
    assert_eq!(found.total_games, 3);
    let paths = vec![disks.join("gone.d64")];
    let done = choose_system(&mut lib.db, &lib.store, &paths, d64()).unwrap();
    assert_eq!((done.set, done.skipped), (1, 0));
    let chosen = lib.db.manual_choice_rows().unwrap();
    assert_eq!(chosen.len(), 1);
    assert_eq!(chosen[0].archive_id, now);
}

#[test]
fn disks_that_name_two_systems_are_asked_about_with_both_and_nothing_is_set() {
    let mut lib = Lib::new();
    let ipf = crate::ipf_info::tests::ipf_naming;
    for (name, platforms) in [("ipf/Two.ipf", [1, 2]), ("ipf/Also.ipf", [1, 2])] {
        let path = lib.root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, ipf(&platforms)).unwrap();
        lib.record(name);
    }
    let found = lib.read();
    let [folder] = &found.folders[..] else {
        panic!("{found:?}")
    };
    let says = folder.disks_say.as_ref().expect("the disks say it");
    assert_eq!(says.systems, ["Amiga", "AtariST"]);
    assert_eq!((says.read, says.said), (2, 2));
    assert!(says.systems.iter().all(|id| folder.together.contains(id)));
    assert_eq!(folder.suggested, None, "two systems: no guess");
}

impl Lib {
    fn file(&mut self, relative: &str, bytes: &[u8]) {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        self.record(relative);
    }
}

/// The owner's case: a folder of `.wbfs` files whose name says nothing.
#[test]
fn a_folder_of_wbfs_files_is_recommended_for_the_wii_and_nothing_is_set() {
    let mut lib = Lib::new();
    lib.file("New stuff/One.wbfs", b"WBFS one");
    lib.file("New stuff/Two.wbfs", b"WBFS two");
    lib.file("New stuff/Three.iso", b"no header");
    let found = lib.read();
    let folder = &found.folders[0];
    let says = folder.format_says.as_ref().expect("the format says it");
    assert_eq!(says.system, "Wii");
    assert_eq!(says.formats, [".wbfs"]);
    assert_eq!((says.games, says.checked), (2, 2));
    assert!(folder.together.contains(&"Wii"));
    assert_eq!(found.total_games, 3, "nothing is set by listing");
}

#[test]
fn a_format_recommends_nothing_when_anything_speaks_against_it() {
    type Files = &'static [(&'static str, &'static [u8])];
    let cases: [(&str, Files); 5] = [
        (
            "one file is not what its ending says",
            &[("a.wbfs", b"WBFS"), ("b.wbfs", b"RIFF")],
        ),
        ("a shared format", &[("a.rvz", b"RVZ\x01")]),
        (
            "mostly a shared format",
            &[("a.wbfs", b"WBFS"), ("b.iso", b"x"), ("c.iso", b"x")],
        ),
        (
            "formats of two systems",
            &[("a.wbfs", b"WBFS"), ("b.nds", b"x")],
        ),
        (
            "a kind the system does not use",
            &[("a.wbfs", b"WBFS"), ("b.wbfs", b"WBFS"), ("c.d64", b"x")],
        ),
    ];
    for (name, files) in cases {
        let mut lib = Lib::new();
        for (file, bytes) in files {
            lib.file(&format!("New stuff/{file}"), bytes);
        }
        assert_eq!(lib.read().folders[0].format_says, None, "{name}");
    }
}

/// Seen in a window: two `.wbfs` files beside a DS game were recommended for
/// the Wii. One answer covers everything in the folder and below it.
#[test]
fn a_recommendation_never_covers_a_game_of_another_system() {
    let recommended = |others: &[(&str, Option<(&str, &str)>)]| {
        let mut lib = Lib::new();
        lib.file("Mixed bag/a.wbfs", b"WBFS a");
        lib.file("Mixed bag/b.wbfs", b"WBFS b");
        for (file, system) in others {
            lib.game(file, *system);
        }
        let folder = lib.root.join("Mixed bag");
        let found = lib.read();
        let row = found.folders.iter().find(|row| row.folder == folder);
        let row = row.expect("still asked about");
        assert!(row.together.contains(&"Wii"), "still a choice");
        row.format_says.as_ref().map(|says| says.system)
    };
    assert_eq!(recommended(&[]), Some("Wii"));
    let ds = Some(("Nintendo DS", "registry_detector"));
    let wii = Some(("Wii", "header_identity"));
    assert_eq!(recommended(&[("Mixed bag/c.nds", ds)]), None);
    assert_eq!(recommended(&[("Mixed bag/DS/c.nds", ds)]), None);
    assert_eq!(recommended(&[("Mixed bag/Other/c.iso", None)]), None);
    assert_eq!(recommended(&[("Mixed bag/Other/c.iso", wii)]), Some("Wii"));
    assert_eq!(recommended(&[("Beside/c.nds", ds)]), Some("Wii"));
}

/// One folder per game, as Wii collections are usually kept: asked once, and
/// the one answer covers a game folder added later.
#[test]
fn a_folder_per_game_is_asked_about_once_for_all_of_them() {
    let mut lib = Lib::new();
    lib.file("New stuff/Game A/a.wbfs", b"WBFS a");
    lib.file("New stuff/Game B/b.wbfs", b"WBFS b");
    lib.file("New stuff/Game C/c.wbfs", b"WBFS c");
    lib.file("New stuff/Game C/c2.wbfs", b"WBFS c2");
    lib.file("New stuff/Game C/c.iso", b"no header");
    // Already known to be for the Wii: not counted, and not in the way.
    lib.game("New stuff/Game D/d.iso", Some(("Wii", "header_identity")));
    // Another system's folder beside it stays its own matter.
    lib.game("Snes/x.sfc", Some(("SNES", "header_identity")));
    let found = lib.read();
    let [row] = &found.folders[..] else {
        panic!("one question: {:?}", found.folders);
    };
    assert_eq!(row.folder, lib.root.join("New stuff"));
    assert!(row.asks_about(&lib.root.join("New stuff/Game B")));
    assert!(!row.asks_about(&lib.root.join("New stuff/Game D")));
    assert_eq!((row.games, found.total_games), (5, 5));
    let says = row.format_says.as_ref().unwrap();
    assert_eq!((says.system, says.folders, says.checked), ("Wii", 3, 4));
    let chosen = vec![(row.folder.clone(), says.system.to_string())];
    let effect = confirm_effect(&lib.db, &lib.store, &row.folder, "Wii").unwrap();
    assert_eq!(effect.changed(), 5);
    folders::confirm(&mut lib.db, &lib.store, &chosen).unwrap();
    lib.db = Database::open_or_create(lib.store.with_file_name("lib.sqlite3")).unwrap();
    assert!(lib.read().folders.is_empty());
    lib.file("New stuff/Game E/e.wbfs", b"WBFS e");
    assert!(lib.read().folders.is_empty(), "covered by the same answer");
}

#[test]
fn game_folders_are_asked_about_apart_when_anything_below_speaks_against_it() {
    let asked = |others: &[(&str, Option<(&str, &str)>)]| {
        let mut lib = Lib::new();
        lib.file("New stuff/Game A/a.wbfs", b"WBFS a");
        lib.file("New stuff/Game B/b.wbfs", b"WBFS b");
        for (file, system) in others {
            lib.game(file, *system);
        }
        lib.read()
            .folders
            .iter()
            .filter(|row| row.format_says.is_some())
            .map(|row| {
                let below = row.folder.strip_prefix(&lib.root).unwrap();
                below.to_string_lossy().into_owned()
            })
            .collect::<Vec<_>>()
    };
    let apart = ["New stuff/Game A", "New stuff/Game B"];
    assert_eq!(asked(&[]), ["New stuff"]);
    // A game of another system, one nothing is known about, and an archive.
    let snes = Some(("SNES", "header_identity"));
    assert_eq!(asked(&[("New stuff/Other/x.sfc", snes)]), apart);
    assert_eq!(asked(&[("New stuff/Other/x.iso", None)]), apart);
    assert_eq!(asked(&[("New stuff/Other/x.zip", None)]), apart);
}

/// The folder a scan starts from can get other systems later.
#[test]
fn the_scanned_folder_is_asked_about_only_when_it_holds_games_and_not_systems() {
    let rows = |files: [&str; 2]| {
        let mut lib = Lib::new();
        for file in files {
            lib.file(file, b"WBFS");
        }
        let root = lib.root.clone();
        let rows = lib.read().folders;
        (rows.len(), rows[0].folder == root)
    };
    assert_eq!(rows(["Game A/a.wbfs", "Game B/b.wbfs"]), (1, true));
    assert_eq!(rows(["Wii Europe/a.wbfs", "Wii USA/b.wbfs"]), (2, false));
}

/// Accepted once, it is a confirmed folder: after a restart the folder, and
/// a game added to it later, are not asked about again.
#[test]
fn an_accepted_recommendation_is_not_asked_again_after_a_restart() {
    let mut lib = Lib::new();
    lib.file("New stuff/One.wbfs", b"WBFS one");
    let before = lib.read();
    let system = before.folders[0].format_says.as_ref().unwrap().system;
    // Not accepted yet: a restart offers the same again.
    assert_eq!(lib.read(), before);
    let chosen = vec![(before.folders[0].folder.clone(), system.to_string())];
    folders::confirm(&mut lib.db, &lib.store, &chosen).unwrap();
    lib.db = Database::open_or_create(lib.store.with_file_name("lib.sqlite3")).unwrap();
    assert!(lib.read().folders.is_empty());
    lib.file("New stuff/Two.wbfs", b"WBFS two");
    assert!(lib.read().folders.is_empty(), "covered by the same answer");
}
