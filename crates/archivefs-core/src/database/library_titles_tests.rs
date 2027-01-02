use std::fs;
use std::path::PathBuf;

use super::*;
use crate::{Config, scan_and_persist};

struct Fixture {
    temp: tempfile::TempDir,
    config: Config,
    database: Database,
    games: Vec<PathBuf>,
}

fn fixture() -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("gba");
    fs::create_dir(&source).unwrap();
    let games: Vec<PathBuf> = ["one.gba", "two.gba"]
        .iter()
        .map(|name| source.join(name))
        .collect();
    for game in &games {
        fs::write(game, b"game bytes").unwrap();
    }
    let config = Config {
        source_folders: vec![source],
        mount_root: temp.path().join("mount"),
        ratarmount_bin: "ratarmount".to_string(),
        master_rom_root: None,
        configured_source_roots: None,
    };
    let mut database = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    scan_and_persist(&mut database, &config, "test").unwrap();
    Fixture {
        temp,
        config,
        database,
        games,
    }
}

impl Fixture {
    fn title(&self, game: usize) -> String {
        self.database
            .load_archives()
            .unwrap()
            .into_iter()
            .find(|archive| archive.absolute_path == self.games[game])
            .unwrap()
            .display_name
    }

    fn request(&self, game: usize, new_title: &str) -> TitleRequest {
        TitleRequest {
            path: self.games[game].clone(),
            seen_title: self.title(game),
            new_title: new_title.into(),
            origin: TitleOrigin::Manual,
        }
    }
}

#[test]
fn titles_change_without_touching_files_survive_a_rescan_and_undo() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    let requests = [f.request(0, "Advance Wars (USA)"), f.request(1, "Two")];
    let applied = f
        .database
        .apply_title_changes(&receipts, &requests)
        .unwrap();
    assert_eq!(applied.changed, 2);
    assert!(
        f.games
            .iter()
            .all(|game| fs::read(game).unwrap() == b"game bytes")
    );
    scan_and_persist(&mut f.database, &f.config, "test").unwrap();
    assert_eq!(f.title(0), "Advance Wars (USA)");

    let id = applied.receipt_id.unwrap();
    let undone = f.database.undo_title_changes(&receipts, &id).unwrap();
    assert_eq!((undone.restored, undone.kept), (2, 0));
    assert_eq!((f.title(0), f.title(1)), ("one".into(), "two".into()));
    assert_eq!(title_receipts(&receipts)[0].state, TitleState::Undone);
    assert!(f.database.undo_title_changes(&receipts, &id).is_err());
}

#[test]
fn a_title_changed_since_is_never_overwritten() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    let stale = f.request(0, "First");
    let first = f
        .database
        .apply_title_changes(&receipts, std::slice::from_ref(&stale))
        .unwrap();
    let mut again = stale;
    again.new_title = "Stale".into();
    let second = f.database.apply_title_changes(&receipts, &[again]).unwrap();
    assert_eq!((second.changed, second.skipped.len()), (0, 1));
    assert!(second.receipt_id.is_none());

    let newer = f.request(0, "Newer");
    f.database.apply_title_changes(&receipts, &[newer]).unwrap();
    let undone = f
        .database
        .undo_title_changes(&receipts, &first.receipt_id.unwrap())
        .unwrap();
    assert_eq!((undone.restored, undone.kept), (0, 1));
    assert_eq!(f.title(0), "Newer");
}

#[test]
fn empty_and_multi_line_titles_are_refused() {
    assert!(clean_new_title("   ").is_err());
    assert!(clean_new_title("a\nb").is_err());
    assert_eq!(clean_new_title("  Dr. Mario  ").unwrap(), "Dr. Mario");
}

/// Bulk title change and Undo over every game under an archive-mount folder
/// in a COPY of a real library: `EMUWIZ_TITLES_BENCH_DB=<copy> ... --ignored`.
#[test]
#[ignore]
fn bench_titles_on_a_copied_library() {
    let Ok(path) = std::env::var("EMUWIZ_TITLES_BENCH_DB") else {
        return;
    };
    let mut database = Database::open_existing(&path).unwrap();
    let requests: Vec<TitleRequest> = database
        .load_archives()
        .unwrap()
        .into_iter()
        .filter(|a| a.absolute_path.to_string_lossy().contains("/ratarmount/"))
        .map(|a| TitleRequest {
            path: a.absolute_path,
            new_title: format!("{} (retitled)", a.display_name),
            seen_title: a.display_name,
            origin: TitleOrigin::Manual,
        })
        .collect();
    let receipts = tempfile::tempdir().unwrap();
    let start = std::time::Instant::now();
    let applied = database
        .apply_title_changes(receipts.path(), &requests)
        .unwrap();
    eprintln!(
        "BENCH asked {} changed {} skipped {} apply {:.1}s",
        requests.len(),
        applied.changed,
        applied.skipped.len(),
        start.elapsed().as_secs_f64()
    );
    let start = std::time::Instant::now();
    let undone = database
        .undo_title_changes(receipts.path(), &applied.receipt_id.unwrap())
        .unwrap();
    eprintln!(
        "BENCH restored {} kept {} undo {:.1}s",
        undone.restored,
        undone.kept,
        start.elapsed().as_secs_f64()
    );
}

