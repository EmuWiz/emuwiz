//! Tests of the folder clean-up (a child module of `library_cleanup::folders`).

use super::*;
use crate::dat::rename_apply::RENAME_TRANSACTIONS_DIRECTORY;
use crate::dat::rename_apply::journal::write_journal;
use crate::{Config, scan_and_persist};
use std::os::unix::fs::MetadataExt;

struct Library {
    _dir: tempfile::TempDir,
    root: PathBuf,
    games: PathBuf,
    db: Database,
    places: Places,
}

/// A library after a reorganisation:
/// * `pacman.zip` renamed by EmuWiz (its rename history says so): a proven move;
/// * `old-name/` renamed to `new-name/` by hand: three games matched by name
///   and size only;
/// * `gone/` deleted with its two games;
/// * `empty/inner/`, folders with nothing in them.
fn reorganised_library() -> Library {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    fs::create_dir_all(games.join("old-name")).unwrap();
    fs::create_dir_all(games.join("gone")).unwrap();
    fs::create_dir_all(games.join("kept")).unwrap();
    fs::write(games.join("kept").join("pacman.zip"), "a game").unwrap();
    for number in 0..3 {
        fs::write(
            games.join("old-name").join(format!("game {number}.zip")),
            format!("game {number}"),
        )
        .unwrap();
    }
    fs::write(games.join("gone").join("lost one.zip"), "lost one").unwrap();
    fs::write(games.join("gone").join("lost two.zip"), "lost two").unwrap();
    // Games that stay where they are: without them, six of the library's
    // games gone in one scan would rightly look like a drive taken away.
    stays(&games, 7);
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![games.clone()],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "first").unwrap();
    let (from, to) = (
        games.join("kept").join("pacman.zip"),
        games.join("kept").join("Pac-Man (World).zip"),
    );
    fs::rename(&from, &to).unwrap();
    fs::rename(games.join("old-name"), games.join("new-name")).unwrap();
    for name in ["lost one.zip", "lost two.zip"] {
        fs::remove_file(games.join("gone").join(name)).unwrap();
    }
    fs::remove_dir(games.join("gone")).unwrap();
    fs::create_dir_all(games.join("empty").join("inner")).unwrap();
    scan_and_persist(&mut db, &config, "second").unwrap();
    db.connection_for_tests()
        .execute(
            "INSERT INTO platform_assignments (archive_id,platform,source,confidence,is_current,assigned_at) \
             SELECT id,'gb','folder_alias','high',1,'t' FROM archives",
            [],
        )
        .unwrap();
    let journals = root.join(RENAME_TRANSACTIONS_DIRECTORY);
    let record: crate::dat::rename_apply::model::RenameTransaction =
        serde_json::from_value(serde_json::json!({
            "transaction_id": "1-0", "plan_generation": 0, "created_at_unix": 1,
            "source_scan_root": games.join("kept"), "state": "applied",
            "entries": [{
                "source_path": from, "destination_path": to,
                "original_basename": "pacman.zip", "proposed_basename": "Pac-Man (World).zip",
                "identity": {"size_bytes": 6, "modified_unix": fs::metadata(&to).unwrap().mtime(), "kind": "regular_file"},
                "state": "applied"
            }]
        }))
        .unwrap();
    write_journal(&journals, &record).unwrap();
    let places = Places {
        library_roots: vec![games.clone()],
        protected: Vec::new(),
        journal_dir: journals,
    };
    Library {
        _dir: dir,
        root,
        games,
        db,
        places,
    }
}

/// `count` games in `games/stays` that never move.
fn stays(games: &Path, count: usize) {
    let folder = games.join("stays");
    std::fs::create_dir_all(&folder).unwrap();
    for number in 0..count {
        std::fs::write(
            folder.join(format!("stays {number}.zip")),
            format!("stays {number}"),
        )
        .unwrap();
    }
}

fn records(db: &Database) -> i64 {
    db.connection_for_tests()
        .query_row("SELECT count(*) FROM archives", [], |r| r.get(0))
        .unwrap()
}

/// Every file (not folder) under `dir`, so a test can show no game file was
/// touched.
fn files_under(dir: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in fs::read_dir(&next).into_iter().flatten().flatten() {
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                stack.push(path);
            } else {
                out.insert(path);
            }
        }
    }
    out
}

fn row<'a>(list: &'a FolderList, folder: &Path) -> &'a FolderRow {
    list.rows
        .iter()
        .find(|row| row.folder == folder)
        .unwrap_or_else(|| panic!("no row for {}: {list:#?}", folder.display()))
}

fn everything(list: &FolderList) -> BTreeSet<String> {
    list.rows
        .iter()
        .filter(|row| row.eligible())
        .map(|row| row.key.clone())
        .collect()
}

