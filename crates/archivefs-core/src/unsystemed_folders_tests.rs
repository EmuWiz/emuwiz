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
        let folder = self.db.list_source_folders().unwrap()[0].id;
        let archive = crate::Archive::from_path_in_root(&path, &self.root).unwrap();
        let id = self
            .db
            .upsert_archive(folder, &self.root, &archive)
            .unwrap()
            .archive_id;
        if let Some((platform, source)) = system {
            self.db.assign_platform(id, Some(platform), source).unwrap();
        }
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
    let done = choose_system(&mut lib.db, &paths, d64()).unwrap();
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
    choose_system(&mut lib.db, &[path("a.d64"), path("b.d64")], d64()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    choose_system(&mut lib.db, &[path("c.adf"), path("d.adf")], adf()).unwrap();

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