/// ORACLE FINDINGS 19.2: a title change whose library write is refused (the
/// library busy) leaves no receipt the page would list as "is now" with an
/// Undo, the title as it was, and plain words.
#[test]
fn a_refused_title_write_leaves_no_receipt_and_says_nothing_changed() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    let before = f.title(0);
    f.database
        .connection
        .execute_batch(
            "CREATE TRIGGER refuse_titles BEFORE UPDATE OF display_name ON archives \
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;",
        )
        .unwrap();
    let refused = f
        .database
        .apply_title_changes(&receipts, &[f.request(0, "Advance Wars (USA)")])
        .expect_err("the write is refused");
    assert!(
        refused.starts_with("EmuWiz is saving something else in your library right now."),
        "{refused}"
    );
    assert!(refused.contains("Nothing was changed."), "{refused}");
    assert_eq!(f.title(0), before);
    assert!(
        title_receipts(&receipts)
            .iter()
            .all(|receipt| receipt.state == TitleState::Undone),
        "no receipt to list as done: {:?}",
        title_receipts(&receipts)
    );
}

/// A receipt left Applying is marked applied only when the library shows
/// its change; one whose change never reached the library stays unlisted.
#[test]
fn an_applying_receipt_is_settled_from_the_library() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    let applied = f
        .database
        .apply_title_changes(&receipts, &[f.request(0, "Changed")])
        .unwrap();
    let id = applied.receipt_id.unwrap();
    let mut left = title_receipts(&receipts).remove(0);
    left.state = TitleState::Applying;
    save_receipt(&receipts, &left).unwrap();
    // A second receipt that never reached the library.
    let mut never = left.clone();
    never.id = "titles-never".into();
    never.changes[0].old_title = "Changed".into();
    never.changes[0].new_title = "Never written".into();
    save_receipt(&receipts, &never).unwrap();
    f.database
        .apply_title_changes(&receipts, &[f.request(1, "Two again")])
        .unwrap();
    let all = title_receipts(&receipts);
    let state = |id: &str| all.iter().find(|r| r.id == id).unwrap().state;
    assert_eq!(state(&id), TitleState::Applied);
    // Its title is verifiably still the old one: nothing to undo, so it goes.
    assert!(all.iter().all(|r| r.id != "titles-never"), "{all:?}");
}

#[test]
fn a_friendly_title_on_a_laserdisc_arcade_game_changes_nothing_a_launch_keys_off() {
    // Launch (the set name MAME is given and the ROM search path), artwork and
    // metadata (`GameKey`, from the content hash or the path) and saves all
    // key off the file and the set name, never off the library title.
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("daphne");
    fs::create_dir(&source).unwrap();
    let game = source.join("cliffhgr.zip");
    fs::write(&game, b"set bytes").unwrap();
    let config = Config {
        source_folders: vec![source.clone()],
        mount_root: temp.path().join("mount"),
        ratarmount_bin: "ratarmount".to_string(),
        master_rom_root: None,
        configured_source_roots: None,
    };
    let mut database = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    scan_and_persist(&mut database, &config, "test").unwrap();
    let row = |database: &Database| {
        database
            .load_archives()
            .unwrap()
            .into_iter()
            .find(|archive| archive.absolute_path == game)
            .unwrap()
    };
    let before = row(&database);
    let key_before = crate::metadata_engine::evidence::GameKey::from_path(&before.absolute_path);
    let request = TitleRequest {
        path: game.clone(),
        seen_title: before.display_name.clone(),
        new_title: "Cliff Hanger".into(),
        origin: TitleOrigin::Manual,
    };
    let applied = database
        .apply_title_changes(&temp.path().join("receipts"), &[request])
        .unwrap();
    assert_eq!(applied.changed, 1);
    scan_and_persist(&mut database, &config, "test").unwrap();
    let after = row(&database);
    assert_eq!(after.display_name, "Cliff Hanger");
    assert_ne!(after.display_name, before.display_name);
    assert_eq!(after.absolute_path, before.absolute_path, "the file");
    assert_eq!(
        crate::metadata_engine::evidence::GameKey::from_path(&after.absolute_path),
        key_before,
        "the artwork and metadata key"
    );
    assert_eq!(
        after
            .absolute_path
            .file_stem()
            .and_then(|stem| stem.to_str()),
        Some("cliffhgr"),
        "the set name a launch and the saves use"
    );
    assert_eq!(fs::read(&game).unwrap(), b"set bytes");
}