#[test]
fn folders_are_listed_cleaned_up_together_and_one_undo_puts_everything_back() {
    let mut lib = reorganised_library();
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let digest_before = super::super::tests::content_digest(&lib.db);
    let files_before = files_under(&lib.games);
    // Thirteen games at the first scan (seven stay), four new places at the
    // second.
    assert_eq!(records(&lib.db), 17);

    let list = folder_list_everywhere(&lib.db, &gate, &lib.places, &cancel, &|_| {}).unwrap();
    // The game EmuWiz renamed: combined, never retired.
    let kept = row(&list, &lib.games.join("kept"));
    assert_eq!(kept.kind, FolderKind::GamesMissing, "{kept:?}");
    assert_eq!(
        (kept.combine_count(), kept.retire_count()),
        (1, 0),
        "{kept:?}"
    );
    // Moved by hand: matched by name and size only, so retired, never
    // combined, and said to be a possible move.
    let old = row(&list, &lib.games.join("old-name"));
    assert_eq!(old.kind, FolderKind::Gone, "{old:?}");
    assert_eq!((old.combine_count(), old.retire_count()), (0, 3), "{old:?}");
    assert_eq!(old.retired_possible_moves, 3);
    assert_eq!(
        old.moved_to.as_deref(),
        Some(lib.games.join("new-name").as_path())
    );
    // Deleted: retired.
    let gone = row(&list, &lib.games.join("gone"));
    assert_eq!(
        (gone.kind.clone(), gone.retire_count()),
        (FolderKind::Gone, 2)
    );
    // Empty on disk: the outer folder and the one inside it.
    let empty = row(&list, &lib.games.join("empty").join("inner"));
    assert_eq!(empty.kind, FolderKind::EmptyOnDisk);
    assert!(row(&list, &lib.games.join("empty")).top_level);

    let chosen = everything(&list);
    let totals = list.totals(&chosen);
    assert_eq!((totals.combine, totals.retire), (1, 5), "{totals:?}");
    assert_eq!(totals.empty_folders, 2);

    let done = clean_up_folders(
        &mut lib.db,
        &gate,
        &lib.places,
        &list,
        &chosen,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!(done.stopped, None);
    assert_eq!(
        (done.combined, done.retired, done.folders_removed),
        (1, 5, 2)
    );
    assert_eq!(records(&lib.db), 11);
    assert!(!lib.games.join("empty").exists());
    // Records only: every game file is still where it was.
    assert_eq!(files_under(&lib.games), files_before);
    // Nothing is left to clean up.
    let again = folder_list_everywhere(&lib.db, &gate, &lib.places, &cancel, &|_| {}).unwrap();
    assert!(again.rows.iter().all(|row| !row.eligible()), "{again:#?}");

    // One History entry, one Undo, after a restart.
    let path = lib.db.path().to_path_buf();
    drop(lib.db);
    let mut db = Database::open_or_create(&path).unwrap();
    let runs = folder_cleanups(&path);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(
        (runs[0].combined, runs[0].retired, runs[0].empty_folders),
        (1, 5, 2)
    );
    let undone = undo_folder_cleanup(&mut db, &lib.places, &runs[0].receipt, &cancel).unwrap();
    assert_eq!(
        (
            undone.folders_made,
            undone.records_restored,
            undone.records_separated
        ),
        (2, 5, 1)
    );
    assert!(lib.games.join("empty").join("inner").is_dir());
    assert_eq!(
        super::super::tests::content_digest(&db),
        digest_before,
        "every record and everything attached to it is back exactly"
    );
    assert!(folder_cleanups(&path)[0].undone);
    assert!(undo_folder_cleanup(&mut db, &lib.places, &runs[0].receipt, &cancel).is_err());
    let _ = lib.root;
}

/// Clean Up Everything takes only what is certain: the three games moved by
/// hand (matched by name and size) stay for the person, and one Undo puts
/// back all it did.
#[test]
fn everything_certain_is_cleaned_up_in_one_run_and_possible_moves_stay() {
    let mut lib = reorganised_library();
    fs::create_dir_all(lib.games.join("kept").join("left empty")).unwrap();
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let digest_before = super::super::tests::content_digest(&lib.db);
    let files_before = files_under(&lib.games);
    let look = |db: &Database, places: &Places| {
        folder_list_everywhere(db, &gate, places, &cancel, &|_| {}).unwrap()
    };
    let list = look(&lib.db, &lib.places);
    // "Select all eligible" goes by this: what stays here, stays there too.
    let plain: Vec<_> = list.rows.iter().filter(|row| row.is_plain()).collect();
    assert!(plain.iter().any(|row| left_empty(row)));
    assert!(plain.iter().all(|row| row.retire_count() == 0));
    assert!(list.rows.iter().any(|row| row.eligible()
        && row.retire_count() > 0
        && row.retired_possible_moves == 0
        && !row.is_plain()));
    let totals = list.everything(true, &BTreeSet::new());
    assert_eq!(
        totals,
        EverythingTotals {
            combine: 1,
            proofs: Proofs {
                renamed: 1,
                ..Proofs::default()
            },
            retire: 0,
            // Not `empty`, which is directly in the game folder.
            empty_folders: list.rows.iter().filter(|row| left_empty(row)).count(),
            stays: 5,
            preserved: totals.preserved,
            waiting: totals.waiting,
            romm_waiting: 0,
            uncertain: totals.uncertain,
            copies: 0,
            not_connected: 0,
            drive_busy: 0,
            kept: KeptReasons {
                same_name_size_date: 3,
                // Gone, and no game here has their name: their only trace.
                nothing_like_it: 2,
                ..KeptReasons::default()
            },
        }
    );
    assert!(totals.empty_folders >= 1);
    assert_eq!(totals.preserved + totals.waiting + totals.uncertain, 5);
    assert_eq!(list.everything(false, &BTreeSet::new()).empty_folders, 0);

    // Records only.
    let mut steps = Vec::new();
    let done = clean_up_everything(
        &mut lib.db,
        &gate,
        &lib.places,
        &list,
        &BTreeSet::new(),
        false,
        &mut |p| steps.push((p.step, p.done, p.total)),
        &cancel,
    )
    .unwrap();
    assert_eq!(done.stopped, None);
    assert_eq!(
        (done.combined, done.retired, done.folders_removed),
        (1, 0, 0)
    );
    assert!(
        steps
            .iter()
            .any(|(_, done, total)| done == total && *total == 1)
    );
    assert_eq!(records(&lib.db), 16);
    assert_eq!(files_under(&lib.games), files_before);
    assert!(lib.games.join("kept").join("left empty").is_dir());
    let runs = folder_cleanups(lib.db.path());
    assert_eq!(runs.len(), 1, "one History entry: {runs:?}");
    assert!(runs[0].everything, "History says what it was: {runs:?}");

    // The possible moves are still there to look at, and are never "certain".
    let left = look(&lib.db, &lib.places);
    let now = left.everything(false, &BTreeSet::new());
    assert_eq!((now.records(), now.stays), (0, 5));
    assert!(now.nothing_to_do());
    let refused = clean_up_everything(
        &mut lib.db,
        &gate,
        &lib.places,
        &left,
        &BTreeSet::new(),
        false,
        &mut |_| {},
        &cancel,
    );
    assert!(refused.is_err());
    // The list from before no longer describes the library.
    assert!(
        clean_up_everything(
            &mut lib.db,
            &gate,
            &lib.places,
            &list,
            &BTreeSet::new(),
            false,
            &mut |_| {},
            &cancel,
        )
        .is_err()
    );
    assert_eq!(folder_cleanups(lib.db.path()).len(), 1);

    undo_folder_cleanup(&mut lib.db, &lib.places, &runs[0].receipt, &cancel).unwrap();
    assert_eq!(super::super::tests::content_digest(&lib.db), digest_before);

    // With the empty folders too: gone, and back after Undo.
    // The same records again: their receipt is named by the second.
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    let list = look(&lib.db, &lib.places);
    let done = clean_up_everything(
        &mut lib.db,
        &gate,
        &lib.places,
        &list,
        &BTreeSet::new(),
        true,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    assert!(!lib.games.join("kept").join("left empty").exists());
    assert!(lib.games.join("empty").is_dir(), "a system folder may wait");
    undo_folder_cleanup(&mut lib.db, &lib.places, &done.receipt, &cancel).unwrap();
    assert!(lib.games.join("kept").join("left empty").is_dir());
    assert_eq!(super::super::tests::content_digest(&lib.db), digest_before);
}

/// A folder taken out of the settings: nothing proves where its games went,
/// so only a person who chose that folder takes its records off the list.
#[test]
fn records_of_a_removed_game_folder_are_never_certain() {
    let mut lib = reorganised_library();
    let elsewhere = lib.root.join("removed");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("something else"), "x").unwrap();
    let conn = lib.db.connection_for_tests();
    conn.execute(
        "INSERT INTO source_folders (id,path,source_role,removed_from_config_at,first_seen_at,last_seen_in_config_at) \
         SELECT 99,?1,source_role,'t',first_seen_at,last_seen_in_config_at FROM source_folders LIMIT 1",
        [elsewhere.as_os_str().as_bytes()],
    )
    .unwrap();
    let moved = conn
        .execute(
            "UPDATE archives SET source_folder_id=99, \
             absolute_path_cached=CAST(replace(CAST(absolute_path_cached AS TEXT),?1,?2) AS BLOB) \
             WHERE CAST(absolute_path_cached AS TEXT) LIKE '%/gone/lost %'",
            [
                lib.games.to_string_lossy().into_owned(),
                elsewhere.to_string_lossy().into_owned(),
            ],
        )
        .unwrap();
    assert_eq!(moved, 2);
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    // Which drive it was on was never recorded: not offered in this list.
    let list = folder_list(&lib.db, &gate, &lib.places, &cancel, &|_| {}).unwrap();
    let unrecorded = row(&list, &elsewhere);
    assert_eq!(
        (unrecorded.retire_count(), unrecorded.eligible()),
        (0, false)
    );
    assert!(
        unrecorded.why_not.as_ref().unwrap().contains("which drive"),
        "{unrecorded:?}"
    );
    let binding = crate::catalogue_health::SourceRootBinding::inspect(&elsewhere).unwrap();
    lib.db
        .connection_for_tests()
        .execute(
            "INSERT INTO source_scan_bindings (source_folder_id,root_identity_json,generation) \
             VALUES (99,?1,1)",
            [serde_json::to_string(&binding).unwrap()],
        )
        .unwrap();
    let list = folder_list(&lib.db, &gate, &lib.places, &cancel, &|_| {}).unwrap();
    let removed = row(&list, &elsewhere);
    assert_eq!(removed.kind, FolderKind::RemovedFromSettings);
    assert_eq!((removed.retire_count(), removed.certain().count()), (2, 0));
    let totals = list.everything(false, &BTreeSet::new());
    assert_eq!((totals.combine, totals.retire, totals.stays), (1, 0, 5));
    let before = records(&lib.db);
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
    assert_eq!((done.combined, done.retired), (1, 0));
    assert_eq!(records(&lib.db), before - 1);
}

#[test]
fn a_clean_up_stopped_after_its_first_part_is_listed_as_stopped_and_undone_exactly() {
    let mut lib = reorganised_library();
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let digest_before = super::super::tests::content_digest(&lib.db);
    let list = folder_list_everywhere(&lib.db, &gate, &lib.places, &cancel, &|_| {}).unwrap();
    let chosen = everything(&list);
    // Stop as soon as the combine part has done its work.
    let done = clean_up_folders(
        &mut lib.db,
        &gate,
        &lib.places,
        &list,
        &chosen,
        &mut |p| {
            if p.step.starts_with("Combining") && p.done == p.total && p.total > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    )
    .unwrap();
    assert_eq!(
        (done.combined, done.retired, done.folders_removed),
        (1, 0, 0)
    );
    assert!(done.stopped.is_some());
    assert!(lib.games.join("empty").join("inner").is_dir());

    // A restart, then the one Undo.
    let path = lib.db.path().to_path_buf();
    drop(lib.db);
    let mut db = Database::open_or_create(&path).unwrap();
    let runs = folder_cleanups(&path);
    assert_eq!(runs.len(), 1);
    assert!(runs[0].stopped.is_some(), "listed as partly done: {runs:?}");
    let undone = undo_folder_cleanup(
        &mut db,
        &lib.places,
        &runs[0].receipt,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(
        (
            undone.folders_made,
            undone.records_restored,
            undone.records_separated
        ),
        (0, 0, 1)
    );
    assert_eq!(super::super::tests::content_digest(&db), digest_before);
}

#[test]
fn a_folder_whose_storage_is_not_connected_is_shown_and_never_cleaned_up() {
    use std::fs;
    let mut lib = reorganised_library();
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    // A second game folder with a game, scanned, then its whole folder away.
    let other = lib.root.join("usb");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("far away.zip"), "far away").unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![lib.games.clone(), other.clone()],
        mount_root: lib.root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut lib.db, &config, "third").unwrap();
    fs::rename(&other, lib.root.join("usb-unplugged")).unwrap();
    let places = Places {
        library_roots: vec![lib.games.clone(), other.clone()],
        ..lib.places.clone()
    };
    let list = folder_list_everywhere(&lib.db, &gate, &places, &cancel, &|_| {}).unwrap();
    // Its game is one the library has now, so it is no old record; that the
    // folder is away is still said.
    assert_eq!(list.everything(true, &BTreeSet::new()).not_connected, 0);
    assert_eq!(list.not_there, [other.clone()]);
    let away: Vec<&FolderRow> = list
        .rows
        .iter()
        .filter(|row| row.folder.starts_with(&other))
        .collect();
    assert!(!away.is_empty(), "the away folder is shown: {list:#?}");
    let games = |count: fn(&FolderRow) -> usize| away.iter().map(|row| count(row)).sum::<usize>();
    assert_eq!((games(|row| row.records), games(|row| row.current)), (1, 1));
    for row in &away {
        assert!(!row.eligible(), "{row:?}");
        assert!(row.kind != FolderKind::Gone && row.kind != FolderKind::GamesMissing);
    }
    let before = records(&lib.db);
    let chosen: BTreeSet<String> = away.iter().map(|row| row.key.clone()).collect();
    assert!(
        clean_up_folders(
            &mut lib.db,
            &gate,
            &places,
            &list,
            &chosen,
            &mut |_| {},
            &cancel
        )
        .is_err()
    );
    assert_eq!(records(&lib.db), before);
}

/// Undo never says it put something back that it could not: a part whose own
/// record is gone stops Undo with an error, and History keeps the clean-up.
#[test]
fn undo_without_a_parts_record_fails_and_the_clean_up_stays_in_history() {
    let mut lib = reorganised_library();
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let list = folder_list_everywhere(&lib.db, &gate, &lib.places, &cancel, &|_| {}).unwrap();
    let chosen = everything(&list);
    clean_up_folders(
        &mut lib.db,
        &gate,
        &lib.places,
        &list,
        &chosen,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    let path = lib.db.path().to_path_buf();
    // The combine's own receipt goes missing.
    for run in super::super::combine_runs(&path) {
        fs::remove_file(&run.receipt).unwrap();
    }
    let runs = folder_cleanups(&path);
    let error = undo_folder_cleanup(&mut lib.db, &lib.places, &runs[0].receipt, &cancel)
        .unwrap_err()
        .to_string();
    assert!(error.contains("cannot be found"), "{error}");
    assert!(
        !folder_cleanups(&path)[0].undone,
        "still offered in History"
    );
}

/// Empty folders that cannot be made again (a file now stands where one of
/// them was) are named, and the clean-up stays open for another try.
#[test]
fn undo_names_empty_folders_it_could_not_make_again() {
    let mut lib = reorganised_library();
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let list = folder_list_everywhere(&lib.db, &gate, &lib.places, &cancel, &|_| {}).unwrap();
    let chosen: BTreeSet<String> = list
        .rows
        .iter()
        .filter(|row| row.is_empty_folder() && row.eligible())
        .map(|row| row.key.clone())
        .collect();
    assert_eq!(chosen.len(), 2);
    let done = clean_up_folders(
        &mut lib.db,
        &gate,
        &lib.places,
        &list,
        &chosen,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!(done.folders_removed, 2);
    fs::write(lib.games.join("empty"), b"a file where the folder was").unwrap();
    let error = undo_folder_cleanup(&mut lib.db, &lib.places, &done.receipt, &cancel)
        .unwrap_err()
        .to_string();
    assert!(error.contains("could not be made again"), "{error}");
    assert!(error.contains("records were put back"), "{error}");
    assert!(!folder_cleanups(lib.db.path())[0].undone);
    // With the file moved away, Undo is offered again and finishes.
    fs::remove_file(lib.games.join("empty")).unwrap();
    undo_folder_cleanup(&mut lib.db, &lib.places, &done.receipt, &cancel).unwrap();
    assert!(folder_cleanups(lib.db.path())[0].undone);
}

/// A recreated folder the person deleted afterwards never holds back the
/// records of the same clean-up.
#[test]
fn a_folder_deleted_after_undo_never_holds_back_the_records() {
    let mut lib = reorganised_library();
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let before = super::super::tests::content_digest(&lib.db);
    let list = folder_list_everywhere(&lib.db, &gate, &lib.places, &cancel, &|_| {}).unwrap();
    let chosen: BTreeSet<String> = list
        .rows
        .iter()
        .filter(|row| row.eligible())
        .map(|row| row.key.clone())
        .collect();
    let done = clean_up_folders(
        &mut lib.db,
        &gate,
        &lib.places,
        &list,
        &chosen,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    assert!(
        done.folders_removed > 0 && done.retired > 0,
        "removed {} retired {} stopped {:?} left {:?}; rows {:?}",
        done.folders_removed,
        done.retired,
        done.stopped,
        done.folders_left,
        list.rows
            .iter()
            .map(|row| (
                row.folder.display().to_string(),
                row.kind.words(),
                row.why_not.clone()
            ))
            .collect::<Vec<_>>()
    );
    // The folders' own Undo ran (from Repair), then the person deleted one.
    let id = folder_cleanups(lib.db.path())[0].receipt.clone();
    let removal = empty_folders::removals(&lib.places.journal_dir)
        .into_iter()
        .next()
        .unwrap();
    empty_folders::undo(&lib.places.journal_dir, &removal.id).unwrap();
    fs::remove_dir(&removal.folders[0].path).unwrap();
    let error = undo_folder_cleanup(&mut lib.db, &lib.places, &id, &cancel)
        .unwrap_err()
        .to_string();
    assert!(error.contains("records were put back"), "{error}");
    assert_eq!(super::super::tests::content_digest(&lib.db), before);
}

/// After a scan, EmuWiz combines by itself the proven moves that scan
/// changed, and nothing else: the games moved by hand (name and size only)
/// and the deleted ones stay for the person's clean-up. One History entry
/// marked automatic, one Undo. A second run finds nothing to do.
#[test]
fn proven_moves_are_combined_by_themselves_after_a_scan_and_nothing_uncertain() {
    let mut lib = reorganised_library();
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let digest_before = super::super::tests::content_digest(&lib.db);
    // The fixture's last scan.
    let since = lib.db.last_scan_run_id_for_tests();
    let done = reconcile_proven_moves_after_scan(&mut lib.db, &gate, &lib.places, since, &cancel)
        .unwrap()
        .expect("the game EmuWiz renamed is combined");
    assert_eq!(
        (done.combined, done.retired, done.folders_removed),
        (1, 0, 0)
    );
    assert_eq!(done.stopped, None);
    assert_eq!(records(&lib.db), 16);
    let runs = folder_cleanups(lib.db.path());
    assert_eq!(runs.len(), 1);
    assert!(runs[0].automatic);
    // No full copy of the library: the receipt alone undoes it.
    assert!(folder_cleanup_backups(lib.db.path()).is_empty());
    let combined = crate::library_cleanup::combine_runs(lib.db.path());
    assert_eq!(combined.len(), 1);
    assert_eq!(combined[0].backup, None);
    assert!(combined[0].part_of.is_some());
    let library_dir = lib.db.path().parent().unwrap().to_path_buf();
    assert!(
        !fs::read_dir(&library_dir)
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().contains("backup")),
        "no backup file beside the library"
    );
    // The uncertain ones are still offered to the person.
    let list = folder_list_everywhere(&lib.db, &gate, &lib.places, &cancel, &|_| {}).unwrap();
    assert_eq!(row(&list, &lib.games.join("old-name")).retire_count(), 3);
    assert_eq!(row(&list, &lib.games.join("gone")).retire_count(), 2);
    // Nothing more to do.
    assert!(
        reconcile_proven_moves_after_scan(&mut lib.db, &gate, &lib.places, since, &cancel)
            .unwrap()
            .is_none()
    );
    // A scan that added nothing: nothing to do.
    undo_folder_cleanup(&mut lib.db, &lib.places, &runs[0].receipt, &cancel).unwrap();
    assert_eq!(super::super::tests::content_digest(&lib.db), digest_before);
    assert!(
        reconcile_proven_moves_after_scan(&mut lib.db, &gate, &lib.places, since + 1000, &cancel)
            .unwrap()
            .is_none(),
        "only what the scan changed is looked at"
    );
}

/// A copy that existed beside the old file (both seen in one scan) is a
/// separate copy whose twin was deleted, not a move: never combined, even
/// when EmuWiz's rename history names it.
/// EmuWiz closed while an automatic run was combining: its receipt still
/// says the part was only planned. History shows what was really combined
/// (from the combine's own receipt) and that it did not finish, never the
/// planned zero.
#[test]
fn history_says_what_an_interrupted_automatic_run_really_did() {
    let mut lib = reorganised_library();
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let since = lib.db.last_scan_run_id_for_tests();
    let done = reconcile_proven_moves_after_scan(&mut lib.db, &gate, &lib.places, since, &cancel)
        .unwrap()
        .unwrap();
    assert_eq!(done.combined, 1);
    // The receipt as a crash during the combine part leaves it.
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&done.receipt).unwrap()).unwrap();
    json["combine"] = serde_json::json!(["planned", null, 0]);
    json["stopped"] = serde_json::Value::Null;
    std::fs::write(&done.receipt, serde_json::to_vec(&json).unwrap()).unwrap();

    let runs = folder_cleanups(lib.db.path());
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].combined, 1, "what the combine part really did");
    assert!(
        runs[0]
            .stopped
            .as_deref()
            .is_some_and(|why| why.contains("did not finish")),
        "{:?}",
        runs[0].stopped
    );
}

