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
        let mut list =
            folder_list(&self.db, &PathGate::new(), &self.places(), &cancel, &|_| {}).unwrap();
        // Nothing is combined by RomM's checksums unless the person chose it.
        let unasked = list.everything(false, &BTreeSet::new());
        assert_eq!(
            (unasked.combine, unasked.romm_waiting),
            (0, list.romm_moves())
        );
        list.use_romm = true;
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
    assert_eq!(list.romm_moves(), 0);
}

/// A file the person points to: counted first, kept only when asked, taken out
/// again, and never more than checksums.
#[test]
fn added_checksums_are_previewed_kept_and_taken_out_again() {
    use crate::library_cleanup::romm_import;
    let mut lib = library();
    lib.moved_to(&["renamed.zip"]);
    // Written where EmuWiz keeps its own, then moved to where a person has it.
    lib.romm_read(&[("old/game.zip", GAME), ("new/renamed.zip", GAME)]);
    let folder = lib.root.join("identity/romm/earlier-checksums");
    let file = lib.root.join("september.json");
    fs::rename(folder.join("import-1-0.json"), &file).unwrap();
    assert_eq!(lib.look().1.combine, 0);
    let (gate, cancel) = (PathGate::new(), AtomicBool::new(false));
    let shown = romm_import::preview(&lib.db, &gate, &file, &cancel, &|_| {}).unwrap();
    assert_eq!((shown.checksums, shown.resolves), (2, 1));
    assert_eq!(lib.look().1.combine, 0, "a preview keeps nothing");
    for _ in 0..2 {
        romm_import::add(&lib.db, &shown).unwrap();
        assert_eq!(romm_import::added(lib.db.path()), 1);
    }
    let totals = lib.look().1;
    assert_eq!((totals.combine, totals.proofs.romm), (1, 1));
    // One EmuWiz kept itself is not taken out.
    fs::copy(&file, folder.join("import-2-0.json")).unwrap();
    assert_eq!(romm_import::take_out(&lib.db).unwrap(), 1);
    assert_eq!(romm_import::added(lib.db.path()), 0);
    assert!(folder.join("import-2-0.json").exists() && file.exists());

    fs::write(&file, "{}").unwrap();
    let refused = romm_import::preview(&lib.db, &gate, &file, &cancel, &|_| {}).unwrap_err();
    assert!(refused.to_string().contains("Nothing was changed"));
}

/// The import itself, as EmuWiz saves it: its checksums are taken, nothing else.
#[test]
fn a_saved_romm_import_can_be_added() {
    use crate::library_cleanup::romm_import;
    let lib = library();
    let file = lib.root.join("identity-cache.json");
    let import = |provider: &str| {
        serde_json::json!({
            "provider": provider, "imported_at_unix_seconds": 5,
            "records": [
                {"title": "A Title", "archivefs_path": lib.root.join("games/old/game.zip"),
                 "file_size_bytes": 6, "hashes": [{"algorithm": "sha1", "value": GAME}]},
                {"title": "No file here"}
            ]
        })
        .to_string()
    };
    let (gate, cancel) = (PathGate::new(), AtomicBool::new(false));
    fs::write(&file, import("romm")).unwrap();
    let shown = romm_import::preview(&lib.db, &gate, &file, &cancel, &|_| {}).unwrap();
    assert_eq!((shown.checksums, shown.resolves), (1, 0));
    romm_import::add(&lib.db, &shown).unwrap();
    let folder = lib.root.join("identity/romm/earlier-checksums");
    let kept = fs::read_dir(folder)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert!(!fs::read_to_string(kept).unwrap().contains("A Title"));
    fs::write(&file, import("igdb")).unwrap();
    assert!(romm_import::preview(&lib.db, &gate, &file, &cancel, &|_| {}).is_err());
}

/// Off unless chosen: no clean-up combines by RomM's checksums by itself.
#[test]
fn romm_checksums_combine_nothing_unless_chosen() {
    use crate::library_cleanup::folders::reconcile_proven_moves_after_scan;
    use crate::library_cleanup::{CleanupGroup, preview_cleanup};
    let mut lib = library();
    // The same name, so that the look after a scan meets the pair too.
    lib.moved_to(&["game.zip"]);
    lib.romm_read(&[("old/game.zip", GAME), ("new/game.zip", GAME)]);
    let mut list = lib.look().0;
    list.use_romm = false;
    assert_eq!(list.romm_moves(), 1);
    let totals = list.everything(false, &BTreeSet::new());
    assert_eq!(
        (totals.combine, totals.romm_waiting, totals.stays),
        (0, 1, 1)
    );
    let offered: usize = list.empty_records.groups.iter().map(|g| g.count()).sum();
    assert_eq!(offered, 0, "nor is its record offered for removal");
    let (before, places, cancel) = (lib.records(), lib.places(), AtomicBool::new(false));
    let gate = PathGate::new();
    let none = BTreeSet::new();
    let refused = clean_up_everything(
        &mut lib.db,
        &gate,
        &places,
        &list,
        &none,
        false,
        &mut |_| {},
        &cancel,
    );
    assert!(refused.is_err());
    let plan = preview_cleanup(&lib.db, &gate, CleanupGroup::RelocatedClear, &cancel).unwrap();
    assert_eq!(plan.counts.combine, 0);
    let last: i64 = lib
        .db
        .connection_for_tests()
        .query_row("SELECT MAX(id) FROM scan_runs", [], |row| row.get(0))
        .unwrap();
    for scan in 1..=last {
        let done =
            reconcile_proven_moves_after_scan(&mut lib.db, &gate, &places, scan, &cancel).unwrap();
        assert!(done.is_none(), "nor by itself after a scan");
    }
    assert_eq!(lib.records(), before);
}

/// A present file of that size without a checksum may be a second copy.
#[test]
fn a_file_of_the_same_size_that_was_never_read_keeps_a_match_from_being_a_move() {
    let mut lib = library();
    lib.moved_to(&["renamed.zip", "never read.zip"]);
    lib.romm_read(&[("old/game.zip", GAME), ("new/renamed.zip", GAME)]);
    let totals = lib.look().1;
    assert_eq!((totals.combine, totals.copies), (0, 0));
}