/// An Undo that cannot be remembered is not done: the titles stay, and it
/// says so.
#[test]
fn an_undo_that_cannot_be_noted_puts_nothing_back() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    let done = f
        .database
        .apply_title_changes(&receipts, &[f.request(0, "Changed")])
        .unwrap();
    let mut receipt = title_receipts(&receipts).remove(0);
    assert_eq!(done.receipt_id.as_deref(), Some(receipt.id.as_str()));
    // Its own file cannot be written again: a file stands where a folder is
    // needed.
    fs::write(receipts.join("blocked"), b"").unwrap();
    let file = receipt_path(&receipts, &receipt.id);
    receipt.id = "blocked/titles".into();
    fs::write(&file, serde_json::to_string(&receipt).unwrap()).unwrap();
    let why = f
        .database
        .undo_title_changes(&receipts, "blocked/titles")
        .unwrap_err();
    assert!(why.starts_with("Nothing was put back."), "{why}");
    assert_eq!(f.title(0), "Changed");
    assert_eq!(title_receipts(&receipts)[0].state, TitleState::Applied);
}

/// EmuWiz was closed after an Undo was noted and before the old titles were
/// saved: it is finished later, but never over a title set since.
#[test]
fn an_undo_that_was_cut_off_is_finished_and_overwrites_nothing_newer() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    let before = f.title(0);
    f.database
        .apply_title_changes(
            &receipts,
            &[f.request(0, "New One"), f.request(1, "New Two")],
        )
        .unwrap();
    let mut noted = title_receipts(&receipts).remove(0);
    // Meanwhile somebody set the second title once more.
    f.database
        .apply_title_changes(&receipts, &[f.request(1, "Mine")])
        .unwrap();
    noted.state = TitleState::Undone;
    noted.unfinished = true;
    save_receipt(&receipts, &noted).unwrap();

    assert_eq!(f.database.settle_title_receipts(&receipts).put_back, 1);
    assert_eq!((f.title(0), f.title(1)), (before, "Mine".into()));
    let of = |id: &str| {
        let all = title_receipts(&receipts);
        all.into_iter().find(|receipt| receipt.id == id).unwrap()
    };
    assert_eq!(of(&noted.id).state, TitleState::Undone);
    assert!(!of(&noted.id).unfinished);
    assert_eq!(
        f.database.settle_title_receipts(&receipts),
        TitlesSettled::default(),
        "once"
    );
}

/// Every title a portion of its own, and time for others in between.
const ONE_BY_ONE: Portion = Portion {
    least: 1,
    time: Duration::ZERO,
    pause: Duration::from_millis(150),
};

fn cut_at(f: &Fixture, title: &str) {
    f.database
        .connection
        .execute_batch(&format!(
            "CREATE TEMP TRIGGER cut BEFORE UPDATE OF display_name ON archives \
             WHEN NEW.display_name = '{title}' \
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END;"
        ))
        .unwrap();
}

fn go_on(f: &Fixture) {
    let drop = "DROP TRIGGER cut";
    f.database.connection.execute_batch(drop).unwrap();
}

/// A change written in portions and cut off between two of them: one record,
/// which an earlier version lists as done, and the next look finishes it. One
/// Undo then puts all of it back.
#[test]
fn a_change_cut_off_between_two_portions_is_finished_and_has_one_undo() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    let before = (f.title(0), f.title(1));
    let requests = [f.request(0, "New One"), f.request(1, "New Two")];
    cut_at(&f, "New Two");
    let applied = f
        .database
        .change_titles_in(&receipts, &requests, Some("Arcade"), ONE_BY_ONE)
        .unwrap();
    assert_eq!((applied.changed, applied.skipped.len()), (1, 1));
    assert_eq!(
        (f.title(0), f.title(1)),
        ("New One".into(), before.1.clone())
    );
    let all = title_receipts(&receipts);
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].state, all[0].unfinished),
        (TitleState::Applied, true)
    );
    assert_eq!(all[0].changes.len(), 2);

    go_on(&f);
    assert_eq!(
        f.database.settle_title_receipts(&receipts).set,
        [(Some("Arcade".to_string()), 1)]
    );
    assert_eq!(
        (f.title(0), f.title(1)),
        ("New One".into(), "New Two".into())
    );
    let all = title_receipts(&receipts);
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].state, all[0].unfinished),
        (TitleState::Applied, false)
    );

    // The Undo, cut off in the same way, is finished as well.
    cut_at(&f, &before.1);
    let why = f
        .database
        .undo_title_changes_in(&receipts, &all[0].id, ONE_BY_ONE)
        .unwrap_err();
    assert!(why.starts_with("1 of 2 titles are put back."), "{why}");
    go_on(&f);
    assert_eq!(f.database.settle_title_receipts(&receipts).put_back, 1);
    assert_eq!((f.title(0), f.title(1)), before);
    let all = title_receipts(&receipts);
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].state, all[0].unfinished),
        (TitleState::Undone, false)
    );
}