#[test]
fn a_separate_copy_is_never_combined_as_a_move() {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    fs::create_dir_all(&games).unwrap();
    let (old, copy) = (games.join("pacman.zip"), games.join("Pac-Man (World).zip"));
    fs::write(&old, "a game").unwrap();
    fs::write(&copy, "a game").unwrap();
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![games.clone()],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "first").unwrap();
    fs::remove_file(&old).unwrap();
    scan_and_persist(&mut db, &config, "second").unwrap();
    let journals = root.join(RENAME_TRANSACTIONS_DIRECTORY);
    let record: crate::dat::rename_apply::model::RenameTransaction =
        serde_json::from_value(serde_json::json!({
            "transaction_id": "1-0", "plan_generation": 0, "created_at_unix": 1,
            "source_scan_root": games, "state": "applied",
            "entries": [{
                "source_path": old, "destination_path": copy,
                "original_basename": "pacman.zip", "proposed_basename": "Pac-Man (World).zip",
                "identity": {"size_bytes": 6, "modified_unix": fs::metadata(&copy).unwrap().mtime(), "kind": "regular_file"},
                "state": "applied"
            }]
        }))
        .unwrap();
    write_journal(&journals, &record).unwrap();
    let places = Places {
        library_roots: vec![games.clone()],
        protected: Vec::new(),
        journal_dir: journals,
    };
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let last_scan = db.last_scan_run_id_for_tests();
    assert!(
        reconcile_proven_moves_after_scan(&mut db, &gate, &places, last_scan, &cancel)
            .unwrap()
            .is_none()
    );
    assert_eq!(records(&db), 2);
    let list = folder_list_everywhere(&db, &gate, &places, &cancel, &|_| {}).unwrap();
    assert!(
        list.rows.iter().all(|row| row.combine_count() == 0),
        "{list:#?}"
    );
}

