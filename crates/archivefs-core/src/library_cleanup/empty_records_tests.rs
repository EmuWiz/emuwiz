use std::sync::atomic::AtomicBool;

use super::*;
use crate::library_cleanup::folders::{
    FolderList, Places, clean_up_everything, folder_cleanup_backups, folder_cleanups, folder_list,
    undo_folder_cleanup,
};
use crate::{Config, scan_and_persist};

struct Library {
    _dir: tempfile::TempDir,
    root: PathBuf,
    db: Database,
    config: Config,
}

/// Only the empty old records of `chosen`, without any proven move.
fn retire_empty_records(
    db: &mut Database,
    gate: &PathGate,
    places: &Places,
    list: &FolderList,
    chosen: &BTreeSet<PathBuf>,
    progress: &mut dyn FnMut(crate::library_cleanup::CleanupProgress),
    cancel: &AtomicBool,
) -> Result<crate::library_cleanup::folders::FolderCleanup> {
    let list = FolderList {
        rows: Vec::new(),
        ..list.clone()
    };
    clean_up_everything(db, gate, places, &list, chosen, false, progress, cancel)
}

/// Copies a game with its date and takes the first one away, as a move from
/// one drive to another does: nothing but name, size and date match.
fn carry(from: &Path, to: &Path) {
    let date = fs::metadata(from).unwrap().modified().unwrap();
    fs::copy(from, to).unwrap();
    let copy = fs::File::options().write(true).open(to).unwrap();
    copy.set_modified(date).unwrap();
    fs::remove_file(from).unwrap();
}