/// Cut off before its first portion, a change is forgotten, not finished.
#[test]
fn a_change_cut_off_before_its_first_portion_is_forgotten() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    let before = (f.title(0), f.title(1));
    let requests = [f.request(0, "New One"), f.request(1, "New Two")];
    f.database
        .change_titles_in(&receipts, &requests, Some("Arcade"), ONE_BY_ONE)
        .unwrap();
    let mut noted = title_receipts(&receipts).remove(0);
    f.database
        .undo_title_changes_in(&receipts, &noted.id, ONE_BY_ONE)
        .unwrap();
    noted.state = TitleState::Applying;
    noted.unfinished = true;
    save_receipt(&receipts, &noted).unwrap();
    assert_eq!(
        f.database.settle_title_receipts(&receipts),
        TitlesSettled::default()
    );
    assert_eq!((f.title(0), f.title(1)), before);
    assert!(title_receipts(&receipts).is_empty());
}

/// Another save that waits gets its turn between two portions.
#[test]
fn another_save_gets_in_between_two_portions() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    let requests = [f.request(0, "New One"), f.request(1, "New Two")];
    let path = f.temp.path().join("library.sqlite3");
    let (begun, wait) = std::sync::mpsc::channel();
    let other = std::thread::spawn(move || {
        let connection = rusqlite::Connection::open(path).unwrap();
        connection.busy_timeout(Duration::from_secs(5)).unwrap();
        wait.recv().unwrap();
        // The title the first portion set, and the one the second will set.
        let second = |connection: &rusqlite::Connection| -> String {
            connection
                .query_row(
                    "SELECT display_name FROM archives WHERE relative_path = CAST('two.gba' AS BLOB)",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        connection.execute_batch("BEGIN IMMEDIATE").unwrap();
        let seen = second(&connection);
        connection.execute_batch("COMMIT").unwrap();
        seen
    });
    let writes: Vec<TitleChange> = requests
        .iter()
        .map(|request| TitleChange {
            archive_id: f
                .database
                .find_archive_id_by_absolute_path(&request.path)
                .unwrap()
                .unwrap(),
            path: request.path.clone(),
            old_title: request.seen_title.clone(),
            old_search: search_form(&request.seen_title),
            new_title: request.new_title.clone(),
            origin: TitleOrigin::Manual,
        })
        .collect();
    let old_second = f.title(1);
    let writes: Vec<_> = writes.iter().map(TitleWrite::forward).collect();
    let slow = Portion {
        pause: Duration::from_secs(2),
        ..ONE_BY_ONE
    };
    let changed = f.database.write_titles(&writes, slow, || {
        begun.send(()).unwrap();
    });
    assert!(matches!(changed, Ok(2)));
    assert_eq!(
        other.join().unwrap(),
        old_second,
        "before the second portion"
    );
    assert_eq!(f.title(1), "New Two");
    assert!(title_receipts(&receipts).is_empty());
}

/// A damaged record is set aside, not deleted, and no other one is touched.
#[test]
fn a_damaged_record_is_set_aside_and_kept() {
    let mut f = fixture();
    let receipts = f.temp.path().join("receipts");
    f.database
        .apply_title_changes(&receipts, &[f.request(0, "Changed")])
        .unwrap();
    for _ in 0..2 {
        let broken = receipts.join("titles-1.json");
        fs::write(&broken, "{ cut off").unwrap();
        assert_eq!(damaged_title_records(&receipts), [broken]);
        assert_eq!(set_damaged_title_records_aside(&receipts), Ok(1));
        assert!(all_title_receipts(&receipts).1, "all can be read again");
    }
    for kept in ["titles-1.json.damaged", "titles-1.json.damaged-1"] {
        let text = fs::read_to_string(receipts.join(kept)).unwrap();
        assert_eq!(text, "{ cut off");
    }
    assert_eq!(title_receipts(&receipts).len(), 1);
}