/// By default the look for empty folders goes only into the folders games
/// left, so it is quick on a large library; the whole walk is a choice.
#[test]
fn empty_folders_are_looked_for_where_games_left_unless_everything_is_asked_for() {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    fs::create_dir_all(games.join("left").join("sub")).unwrap();
    fs::create_dir_all(games.join("new")).unwrap();
    fs::write(games.join("left").join("sub").join("a game.zip"), "a game").unwrap();
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![games.clone()],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "first").unwrap();
    fs::rename(
        games.join("left").join("sub").join("a game.zip"),
        games.join("new").join("a game.zip"),
    )
    .unwrap();
    fs::create_dir_all(games.join("never-held-games").join("inner")).unwrap();
    scan_and_persist(&mut db, &config, "second").unwrap();
    let places = Places {
        library_roots: vec![games.clone()],
        protected: Vec::new(),
        journal_dir: root.join(RENAME_TRANSACTIONS_DIRECTORY),
    };
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let empties = |list: &FolderList| -> Vec<PathBuf> {
        list.rows
            .iter()
            .filter(|row| row.is_empty_folder())
            .map(|row| row.folder.clone())
            .collect()
    };
    let quick = folder_list(&db, &gate, &places, &cancel, &|_| {}).unwrap();
    assert!(!quick.looked_everywhere);
    // The folder the game left, and the one around it (left empty by it).
    assert_eq!(quick.folders_to_look_in, 2, "{quick:#?}");
    assert!(
        empties(&quick).contains(&games.join("left").join("sub")),
        "{quick:#?}"
    );
    assert!(empties(&quick).contains(&games.join("left")), "{quick:#?}");
    assert!(
        !empties(&quick)
            .iter()
            .any(|folder| folder.starts_with(games.join("never-held-games"))),
        "only folders games left are looked in"
    );
    let whole = folder_list_everywhere(&db, &gate, &places, &cancel, &|_| {}).unwrap();
    assert!(whole.looked_everywhere);
    assert!(
        empties(&whole)
            .iter()
            .any(|folder| folder.starts_with(games.join("never-held-games")))
    );
}

