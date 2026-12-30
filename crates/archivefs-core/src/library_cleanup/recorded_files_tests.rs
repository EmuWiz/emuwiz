//! Old records followed to their file by what the rename journals recorded.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::bounded_paths::PathGate;
use crate::dat::rename_apply::LEGACY_RENAME_TRANSACTIONS_DIRECTORY;
use crate::dat::rename_apply::journal::write_journal;
use crate::library_cleanup::folders::{
    EverythingTotals, FolderList, Places, clean_up_everything, folder_cleanups, folder_list,
    undo_folder_cleanup,
};
use crate::{Config, Database, scan_and_persist};

struct Library {
    _dir: tempfile::TempDir,
    games: PathBuf,
    config: Config,
    db: Database,
    places: Places,
}

/// One game EmuWiz renamed before seals existed (`pacman.zip` to
/// `Pac-Man.zip`, its journal in the older folder), listed under its new
/// name, and games that stay.
fn library() -> Library {
    library_scanned(false)
}

/// [`library`]; `before` the rename too, so the old name is listed as well.
fn library_scanned(before: bool) -> Library {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    for folder in ["first", "second", "stays"] {
        fs::create_dir_all(games.join(folder)).unwrap();
    }
    for number in 0..7 {
        fs::write(games.join(format!("stays/{number}.zip")), "stays").unwrap();
    }
    let (from, to) = (
        games.join("first/pacman.zip"),
        games.join("first/Pac-Man.zip"),
    );
    fs::write(&from, "a game").unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![games.clone()],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    if before {
        scan_and_persist(&mut db, &config, "before").unwrap();
    }
    let meta = fs::metadata(&from).unwrap();
    fs::rename(&from, &to).unwrap();
    let journal = serde_json::from_value(serde_json::json!({
        "transaction_id": "1-0", "plan_generation": 0, "created_at_unix": 1,
        "source_scan_root": games.join("first"), "state": "applied",
        "entries": [{
            "source_path": from, "destination_path": to,
            "original_basename": "pacman.zip", "proposed_basename": "Pac-Man.zip",
            "identity": {
                "size_bytes": meta.size(), "modified_unix": meta.mtime(),
                "kind": "regular_file", "ino": meta.ino(), "dev": meta.dev()
            },
            "state": "applied"
        }]
    }))
    .unwrap();
    write_journal(&root.join(LEGACY_RENAME_TRANSACTIONS_DIRECTORY), &journal).unwrap();
    scan_and_persist(&mut db, &config, "first").unwrap();
    let places = Places {
        library_roots: vec![games.clone()],
        protected: Vec::new(),
        journal_dir: root.join(crate::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY),
    };
    Library {
        _dir: dir,
        games,
        config,
        db,
        places,
    }
}

impl Library {
    fn look(&mut self) -> (FolderList, EverythingTotals) {
        scan_and_persist(&mut self.db, &self.config, "again").unwrap();
        let cancel = AtomicBool::new(false);
        let list = folder_list(&self.db, &PathGate::new(), &self.places, &cancel, &|_| {}).unwrap();
        let totals = list.everything(false, &BTreeSet::new());
        (list, totals)
    }
    fn paths(&self) -> Vec<String> {
        let connection = self.db.connection_for_tests();
        let mut statement = connection
            .prepare("SELECT CAST(relative_path AS TEXT) FROM archives ORDER BY 1")
            .unwrap();
        statement
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|path: &String| !path.starts_with("stays"))
            .collect()
    }
}

/// A copy of `from` with its date, so only the file itself is another one.
fn copy_with_its_date(from: &Path, to: &Path) {
    fs::copy(from, to).unwrap();
    let date = fs::metadata(from).unwrap().modified().unwrap();
    let copy = fs::File::options().write(true).open(to).unwrap();
    copy.set_modified(date).unwrap();
}