/// `games/old` held six games and is gone. Four were carried to `games/new`,
/// one was deleted, and one was carried that has a title of its own. A second
/// folder, `before`, held one game now in `games/new` too.
fn library() -> Library {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for folder in ["games/old", "games/new", "games/stays", "before/a"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    for number in 0..7 {
        fs::write(root.join(format!("games/stays/{number}.zip")), "stays").unwrap();
    }
    for number in 0..6 {
        let game = root.join(format!("games/old/game {number}.zip"));
        fs::write(game, format!("game {number}")).unwrap();
    }
    fs::write(root.join("before/a/early.zip"), "early").unwrap();
    fs::write(root.join("before/another file.txt"), "x").unwrap();
    fs::write(root.join("before/a/notes.txt"), "x").unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![root.join("games"), root.join("before")],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    scan_and_persist(&mut db, &config, "first").unwrap();
    db.connection_for_tests()
        .execute(
            "UPDATE archives SET display_name='My own title' WHERE relative_path LIKE '%game 5.zip'",
            [],
        )
        .unwrap();
    for number in [0, 1, 2, 3, 5] {
        let name = format!("game {number}.zip");
        carry(
            &root.join("games/old").join(&name),
            &root.join("games/new").join(&name),
        );
    }
    fs::remove_file(root.join("games/old/game 4.zip")).unwrap();
    fs::remove_dir(root.join("games/old")).unwrap();
    carry(
        &root.join("before/a/early.zip"),
        &root.join("games/new/early.zip"),
    );
    scan_and_persist(&mut db, &config, "second").unwrap();
    db.connection_for_tests()
        .execute(
            "UPDATE source_folders SET removed_from_config_at='t' WHERE path LIKE '%before'",
            [],
        )
        .unwrap();
    Library {
        _dir: dir,
        root,
        db,
        config,
    }
}

impl Library {
    fn places(&self) -> Places {
        Places {
            library_roots: vec![self.root.join("games")],
            protected: Vec::new(),
            journal_dir: self
                .root
                .join(crate::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY),
        }
    }
    fn look(&self) -> FolderList {
        let cancel = AtomicBool::new(false);
        folder_list(&self.db, &PathGate::new(), &self.places(), &cancel, &|_| {}).unwrap()
    }
    fn retire(&mut self, list: &FolderList, folder: &str) -> Result<usize> {
        let (places, chosen) = (self.places(), BTreeSet::from([self.root.join(folder)]));
        let cancel = AtomicBool::new(false);
        let gate = PathGate::new();
        retire_empty_records(
            &mut self.db,
            &gate,
            &places,
            list,
            &chosen,
            &mut |_| {},
            &cancel,
        )
        .map(|done| done.retired)
    }
    /// The records and everything a scan noted of them.
    fn everything(&self) -> Vec<String> {
        let connection = self.db.connection_for_tests();
        let mut out = Vec::new();
        for table in ["archives", "archive_scan_observations"] {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM {table} ORDER BY 1, 2"))
                .unwrap();
            let columns = statement.column_count();
            let mut rows = statement.query([]).unwrap();
            while let Some(row) = rows.next().unwrap() {
                let values: Vec<_> = (0..columns)
                    .map(|at| format!("{:?}", row.get_ref(at).unwrap()))
                    .collect();
                out.push(format!("{table} {}", values.join(",")));
            }
        }
        out
    }
}

#[test]
fn empty_records_are_offered_by_place_and_undo_puts_all_of_them_back() {
    let mut lib = library();
    let list = lib.look();
    let offer = &list.empty_records;
    let counts: Vec<_> = offer
        .groups
        .iter()
        .map(|g| (g.count(), g.likely_elsewhere, g.removed, g.drive_known))
        .collect();
    assert_eq!(
        counts,
        [(1, 1, true, true), (4, 4, false, true)],
        "{offer:#?}"
    );
    assert_eq!((offer.only_trace, offer.own_title), (1, 1), "{offer:#?}");
    assert_eq!((offer.holds_something, offer.not_shown), (0, 0));

    let before = lib.everything();
    let files = |lib: &Library| {
        let mut names: Vec<_> = fs::read_dir(lib.root.join("games/new"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let on_disk = files(&lib);
    assert_eq!(lib.retire(&list, "games").unwrap(), 4);
    assert_ne!(lib.everything(), before);
    assert_eq!(files(&lib), on_disk, "no game file is touched");
    let left = lib.look().empty_records;
    assert_eq!(left.groups.len(), 1, "the other folder was not chosen");
    for kept in ["game 4.zip", "game 5.zip"] {
        let path = format!("%games/old/{kept}");
        let count: i64 = lib
            .db
            .connection_for_tests()
            .query_row(
                "SELECT count(*) FROM archives WHERE CAST(absolute_path_cached AS TEXT) LIKE ?1",
                [path],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1, "{kept} stays");
    }

    let (places, cancel) = (lib.places(), AtomicBool::new(false));
    let runs = folder_cleanups(lib.db.path());
    undo_folder_cleanup(&mut lib.db, &places, &runs[0].receipt, &cancel).unwrap();
    assert_eq!(lib.everything(), before);
}

/// A collection's old home: `roms` was taken out of the settings with its
/// drive never recorded and is still there with other systems in it, but the
/// folder of the system these records name is not. No scan ever marked them
/// missing. What EmuWiz's own history shows to have moved is combined; the
/// others hold nothing and wait for one tick, however many files here have
/// their name and size; the only trace of a game stays, and so does one whose name
/// is here with another size only.
#[test]
fn a_system_folder_gone_from_a_folder_taken_out_is_judged_as_one() {
    use crate::dat::rename_apply::journal::write_journal;
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for folder in ["roms/pc88", "roms/psx", "drive/pc88", "drive/more"] {
        fs::create_dir_all(root.join(folder)).unwrap();
    }
    fs::write(root.join("roms/psx/still here.bin"), "x").unwrap();
    for name in ["moved", "one twin", "two twins", "gone", "other version"] {
        fs::write(root.join(format!("roms/pc88/{name}.zip")), name).unwrap();
    }
    let mut config = Config {
        configured_source_roots: None,
        source_folders: vec![root.join("roms")],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    scan_and_persist(&mut db, &config, "first").unwrap();
    for name in ["one twin", "two twins"] {
        let from = root.join(format!("roms/pc88/{name}.zip"));
        if name == "two twins" {
            fs::copy(&from, root.join("drive/more/two twins.zip")).unwrap();
        }
        carry(&from, &root.join(format!("drive/pc88/{name}.zip")));
    }
    fs::write(
        root.join("drive/more/other version.zip"),
        "longer than it was",
    )
    .unwrap();
    let (from, to) = (
        root.join("roms/pc88/moved.zip"),
        root.join("drive/pc88/Moved (Japan).zip"),
    );
    let was = fs::metadata(&from).unwrap();
    fs::rename(&from, &to).unwrap();
    let journal = serde_json::from_value(serde_json::json!({
        "transaction_id": "1-0", "plan_generation": 0, "created_at_unix": 1,
        "source_scan_root": root, "state": "applied",
        "entries": [{
            "source_path": from, "destination_path": to,
            "original_basename": "moved.zip", "proposed_basename": "Moved (Japan).zip",
            "identity": {
                "size_bytes": was.size(), "modified_unix": was.mtime(),
                "kind": "regular_file", "ino": was.ino(), "dev": was.dev()
            },
            "state": "applied"
        }]
    }))
    .unwrap();
    let journals = root.join(crate::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY);
    write_journal(&journals, &journal).unwrap();
    fs::remove_dir_all(root.join("roms/pc88")).unwrap();
    config.source_folders = vec![root.join("drive")];
    scan_and_persist(&mut db, &config, "second").unwrap();
    for sql in [
        "UPDATE source_folders SET removed_from_config_at='t' WHERE path LIKE '%roms'",
        "DELETE FROM source_scan_bindings WHERE source_folder_id=\
         (SELECT id FROM source_folders WHERE path LIKE '%roms')",
        "UPDATE archives SET last_verified_missing_at=NULL",
    ] {
        db.connection_for_tests().execute(sql, []).unwrap();
    }
    let mut lib = Library {
        _dir: dir,
        root,
        db,
        config,
    };
    let places = Places {
        library_roots: vec![lib.root.join("drive")],
        ..lib.places()
    };
    let (gate, cancel) = (PathGate::new(), AtomicBool::new(false));
    let list = folder_list(&lib.db, &gate, &places, &cancel, &|_| {}).unwrap();
    let offer = &list.empty_records;
    assert_eq!(offer.groups.len(), 1, "{list:#?}");
    let group = &offer.groups[0];
    assert_eq!(group.folder, lib.root.join("roms"));
    assert!(group.removed && !group.drive_known, "a person ticks it");
    assert_eq!(
        (group.count(), offer.only_trace, offer.other_size),
        (2, 1, 1)
    );
    assert_eq!(offer.not_judged, []);
    let unticked = list.everything(false, &BTreeSet::new());
    assert_eq!((unticked.combine, unticked.retire), (1, 0));
    assert_eq!(
        (unticked.waiting, unticked.preserved, unticked.uncertain),
        (2, 1, 1)
    );
    let chosen = BTreeSet::from([lib.root.join("roms")]);
    let totals = list.everything(false, &chosen);
    assert_eq!(
        (totals.combine, totals.proofs.renamed, totals.retire),
        (1, 1, 2)
    );
    let before = lib.everything();
    let done = clean_up_everything(
        &mut lib.db,
        &gate,
        &places,
        &list,
        &chosen,
        false,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!((done.combined, done.retired, done.stopped), (1, 2, None));
    assert_eq!(done.changed, 0);

    // Once more: what was cleaned up is not offered again, nothing waits, and
    // the records that stay are still counted for what they are.
    let again = folder_list(&lib.db, &gate, &places, &cancel, &|_| {}).unwrap();
    assert_eq!(again.empty_records.groups, []);
    let totals = again.everything(false, &chosen);
    assert!(totals.nothing_to_do(), "{totals:#?}");
    assert_eq!(
        (totals.waiting, totals.preserved, totals.uncertain),
        (0, 1, 1)
    );
    let runs = folder_cleanups(lib.db.path());
    let kept = lib.everything();
    clean_up_everything(
        &mut lib.db,
        &gate,
        &places,
        &again,
        &chosen,
        false,
        &mut |_| {},
        &cancel,
    )
    .expect_err("nothing is left to do");
    assert_eq!(lib.everything(), kept);
    assert_eq!((runs.len(), folder_cleanups(lib.db.path()).len()), (1, 1));
    undo_folder_cleanup(&mut lib.db, &places, &runs[0].receipt, &cancel).unwrap();
    assert_eq!(lib.everything(), before);

    // With nothing at all in it, it may be where a drive was: nothing offered.
    fs::remove_dir_all(lib.root.join("roms/psx")).unwrap();
    let list = folder_list(&lib.db, &gate, &places, &cancel, &|_| {}).unwrap();
    let totals = list.everything(false, &chosen);
    assert_eq!((totals.combine, totals.retire), (0, 0), "{list:#?}");
}

/// Proven moves combined and empty old records removed in one go: one backup,
/// one entry in History, and one Undo for both.
#[test]
fn everything_at_once_has_one_backup_and_one_undo() {
    let mut lib = library();
    let folder = lib.root.join("identity/romm/earlier-checksums");
    fs::create_dir_all(&folder).unwrap();
    let read = |place: &str, number: usize| {
        let name = format!("game {number}.zip");
        serde_json::json!({
            "path": lib.root.join("games").join(place).join(name),
            "size_bytes": 6, "sha1": (number + 1).to_string().repeat(40)
        })
    };
    let read = [
        ("old", 0),
        ("new", 0),
        ("new", 1),
        ("new", 2),
        ("new", 3),
        ("new", 5),
    ]
    .map(|(place, number)| read(place, number));
    fs::write(
        folder.join("import-1-0.json"),
        serde_json::json!({
            "format_version": 1, "imported_at_unix_seconds": 1,
            "checksums": read
        })
        .to_string(),
    )
    .unwrap();
    let mut list = lib.look();
    list.use_romm = true;
    // `before` was taken out of the settings; it is not chosen here.
    let chosen = BTreeSet::from([lib.root.join("games")]);
    let totals = list.everything(false, &chosen);
    assert_eq!(
        (
            totals.combine,
            totals.proofs.romm,
            totals.retire,
            totals.stays
        ),
        (1, 1, 3, 3),
        "{list:#?}"
    );
    let before = lib.everything();
    let (places, cancel, gate) = (lib.places(), AtomicBool::new(false), PathGate::new());
    let done = clean_up_everything(
        &mut lib.db,
        &gate,
        &places,
        &list,
        &chosen,
        false,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!(
        (done.combined, done.retired, done.stopped),
        (1, 3, None),
        "nothing is asked one by one"
    );
    let runs = folder_cleanups(lib.db.path());
    assert_eq!(runs.len(), 1);
    assert_eq!(folder_cleanup_backups(lib.db.path()).len(), 1);
    undo_folder_cleanup(&mut lib.db, &places, &runs[0].receipt, &cancel).unwrap();
    assert_eq!(lib.everything(), before);
}

#[test]
fn a_folder_whose_drive_was_never_recorded_says_so() {
    let lib = library();
    lib.db
        .connection_for_tests()
        .execute(
            "DELETE FROM source_scan_bindings WHERE source_folder_id=\
             (SELECT id FROM source_folders WHERE path LIKE '%before')",
            [],
        )
        .unwrap();
    let offer = lib.look().empty_records;
    assert!(offer.groups[0].removed && !offer.groups[0].drive_known);
    assert_eq!(offer.not_judged, []);
}

/// No drive was recorded, and the folder is empty or not there: just what an
/// unplugged drive or an unmounted collection leaves. Shown, never offered.
#[test]
fn an_empty_or_missing_folder_with_no_recorded_drive_cannot_be_judged_or_chosen() {
    for missing in [false, true] {
        let mut lib = library();
        lib.db
            .connection_for_tests()
            .execute(
                "DELETE FROM source_scan_bindings WHERE source_folder_id=\
                 (SELECT id FROM source_folders WHERE path LIKE '%before')",
                [],
            )
            .unwrap();
        let shown = lib.look();
        assert!(shown.empty_records.groups.iter().any(|g| g.removed));
        let place = lib.root.join("before");
        fs::remove_dir_all(&place).unwrap();
        if !missing {
            fs::create_dir(&place).unwrap();
        }
        let list = lib.look();
        assert!(list.empty_records.groups.iter().all(|g| !g.removed));
        let away = NotJudged {
            folder: place,
            state: StorageState::Offline,
            count: 1,
        };
        assert_eq!(list.empty_records.not_judged, [away]);
        let before = lib.everything();
        assert!(lib.retire(&list, "before").is_err(), "cannot be chosen");
        assert!(
            lib.retire(&shown, "before").is_err(),
            "nor from an older look"
        );
        assert_eq!(lib.everything(), before);
    }
}

#[test]
fn an_emptied_folder_is_judged_only_when_it_is_the_recorded_one() {
    let lib = library();
    fs::remove_file(lib.root.join("before/another file.txt")).unwrap();
    fs::remove_dir_all(lib.root.join("before/a")).unwrap();
    let offer = lib.look().empty_records;
    // The very folder recorded is there, so its drive is, and it is empty.
    assert_eq!((offer.groups.len(), offer.not_shown), (2, 0), "{offer:#?}");
    assert_eq!(offer.not_judged, []);

    let lib = library();
    fs::rename(lib.root.join("before"), lib.root.join("unplugged")).unwrap();
    fs::create_dir(lib.root.join("before")).unwrap();
    fs::write(lib.root.join("before/other"), "x").unwrap();
    let offer = lib.look().empty_records;
    assert_eq!(
        (offer.groups.len(), offer.not_judged.len()),
        (1, 1),
        "{offer:#?}"
    );
    assert_eq!(offer.not_judged[0].state, StorageState::Offline);
}

#[test]
fn a_record_a_history_names_stays_and_an_unreadable_history_keeps_all() {
    let lib = library();
    let history = lib.root.join("shared-cheat-history");
    fs::create_dir(&history).unwrap();
    let named = lib.root.join("games/old/game 0.zip");
    fs::write(
        history.join("a.json"),
        serde_json::json!({"games": [{"path": named}]}).to_string(),
    )
    .unwrap();
    let offer = lib.look().empty_records;
    assert_eq!((offer.holds_something, offer.groups[1].count()), (1, 3));
    // A place nobody listed here counts too; a journal of moves does not.
    let line = |number: u8| {
        let game = lib.root.join(format!("games/old/game {number}.zip"));
        format!("{}\n", serde_json::json!({ "game": game }))
    };
    fs::write(lib.root.join("something-new.jsonl"), line(1)).unwrap();
    let moves = lib.root.join("rename-transactions");
    fs::create_dir(&moves).unwrap();
    fs::write(moves.join("1-0.json"), line(2)).unwrap();
    let offer = lib.look().empty_records;
    assert_eq!((offer.holds_something, offer.groups[1].count()), (2, 2));
    fs::write(history.join("b.json"), "{").unwrap();
    let offer = lib.look().empty_records;
    assert!(offer.groups.is_empty());
    assert_eq!(offer.not_readable, 7);
}

#[test]
fn a_record_with_a_picture_someone_chose_stays() {
    use crate::metadata_aggregation::AssetKind;
    use crate::metadata_engine::evidence::GameKey;
    let lib = library();
    let store = MetadataStore::new(&lib.root.join(ENGINE_DIRECTORY_NAME));
    let game = lib.root.join("games/old/game 2.zip");
    let mut record = crate::metadata_engine::store::GameRecord::new(GameKey::from_path(&game));
    record.set_manual_asset(AssetKind::CoverFront, &lib.root.join("mine.png"), 1);
    store.save(&record).unwrap();
    let offer = lib.look().empty_records;
    assert_eq!((offer.holds_something, offer.groups[1].count()), (1, 3));
}

#[test]
fn a_file_that_came_back_since_the_look_keeps_its_record() {
    let mut lib = library();
    let list = lib.look();
    let before = lib.everything();
    let (places, chosen) = (lib.places(), BTreeSet::from([lib.root.join("games")]));
    let (gate, cancel) = (PathGate::new(), AtomicBool::new(false));
    assert_eq!(list.empty_records.groups[1].count(), 4);
    fs::create_dir(lib.root.join("games/old")).unwrap();
    fs::write(lib.root.join("games/old/game 1.zip"), "game 1").unwrap();
    let done = retire_empty_records(
        &mut lib.db,
        &gate,
        &places,
        &list,
        &chosen,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!((done.retired, done.changed), (3, 1));
    let game_1 = "SELECT count(*) FROM archives WHERE CAST(relative_path AS TEXT)='old/game 1.zip'";
    let count: i64 = lib
        .db
        .connection_for_tests()
        .query_row(game_1, [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 1);
    undo_folder_cleanup(&mut lib.db, &places, &done.receipt, &cancel).unwrap();
    assert_eq!(lib.everything(), before);
    scan_and_persist(&mut lib.db, &lib.config, "third").unwrap();
}

/// The plan is made, and then, before the write, another program puts a game
/// in a collection, gives one a title, and drops the present file one of them
/// was like. Those three stay and are counted; the fourth goes; Undo fits.
#[test]
fn records_that_changed_after_the_plan_are_left_and_counted() {
    let mut lib = library();
    let id = |lib: &Library, name: &str, old: bool| -> i64 {
        let not = if old { "NOT" } else { "" };
        lib.db
            .connection_for_tests()
            .query_row(
                &format!(
                    "SELECT id FROM archives WHERE CAST(relative_path AS TEXT) LIKE ?1 \
                     AND last_verified_missing_at IS {not} NULL"
                ),
                [format!("%{name}")],
                |row| row.get(0),
            )
            .unwrap()
    };
    let chosen: Vec<i64> = (0..4)
        .map(|number| id(&lib, &format!("game {number}.zip"), true))
        .collect();
    let roots = lib.places().library_roots;
    let plan = lib
        .db
        .preview_retire_chosen_records(&roots, &chosen)
        .unwrap();
    assert_eq!(plan.removable().count(), 4, "{plan:#?}");

    let twin = id(&lib, "game 2.zip", false);
    let other = rusqlite::Connection::open(lib.db.path()).unwrap();
    other
        .execute(
            "INSERT OR IGNORE INTO game_collections (id,kind,name,name_key,created_at,updated_at) \
             VALUES (1,'favourites','Favourites','favourites','t','t')",
            [],
        )
        .unwrap();
    other
        .execute(
            "INSERT INTO game_collection_items (collection_id,archive_id,archive_created_at,\
             source_folder_id,relative_path,absolute_path,size_bytes,title,platform,added_at) \
             SELECT 1,id,created_at,source_folder_id,relative_path,absolute_path_cached,\
             size_bytes,'T',NULL,'t' FROM archives WHERE id=?1",
            [chosen[0]],
        )
        .unwrap();
    other
        .execute(
            "UPDATE archives SET display_name='Mine' WHERE id=?1",
            [chosen[1]],
        )
        .unwrap();
    other
        .execute("UPDATE archives SET size_bytes=999 WHERE id=?1", [twin])
        .unwrap();
    drop(other);
    let before = lib.everything();

    let (result, changed) = lib.db.retire_still_empty(&plan).unwrap();
    assert_eq!((result.forgotten, changed), (1, 3));
    assert_eq!(result.archive_ids, [chosen[3]]);
    lib.db
        .undo_forget_missing(&result.receipt_path.unwrap())
        .unwrap();
    assert_eq!(lib.everything(), before);

    // When none of them holds any more, nothing is written at all.
    let none = plan.narrowed(&chosen[..3]);
    let (result, changed) = lib.db.retire_still_empty(&none).unwrap();
    assert_eq!((result.forgotten, changed), (0, 3));
    assert_eq!(result.receipt_path, None);
    assert_eq!(lib.everything(), before);
}

/// The same through Clean Up Everything: the change comes while the safe copy
/// is made, after the last look at the whole library.
#[test]
fn a_change_during_the_safe_copy_is_seen_before_anything_is_removed() {
    let mut lib = library();
    let list = lib.look();
    let (places, chosen) = (lib.places(), BTreeSet::from([lib.root.join("games")]));
    let path = lib.db.path().to_path_buf();
    let done = retire_empty_records(
        &mut lib.db,
        &PathGate::new(),
        &places,
        &list,
        &chosen,
        &mut |now| {
            if now.step.starts_with("Making a safe copy") {
                rusqlite::Connection::open(&path)
                    .unwrap()
                    .execute(
                        "UPDATE archives SET display_name='Mine' \
                         WHERE CAST(relative_path AS TEXT)='old/game 1.zip'",
                        [],
                    )
                    .unwrap();
            }
        },
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!((done.retired, done.changed), (3, 1), "{done:?}");
    assert_eq!(done.stopped, None);
}

/// A collection that answers slowly withholds the games in it that are here
/// now. They are no old records, so they are not counted as such.
#[test]
fn games_on_slow_storage_are_not_counted_among_the_old_records() {
    use crate::library_cleanup::folders::FolderKind;
    let mut list = library().look();
    let mut row = list.rows[0].clone();
    row.kind = FolderKind::NotConnected("slow".into());
    row.why_not = Some("slow".into());
    (row.records, row.current) = (7, 5);
    let mut busy = row.clone();
    busy.kind = FolderKind::DriveBusy;
    busy.current = 7;
    list.rows = vec![row, busy];
    let totals = list.everything(false, &BTreeSet::new());
    assert_eq!((totals.not_connected, totals.drive_busy), (2, 0));
}

/// The step in which every game is looked for: the long one.
const EVERY_GAME: &str = "Looking whether each game is still there";

#[test]
fn a_look_ends_in_the_middle_when_it_is_stopped() {
    let lib = library();
    let cancel = AtomicBool::new(false);
    let steps = std::cell::RefCell::new(Vec::new());
    let stopped = folder_list(
        &lib.db,
        &PathGate::new(),
        &lib.places(),
        &cancel,
        &|now: crate::library_cleanup::CleanupProgress| {
            steps.borrow_mut().push(now.step);
            if now.step == EVERY_GAME {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        },
    );
    let why = stopped.expect_err("it does not go on to the end");
    assert!(why.to_string().contains("Stopped"), "{why}");
    assert_eq!(steps.borrow().last(), Some(&EVERY_GAME), "nothing after it");
}

#[test]
fn a_removal_looks_once_and_a_stopped_one_changes_nothing() {
    let mut lib = library();
    let list = lib.look();
    let (places, chosen) = (lib.places(), BTreeSet::from([lib.root.join("games")]));
    let before = lib.everything();
    for stop in [true, false] {
        let cancel = AtomicBool::new(false);
        let mut looks = 0;
        let result = retire_empty_records(
            &mut lib.db,
            &PathGate::new(),
            &places,
            &list,
            &chosen,
            &mut |now| {
                if now.step == EVERY_GAME && now.done == 0 {
                    looks += 1;
                    cancel.store(stop, std::sync::atomic::Ordering::Relaxed);
                }
            },
            &cancel,
        );
        assert_eq!(looks, 1);
        if stop {
            result.expect_err("stopped");
            assert_eq!(lib.everything(), before);
            assert!(folder_cleanups(&lib.root.join("library.sqlite3")).is_empty());
        } else {
            assert_eq!(result.unwrap().retired, 4);
        }
    }
}

/// Between the last plan and the removal the place of one record stops
/// giving a clear answer (here a link that leads to itself, an error that is
/// not "not found"): that record stays, the other goes, and Undo fits.
#[cfg(unix)]
#[test]
fn a_record_whose_drive_gives_no_clear_answer_is_left_and_named() {
    let mut lib = library();
    let id = |lib: &Library, name: &str| -> i64 {
        lib.db
            .connection_for_tests()
            .query_row(
                "SELECT id FROM archives WHERE relative_path LIKE ?1 \
                 AND last_verified_missing_at IS NOT NULL",
                [format!("%{name}")],
                |row| row.get(0),
            )
            .unwrap()
    };
    let (unclear, gone) = (id(&lib, "early.zip"), id(&lib, "game 0.zip"));
    let before = lib.everything();
    let roots = lib.places().library_roots;
    let plan = lib
        .db
        .preview_retire_chosen_records(&roots, &[unclear, gone])
        .unwrap();
    assert_eq!(plan.removable().count(), 2, "{plan:#?}");

    let place = lib.root.join("before/a");
    fs::remove_dir_all(&place).unwrap();
    std::os::unix::fs::symlink(&place, &place).unwrap();
    let result = lib.db.forget_reviewed(&plan).unwrap();
    assert_eq!(result.not_checked, [unclear]);
    assert_eq!(result.archive_ids, [gone]);
    assert_eq!(id(&lib, "early.zip"), unclear, "it is still listed");

    let restored = lib
        .db
        .undo_forget_missing(&result.receipt_path.unwrap())
        .unwrap();
    assert_eq!(restored, 1);
    assert_eq!(lib.everything(), before);

    // A plan made while the place gives no clear answer keeps it as well.
    let plan = lib
        .db
        .preview_retire_chosen_records(&roots, &[unclear])
        .unwrap();
    assert_eq!(plan.removable().count(), 0);
}

/// The folder `before` was taken out of the settings. A collection was
/// mounted at `before/a`: unmounted, only its empty place is left, on the
/// folder's own drive. That shows nothing about the games in it.
#[test]
fn an_unmounted_collection_in_a_removed_folder_never_gives_its_records_away() {
    let mut lib = library();
    let removed = |list: &FolderList| {
        let offered = list.empty_records.groups.iter().filter(|g| g.removed);
        let listed = list
            .rows
            .iter()
            .filter(|row| row.folder.ends_with("before"));
        (
            offered.map(|g| g.count()).sum::<usize>(),
            listed.map(|row| row.retire_count()).sum::<usize>(),
        )
    };
    let list = lib.look();
    assert_eq!(
        removed(&list),
        (1, 1),
        "the folder is there with other files"
    );
    fs::remove_file(lib.root.join("before/a/notes.txt")).unwrap();
    let before = lib.everything();
    assert!(
        lib.retire(&list, "before").is_err(),
        "looked at again first"
    );
    assert_eq!(lib.everything(), before);
    assert_eq!(removed(&lib.look()), (0, 0));
}

/// The drive of a folder taken out of the settings is away: another one, or
/// its bare mount point, is at the same place.
#[test]
fn records_of_a_removed_folder_stay_while_its_drive_is_away() {
    let lib = library();
    fs::remove_dir_all(lib.root.join("before")).unwrap();
    let connection = lib.db.connection_for_tests();
    let recorded: String = connection
        .query_row(
            "SELECT root_identity_json FROM source_scan_bindings b JOIN source_folders s \
             ON s.id=b.source_folder_id WHERE s.path LIKE '%before'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let mut other: SourceRootBinding = serde_json::from_str(&recorded).unwrap();
    let retired = |lib: &Library| -> usize {
        let list = lib.look();
        let rows = list
            .rows
            .iter()
            .filter(|row| row.folder.ends_with("before"));
        rows.map(|row| row.retire_count()).sum()
    };
    assert_eq!(retired(&lib), 1, "deleted from a drive that is there");
    other.filesystem_type = if other.filesystem_type == 1 { 2 } else { 1 };
    let changed = connection
        .execute(
            "UPDATE source_scan_bindings SET root_identity_json=?1 WHERE root_identity_json=?2",
            [serde_json::to_string(&other).unwrap(), recorded],
        )
        .unwrap();
    assert_eq!(changed, 1);
    assert_eq!(retired(&lib), 0, "the drive it was on is not there");
    assert!(lib.look().empty_records.groups.iter().all(|g| !g.removed));
}