/// A whole folder of games gone at once from a drive that is connected and
/// readable is a reorganisation, not storage that is away: the folder
/// clean-up offers it (choosing it confirms the games are gone), cleans it
/// up with a backup of its own, and one Undo puts it back.
#[test]
fn a_folder_gone_at_once_from_a_connected_drive_can_be_cleaned_up_and_undone() {
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    fs::create_dir_all(games.join("moved-away")).unwrap();
    // Seven games stay: the six that go are a whole folder, not most of the
    // library (that would look like a drive taken away, and is held).
    stays(&games, 7);
    for number in 0..6 {
        fs::write(
            games.join("moved-away").join(format!("title {number}.zip")),
            format!("title {number}"),
        )
        .unwrap();
    }
    let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![games.clone()],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "first").unwrap();
    for number in 0..6 {
        fs::remove_file(games.join("moved-away").join(format!("title {number}.zip"))).unwrap();
    }
    fs::remove_dir(games.join("moved-away")).unwrap();
    scan_and_persist(&mut db, &config, "second").unwrap();
    let places = Places {
        library_roots: vec![games.clone()],
        protected: Vec::new(),
        journal_dir: root.join(RENAME_TRANSACTIONS_DIRECTORY),
    };
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let before = super::super::tests::content_digest(&db);
    let list = folder_list(&db, &gate, &places, &cancel, &|_| {}).unwrap();
    let gone = row(&list, &games.join("moved-away"));
    assert!(
        gone.eligible(),
        "kind {:?} why_not {:?} records {} retire {} kept {:?}",
        gone.kind,
        gone.why_not,
        gone.records,
        gone.retire_count(),
        gone.kept.iter().map(|k| k.why.clone()).collect::<Vec<_>>()
    );
    assert!(
        !matches!(gone.kind, FolderKind::NotConnected(_)),
        "a folder gone from a connected drive is not storage that is away: {gone:#?}"
    );
    assert_eq!(gone.retire_count(), 6);
    // All six left at once: the confirmation says so.
    assert_eq!(gone.retired_whole_folder_loss, 6, "{:?}", gone.why_not);
    // Cleaning up everything certain leaves them for the person.
    let totals = list.everything(true, &BTreeSet::new());
    assert_eq!((totals.records(), totals.stays), (0, 6));
    let chosen = BTreeSet::from([gone.key.clone()]);
    let done = clean_up_folders(
        &mut db,
        &gate,
        &places,
        &list,
        &chosen,
        &mut |_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!((done.retired, done.stopped.clone()), (6, None));
    assert_eq!(records(&db), 7);
    assert_eq!(
        folder_cleanup_backups(db.path()).len(),
        1,
        "one backup of its own"
    );
    undo_folder_cleanup(&mut db, &places, &done.receipt, &cancel).unwrap();
    assert_eq!(super::super::tests::content_digest(&db), before);
}