#[test]
fn a_game_moved_by_hand_after_emuwiz_renamed_it_is_followed_and_undo_restores() {
    let mut lib = library();
    let now = lib.games.join("second/Another name.zip");
    fs::rename(lib.games.join("first/Pac-Man.zip"), &now).unwrap();
    let (list, totals) = lib.look();
    assert_eq!((totals.combine, totals.retire), (1, 0), "{list:#?}");
    assert_eq!(totals.kept.total(), 0);
    let before = lib.paths();
    assert_eq!(before.len(), 2);

    let (gate, cancel) = (PathGate::new(), AtomicBool::new(false));
    let done = clean_up_everything(
        &mut lib.db,
        &gate,
        &lib.places,
        &list,
        &BTreeSet::new(),
        false,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!((done.combined, done.stopped), (1, None));
    assert_eq!(lib.paths(), ["second/Another name.zip"]);
    assert_eq!(fs::read_to_string(&now).unwrap(), "a game");

    let runs = folder_cleanups(lib.db.path());
    undo_folder_cleanup(&mut lib.db, &lib.places, &runs[0].receipt, &cancel).unwrap();
    assert_eq!(lib.paths(), before);
}

#[test]
fn another_file_of_the_same_size_and_date_is_not_the_recorded_one() {
    let mut lib = library();
    let was = lib.games.join("first/Pac-Man.zip");
    copy_with_its_date(&was, &lib.games.join("second/Another name.zip"));
    fs::remove_file(&was).unwrap();
    let (list, totals) = lib.look();
    assert_eq!(totals.combine, 0, "{list:#?}");
}

#[test]
fn a_file_with_two_names_proves_neither() {
    let mut lib = library();
    let was = lib.games.join("first/Pac-Man.zip");
    fs::hard_link(&was, lib.games.join("second/one.zip")).unwrap();
    fs::rename(&was, lib.games.join("second/two.zip")).unwrap();
    let (list, totals) = lib.look();
    assert_eq!(totals.combine, 0, "{list:#?}");
}

#[test]
fn a_copy_listed_beside_the_old_file_is_not_a_move() {
    let mut lib = library();
    let was = lib.games.join("first/Pac-Man.zip");
    let beside = lib.games.join("second/Pac-Man.zip");
    copy_with_its_date(&was, &beside);
    lib.look();
    // The recorded file itself takes the place of the copy.
    fs::rename(&was, &beside).unwrap();
    let (list, totals) = lib.look();
    assert_eq!(totals.combine, 0, "{list:#?}");
    assert_eq!((totals.kept.was_a_copy, totals.kept.total()), (1, 1));
}

/// The library listed the old name; the journal of the older folder says
/// where EmuWiz moved it.
#[test]
fn a_rename_recorded_before_seals_existed_is_still_followed() {
    let mut lib = library_scanned(true);
    let (old, now) = (
        lib.games.join("first/pacman.zip"),
        lib.games.join("first/Pac-Man.zip"),
    );
    let renames = crate::catalogue_supersession::rename_history(lib.db.path());
    assert_eq!(renames, [(old, now)]);
    let (list, totals) = lib.look();
    assert_eq!(totals.combine, 1, "{list:#?}");
}

/// Another game of the same size took the old path after EmuWiz had moved
/// the first one away. Its record is that of a missing game of its own.
#[test]
fn another_game_later_at_a_renamed_path_is_never_taken_for_the_first() {
    let mut lib = library();
    let old = lib.games.join("first/pacman.zip");
    fs::write(&old, "b game").unwrap();
    fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
        .unwrap();
    lib.look();
    fs::remove_file(&old).unwrap();
    let renames = crate::catalogue_supersession::rename_history(lib.db.path());
    assert_eq!(renames, [(old, lib.games.join("first/Pac-Man.zip"))]);
    let (list, totals) = lib.look();
    assert_eq!(totals.combine, 0, "{list:#?}");
    assert_eq!(lib.paths().len(), 2);
}
