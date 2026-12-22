use super::*;
use crate::database::Database;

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
    assert!(folder.reach == Reach::Reachable);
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
    folders::confirm(&mut lib.db, &lib.store, &[(folder, "c64".into())]).unwrap();
    assert!(lib.read().folders.is_empty());
}

#[test]
fn a_long_list_is_capped_and_the_rest_counted() {
    let mut lib = Lib::new();
    for n in 0..(MAX_FOLDERS + 5) {
        lib.game(&format!("F{n:03}/g.d64"), None);
    }
    let found = lib.read();
    assert_eq!(found.folders.len(), MAX_FOLDERS);
    assert_eq!(found.more_folders, 5);
    assert_eq!(found.total_games, MAX_FOLDERS + 5);
}