#[test]
fn a_folder_spread_over_many_places_names_none_of_them() {
    use std::collections::BTreeMap;
    let spread: BTreeMap<PathBuf, usize> = [
        (PathBuf::from("/g/nes"), 40),
        (PathBuf::from("/g/snes"), 35),
        (PathBuf::from("/g/gba"), 30),
    ]
    .into();
    assert_eq!(super::main_destination(&spread), None);
    let mostly: BTreeMap<PathBuf, usize> =
        [(PathBuf::from("/g/nes"), 40), (PathBuf::from("/g/snes"), 3)].into();
    assert_eq!(
        super::main_destination(&mostly),
        Some(PathBuf::from("/g/nes"))
    );
    assert_eq!(super::main_destination(&BTreeMap::new()), None);
}

/// EmuWiz's own combining after a scan gives the moved game's new record the
/// title the person set on it, and its Undo puts both titles back.
#[test]
fn combining_after_a_scan_keeps_the_title_the_person_gave_the_moved_game() {
    use crate::database::library_titles::{TitleOrigin, TitleRequest};
    let mut lib = reorganised_library();
    let (cancel, gate) = (AtomicBool::new(false), PathGate::new());
    let kept = lib.games.join("kept");
    let (old_path, new_path) = (kept.join("pacman.zip"), kept.join("Pac-Man (World).zip"));
    let id =
        |db: &Database, path: &Path| db.find_archive_id_by_absolute_path(path).unwrap().unwrap();
    let title = |db: &Database, id: i64| -> String {
        db.connection_for_tests()
            .query_row("SELECT display_name FROM archives WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .unwrap()
    };
    let (old, twin) = (id(&lib.db, &old_path), id(&lib.db, &new_path));
    let derived = title(&lib.db, twin);
    let seen = title(&lib.db, old);
    let receipts = lib.root.join("title-changes");
    let done = lib
        .db
        .apply_title_changes(
            &receipts,
            &[TitleRequest {
                path: old_path.clone(),
                seen_title: seen,
                new_title: "My Pac-Man".into(),
                origin: TitleOrigin::Manual,
            }],
        )
        .unwrap();
    assert_eq!(done.changed, 1, "{:?}", done.skipped);
    let since = lib.db.last_scan_run_id_for_tests();
    let done = reconcile_proven_moves_after_scan(&mut lib.db, &gate, &lib.places, since, &cancel)
        .unwrap()
        .expect("the game EmuWiz renamed is combined");
    assert_eq!(done.combined, 1);
    assert_eq!(title(&lib.db, twin), "My Pac-Man");

    let runs = folder_cleanups(lib.db.path());
    undo_folder_cleanup(&mut lib.db, &lib.places, &runs[0].receipt, &cancel).unwrap();
    assert_eq!(title(&lib.db, old), "My Pac-Man");
    assert_eq!(title(&lib.db, twin), derived);
}
