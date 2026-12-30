//! Old records followed by the contents RomM read at their old place.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use crate::bounded_paths::PathGate;
use crate::library_cleanup::folders::{
    EverythingTotals, FolderList, Places, clean_up_everything, folder_cleanups, folder_list,
    undo_folder_cleanup,
};
use crate::{Config, Database, scan_and_persist};

struct Library {
    _dir: tempfile::TempDir,
    root: PathBuf,
    config: Config,
    db: Database,
}

const GAME: &str = "1111111111111111111111111111111111111111";
const OTHER: &str = "2222222222222222222222222222222222222222";

/// A library that listed `old/game.zip`, which has since gone.
fn library() -> Library {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for folder in ["old", "new", "stays"] {
        fs::create_dir_all(root.join("games").join(folder)).unwrap();
    }
    for number in 0..7 {
        fs::write(root.join(format!("games/stays/{number}.zip")), "stays").unwrap();
    }
    fs::write(root.join("games/old/game.zip"), "a game").unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![root.join("games")],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    scan_and_persist(&mut db, &config, "before").unwrap();
    Library {
        _dir: dir,
        root,
        config,
        db,
    }
}

impl Library {
    /// The file goes to `new/<name>`, for each name, with its date.
    fn moved_to(&self, names: &[&str]) {
        let old = self.root.join("games/old/game.zip");
        let date = fs::metadata(&old).unwrap().modified().unwrap();
        for name in names {
            let to = self.root.join("games/new").join(name);
            fs::copy(&old, &to).unwrap();
            let file = fs::File::options().write(true).open(&to).unwrap();
            file.set_modified(date).unwrap();
        }
        fs::remove_file(old).unwrap();
    }
    /// What an earlier RomM import read: `(path below games, SHA-1)`.
    fn romm_read(&self, checksums: &[(&str, &str)]) {
        let folder = self.root.join("identity/romm/earlier-checksums");
        fs::create_dir_all(&folder).unwrap();
        let kept: Vec<_> = checksums
            .iter()
            .map(|(path, sha1)| {
                serde_json::json!({
                    "path": self.root.join("games").join(path), "size_bytes": 6, "sha1": sha1
                })
            })
            .collect();
        fs::write(
            folder.join("import-1-0.json"),
            serde_json::json!({
                "format_version": 1, "imported_at_unix_seconds": 1, "checksums": kept
            })
            .to_string(),
        )
        .unwrap();
    }
    fn places(&self) -> Places {
        Places {
            library_roots: vec![self.root.join("games")],
            protected: Vec::new(),
            journal_dir: self
                .root
                .join(crate::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY),
        }
    }
    fn look(&mut self) -> (FolderList, EverythingTotals) {
        scan_and_persist(&mut self.db, &self.config, "again").unwrap();
        let cancel = AtomicBool::new(false);
        let list =
            folder_list(&self.db, &PathGate::new(), &self.places(), &cancel, &|_| {}).unwrap();
        let totals = list.everything(false, &BTreeSet::new());
        (list, totals)
    }
    fn records(&self) -> usize {
        self.db.load_archives().unwrap().len()
    }
}

#[test]
fn the_same_contents_under_another_name_are_reconnected_and_undo_restores() {
    let mut lib = library();
    lib.moved_to(&["renamed.zip"]);
    lib.romm_read(&[("old/game.zip", GAME), ("new/renamed.zip", GAME)]);
    let (list, totals) = lib.look();
    assert_eq!(totals.combine, 1, "{list:#?}");
    let (before, places, cancel) = (lib.records(), lib.places(), AtomicBool::new(false));
    let done = clean_up_everything(
        &mut lib.db,
        &PathGate::new(),
        &places,
        &list,
        &BTreeSet::new(),
        false,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!((done.combined, done.stopped), (1, None));
    assert_eq!(lib.records(), before - 1);
    let runs = folder_cleanups(lib.db.path());
    undo_folder_cleanup(&mut lib.db, &places, &runs[0].receipt, &cancel).unwrap();
    assert_eq!(lib.records(), before);
}

#[test]
fn without_equal_checksums_at_both_places_nothing_is_reconnected() {
    for read in [
        vec![("old/game.zip", GAME)],
        vec![("new/renamed.zip", GAME)],
        vec![("old/game.zip", GAME), ("new/renamed.zip", OTHER)],
        // Two different contents were read at the old place.
        vec![
            ("old/game.zip", GAME),
            ("old/game.zip", OTHER),
            ("new/renamed.zip", GAME),
        ],
    ] {
        let mut lib = library();
        lib.moved_to(&["renamed.zip"]);
        lib.romm_read(&read);
        assert_eq!(lib.look().1.combine, 0, "{read:?}");
    }
}

#[test]
fn among_identical_files_none_is_taken_for_the_moved_one() {
    let read = |name: &str| {
        let mut lib = library();
        lib.moved_to(&["one.zip", name]);
        let place = format!("new/{name}");
        lib.romm_read(&[
            ("old/game.zip", GAME),
            ("new/one.zip", GAME),
            (&place, GAME),
        ]);
        let totals = lib.look().1;
        (totals.combine, totals.copies)
    };
    assert_eq!(read("two.zip"), (0, 1), "either could be it");
    assert_eq!(read("game.zip"), (0, 1), "nor does the same name say so");
}

/// A copy kept in another collection has a date of its own.
#[test]
fn a_copy_with_another_name_and_date_keeps_a_match_from_being_a_move() {
    for copy_read in [GAME, OTHER] {
        let mut lib = library();
        lib.moved_to(&["game.zip", "another.zip"]);
        let another = lib.root.join("games/new/another.zip");
        let file = fs::File::options().write(true).open(another).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
            .unwrap();
        lib.romm_read(&[
            ("old/game.zip", GAME),
            ("new/game.zip", GAME),
            ("new/another.zip", copy_read),
        ]);
        let (list, totals) = lib.look();
        let copies = usize::from(copy_read == GAME);
        assert_eq!(
            (totals.combine, totals.proofs.romm, totals.copies),
            (1 - copies, 1 - copies, copies)
        );
        let offered: usize = list.empty_records.groups.iter().map(|g| g.count()).sum();
        assert_eq!(offered, 0, "its record stays too");
    }
}

#[test]
fn a_file_of_the_same_contents_and_another_date_is_not_followed() {
    let mut lib = library();
    lib.moved_to(&["renamed.zip"]);
    let now = lib.root.join("games/new/renamed.zip");
    let file = fs::File::options().write(true).open(now).unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
        .unwrap();
    lib.romm_read(&[("old/game.zip", GAME), ("new/renamed.zip", GAME)]);
    assert_eq!(lib.look().1.combine, 0);
}

/// The file is not at its old place, but nobody recorded which drive that was:
/// it may be on another one, so the same contents show no move.
#[test]
fn without_a_recorded_drive_the_same_contents_are_no_move() {
    let mut lib = library();
    lib.moved_to(&["renamed.zip"]);
    lib.romm_read(&[("old/game.zip", GAME), ("new/renamed.zip", GAME)]);
    assert_eq!(lib.look().1.combine, 1);
    lib.db
        .connection_for_tests()
        .execute("DELETE FROM source_scan_bindings", [])
        .unwrap();
    let cancel = AtomicBool::new(false);
    let list = folder_list(&lib.db, &PathGate::new(), &lib.places(), &cancel, &|_| {}).unwrap();
    assert_eq!(list.everything(false, &BTreeSet::new()).combine, 0);
}
