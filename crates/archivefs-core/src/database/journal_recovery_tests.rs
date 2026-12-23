//! Copy-first recovery from an interrupted write: what prepare may touch,
//! what apply requires, and what a kill during either leaves behind.

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use super::Database;
use super::journal_recovery::{
    JournalRecoveryCheck, JournalRecoveryState, apply_journal_recovery, check_journal_recovery,
    prepare_journal_recovery, read_journal_recovery_receipt,
};

const ROWS: usize = 400;

fn journal_of(database: &Path) -> PathBuf {
    let mut name = database.as_os_str().to_os_string();
    name.push("-journal");
    PathBuf::from(name)
}

/// Creates a current-schema library at `live` and leaves a write open on
/// it that has already reached the database file: the journal holds the
/// pages it replaced and has a live header. Dropping the connection rolls
/// the write back.
fn cut_off_write(live: &Path) -> Connection {
    drop(Database::open_or_create(live).unwrap());
    let mut connection = Connection::open(live).unwrap();
    connection
        .execute(
            "INSERT INTO source_folders(id,path,first_seen_at,last_seen_in_config_at) VALUES(1,x'2f726f6d73','now','now')",
            [],
        )
        .unwrap();
    let tx = connection.transaction().unwrap();
    for id in 1..=ROWS as i64 {
        let name = format!("game-{id:04}-{}", "x".repeat(600));
        tx.execute("INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,first_seen_at,last_seen_at,created_at,updated_at) VALUES(?1,1,?2,?2,?2,'direct_game_image',?3,'committed','now','now','now','now')", rusqlite::params![id, format!("g{id}").as_bytes(), name]).unwrap();
    }
    tx.commit().unwrap();
    // A small page cache makes the transaction write to the database file
    // before it commits, which is when SQLite makes the journal live.
    connection
        .execute_batch(
            "PRAGMA cache_size=5; BEGIN;
             UPDATE archives SET normalized_name = 'never committed', display_name = hex(randomblob(300));",
        )
        .unwrap();
    let journal = journal_of(live);
    let mut head = [0_u8; 8];
    use std::io::Read as _;
    fs::File::open(&journal)
        .unwrap()
        .read_exact(&mut head)
        .unwrap();
    assert_ne!(head, [0_u8; 8], "the fixture must produce a live journal");
    connection
}

/// `<dir>/library.sqlite3` as a killed writer leaves it. With `reached`,
/// the database file holds part of the uncommitted write. Without it, the
/// journal had been made live but the write had not reached the database
/// yet: the journal then restores nothing.
fn interrupted_library(dir: &Path, reached: bool) -> PathBuf {
    let staging = dir.join("staging");
    fs::create_dir_all(&staging).unwrap();
    let live = staging.join("library.sqlite3");
    let connection = cut_off_write(&live);
    let target = dir.join("library.sqlite3");
    fs::copy(journal_of(&live), journal_of(&target)).unwrap();
    if reached {
        fs::copy(&live, &target).unwrap();
        drop(connection);
    } else {
        drop(connection);
        assert!(!journal_of(&live).exists());
        fs::copy(&live, &target).unwrap();
    }
    fs::remove_dir_all(&staging).unwrap();
    target
}

fn library_files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_file())
        .filter(|entry| {
            !entry
                .file_name()
                .to_string_lossy()
                .ends_with(".upgrade.lock")
        })
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    files.sort();
    files
}

fn committed_rows(database: &Path) -> i64 {
    Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM archives WHERE normalized_name = 'committed'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn prepare_changes_nothing_in_the_library_and_the_guard_still_refuses() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let before = library_files(temp.path());
    let refusal = Database::open_or_create(&database)
        .err()
        .unwrap()
        .to_string();
    assert!(refusal.contains("database-recover-journal"), "{refusal}");

    let receipt = prepare_journal_recovery(&database).unwrap();
    assert_eq!(receipt.state, JournalRecoveryState::Prepared);
    assert!(receipt.journal_restored_content);
    assert!(receipt.opens_as_current_library);
    assert_eq!(receipt.schema_version, 32);
    // The live database and journal are byte for byte what they were, and
    // EmuWiz still will not open them.
    assert_eq!(library_files(temp.path()), before);
    assert!(Database::open_or_create(&database).is_err());
    assert!(Database::open_read_only(&database).is_err());
    // The preserved set is the live pair; the recovered copy is whole.
    let original = receipt.recovery_dir.join("original");
    assert_eq!(
        fs::read(original.join("library.sqlite3")).unwrap(),
        fs::read(&database).unwrap()
    );
    assert_eq!(
        fs::read(original.join("library.sqlite3-journal")).unwrap(),
        fs::read(journal_of(&database)).unwrap()
    );
    let recovered = receipt.recovery_dir.join("recovered/library.sqlite3");
    assert_eq!(committed_rows(&recovered), ROWS as i64);
    assert_eq!(
        read_journal_recovery_receipt(&receipt.recovery_dir).unwrap(),
        receipt
    );
}

#[test]
fn apply_gives_back_the_last_committed_library_and_matches_the_checked_copy() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let prepared = prepare_journal_recovery(&database).unwrap();
    let applied = apply_journal_recovery(&database, &prepared.recovery_dir).unwrap();
    assert_eq!(applied.state, JournalRecoveryState::Applied);
    assert!(!journal_of(&database).exists());
    assert_eq!(
        fs::read(&database).unwrap(),
        fs::read(prepared.recovery_dir.join("recovered/library.sqlite3")).unwrap()
    );
    let db = Database::open_or_create(&database).unwrap();
    assert_eq!(db.load_archives().unwrap().len(), ROWS);
    drop(db);
    assert_eq!(committed_rows(&database), ROWS as i64);
    // The interrupted originals are still there, and nothing can be re-applied.
    let original = prepared.recovery_dir.join("original");
    assert_eq!(
        super::journal_recovery::read_journal_recovery_receipt(&prepared.recovery_dir)
            .unwrap()
            .database
            .bytes,
        fs::metadata(original.join("library.sqlite3"))
            .unwrap()
            .len()
    );
    let again = apply_journal_recovery(&database, &prepared.recovery_dir)
        .err()
        .unwrap()
        .to_string();
    assert!(
        again.contains("no interrupted write") || again.contains("already"),
        "{again}"
    );
}

#[test]
fn a_leftover_journal_that_restores_nothing_is_reported_as_such() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), false);
    let receipt = prepare_journal_recovery(&database).unwrap();
    assert!(!receipt.journal_restored_content, "{receipt:?}");
    assert_eq!(receipt.recovered.sha256, receipt.database.sha256);
    apply_journal_recovery(&database, &receipt.recovery_dir).unwrap();
    assert_eq!(committed_rows(&database), ROWS as i64);
}

#[test]
fn apply_refuses_when_the_library_is_not_the_checked_set() {
    for tamper in ["database", "journal", "preserved", "other-folder"] {
        let temp = tempfile::tempdir().unwrap();
        let database = interrupted_library(temp.path(), true);
        let receipt = prepare_journal_recovery(&database).unwrap();
        let mut recovery_dir = receipt.recovery_dir.clone();
        let append = |path: &Path| {
            let mut bytes = fs::read(path).unwrap();
            bytes.extend_from_slice(b"x");
            fs::write(path, bytes).unwrap();
        };
        match tamper {
            "database" => append(&database),
            "journal" => append(&journal_of(&database)),
            "preserved" => append(&recovery_dir.join("original/library.sqlite3")),
            _ => {
                // A folder with no finished receipt is never a recovery.
                recovery_dir = temp.path().join("not-a-recovery");
                fs::create_dir(&recovery_dir).unwrap();
            }
        }
        let before = (
            fs::read(&database).unwrap(),
            fs::read(journal_of(&database)).unwrap(),
        );
        let error = apply_journal_recovery(&database, &recovery_dir)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("Nothing was changed") || error.contains("no finished recovery receipt"),
            "{tamper}: {error}"
        );
        assert_eq!(
            before,
            (
                fs::read(&database).unwrap(),
                fs::read(journal_of(&database)).unwrap()
            ),
            "{tamper}"
        );
        assert!(Database::open_or_create(&database).is_err(), "{tamper}");
    }
}

#[test]
fn prepare_refuses_what_it_cannot_establish() {
    // Nothing interrupted.
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("library.sqlite3");
    drop(Database::open_or_create(&database).unwrap());
    let error = prepare_journal_recovery(&database)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("no interrupted write"), "{error}");

    // A writer that is still running: its journal is live, and so is it.
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("library.sqlite3");
    let writer = cut_off_write(&database);
    let error = prepare_journal_recovery(&database)
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("writing the library database right now"),
        "{error}"
    );
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 3);
    drop(writer);

    // A write-ahead log beside an interrupted library.
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    fs::write(temp.path().join("library.sqlite3-wal"), b"wal").unwrap();
    let before = library_files(temp.path());
    let error = prepare_journal_recovery(&database)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("write-ahead log"), "{error}");
    assert_eq!(library_files(temp.path()), before);
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), before.len() + 1);
}

// ---- Process kill during prepare and during apply -------------------------

const KILL_ENV: &str = "EMUWIZ_TEST_JOURNAL_RECOVERY_KILL";

#[test]
#[ignore = "child process of the recovery kill test; does nothing on its own"]
fn kill_child_runs_a_recovery_step() {
    let Some(spec) = std::env::var_os(KILL_ENV) else {
        return;
    };
    let spec = spec.to_string_lossy().into_owned();
    let (step, rest) = spec.split_once('|').unwrap();
    let (database, recovery_dir) = rest.split_once('|').unwrap();
    fs::write(Path::new(database).with_extension("started"), b"").unwrap();
    match step {
        "prepare" => drop(prepare_journal_recovery(Path::new(database)).unwrap()),
        _ => drop(apply_journal_recovery(Path::new(database), Path::new(recovery_dir)).unwrap()),
    }
}

fn run_killed(step: &str, database: &Path, recovery_dir: &Path, after: std::time::Duration) {
    let started = database.with_extension("started");
    let _ = fs::remove_file(&started);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "database::journal_recovery_tests::kill_child_runs_a_recovery_step",
            "--ignored",
            "--test-threads=1",
        ])
        .env(
            KILL_ENV,
            format!("{step}|{}|{}", database.display(), recovery_dir.display()),
        )
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    while !started.exists() && child.try_wait().unwrap().is_none() {
        std::thread::sleep(std::time::Duration::from_micros(200));
    }
    std::thread::sleep(after);
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn killing_prepare_or_apply_never_harms_the_library_and_recovery_still_finishes() {
    let mut seed = 0x1234_5678_9abc_def1u64;
    let mut next = |limit_micros: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        std::time::Duration::from_micros(seed % limit_micros.max(1))
    };
    // How long the two steps take here, uninterrupted.
    let (prepare_time, apply_time) = {
        let temp = tempfile::tempdir().unwrap();
        let database = interrupted_library(temp.path(), true);
        let started = std::time::Instant::now();
        let receipt = prepare_journal_recovery(&database).unwrap();
        let prepare_time = started.elapsed();
        let started = std::time::Instant::now();
        apply_journal_recovery(&database, &receipt.recovery_dir).unwrap();
        (prepare_time, started.elapsed())
    };
    let (mut unfinished_prepares, mut interrupted_applies, mut finished_by_child) = (0, 0, 0);
    for _ in 0..16 {
        let temp = tempfile::tempdir().unwrap();
        let database = interrupted_library(temp.path(), true);
        let pair = |database: &Path| {
            (
                fs::read(database).unwrap(),
                fs::read(journal_of(database)).unwrap(),
            )
        };
        let interrupted = pair(&database);

        // A killed prepare: the library pair is untouched, and a folder
        // without a receipt can never be applied.
        run_killed(
            "prepare",
            &database,
            Path::new("-"),
            next(prepare_time.as_micros() as u64 * 3 / 2),
        );
        assert_eq!(
            pair(&database),
            interrupted,
            "a killed prepare changed the library"
        );
        for entry in fs::read_dir(temp.path()).unwrap().map(Result::unwrap) {
            if entry.file_type().unwrap().is_dir()
                && read_journal_recovery_receipt(&entry.path()).is_err()
            {
                unfinished_prepares += 1;
                assert!(apply_journal_recovery(&database, &entry.path()).is_err());
                assert_eq!(pair(&database), interrupted);
            }
        }
        let receipt = prepare_journal_recovery(&database).unwrap();
        assert_eq!(pair(&database), interrupted);

        // A killed apply: the library is either still interrupted (and can
        // be applied again) or is exactly the checked copy. Never a third
        // state, and the guard keeps refusing until it is whole.
        run_killed(
            "apply",
            &database,
            &receipt.recovery_dir,
            next(apply_time.as_micros() as u64 * 3 / 2),
        );
        let checked = fs::read(receipt.recovery_dir.join("recovered/library.sqlite3")).unwrap();
        if journal_of(&database).exists() {
            interrupted_applies += 1;
            assert!(Database::open_or_create(&database).is_err());
            // The journal a rollback replays is unchanged until it is done.
            assert_eq!(fs::read(journal_of(&database)).unwrap(), interrupted.1);
            let applied = apply_journal_recovery(&database, &receipt.recovery_dir).unwrap();
            assert_eq!(applied.state, JournalRecoveryState::Applied);
        } else {
            finished_by_child += 1;
        }
        assert_eq!(fs::read(&database).unwrap(), checked);
        assert!(!journal_of(&database).exists());
        assert_eq!(committed_rows(&database), ROWS as i64);
        Database::open_or_create(&database).unwrap();
        // The interrupted originals outlive everything.
        let original = receipt.recovery_dir.join("original");
        assert_eq!(
            (
                fs::read(original.join("library.sqlite3")).unwrap(),
                fs::read(original.join("library.sqlite3-journal")).unwrap()
            ),
            interrupted
        );
    }
    eprintln!(
        "recovery kill test: {unfinished_prepares} unfinished prepares, {interrupted_applies} applies interrupted, {finished_by_child} applies finished before the kill"
    );
}

// ---- Independent review tests (engine/recovery review of 8abe9b90), unmodified ----

/// J1. `apply_journal_recovery` skips the "live database is the preserved
/// one" check whenever the receipt says `applying` (journal_recovery.rs
/// 643-653). An apply can be left in that state by a kill, or by SQLite
/// returning "busy" after the receipt was written. If the database file is
/// then replaced by anything else while the journal is left behind (a backup
/// copied over it, for example), a second apply must still refuse, because
/// the journal no longer belongs to that database.
#[test]
fn review_an_interrupted_apply_still_refuses_a_database_it_never_checked() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let receipt = prepare_journal_recovery(&database).unwrap();

    // The state an apply leaves when it stops right after its first receipt
    // write and before SQLite touched anything.
    let receipt_path = receipt.recovery_dir.join("receipt.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
    value["state"] = serde_json::Value::String("applying".into());
    fs::write(&receipt_path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    assert_eq!(
        read_journal_recovery_receipt(&receipt.recovery_dir)
            .unwrap()
            .state,
        JournalRecoveryState::Applying
    );

    // Another, healthy library is put where the interrupted one was. The old
    // journal is still beside it.
    let other_dir = temp.path().join("other");
    fs::create_dir(&other_dir).unwrap();
    let other = other_dir.join("library.sqlite3");
    drop(Database::open_or_create(&other).unwrap());
    fs::copy(&other, &database).unwrap();
    let foreign = fs::read(&database).unwrap();
    assert_ne!(
        foreign,
        fs::read(receipt.recovery_dir.join("original/library.sqlite3")).unwrap()
    );
    assert_ne!(
        foreign,
        fs::read(receipt.recovery_dir.join("recovered/library.sqlite3")).unwrap()
    );

    let result = apply_journal_recovery(&database, &receipt.recovery_dir);
    let outcome = result
        .as_ref()
        .map(|r| format!("{:?}", r.state))
        .map_err(|e| e.to_string());
    assert_eq!(
        fs::read(&database).unwrap(),
        foreign,
        "apply let SQLite roll a journal back onto a database it never checked ({outcome:?})"
    );
    assert!(result.is_err(), "{outcome:?}");
}

/// J2. A kill between SQLite deleting the journal and the final receipt
/// write leaves: journal gone, database equal to the checked copy, receipt
/// `applying`. Running apply again (which the documentation tells the person
/// to do) should recognise the finished rollback and close the receipt, and
/// must not change the database.
#[test]
fn review_an_apply_killed_after_sqlite_finished_can_be_finalised() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let receipt = prepare_journal_recovery(&database).unwrap();
    apply_journal_recovery(&database, &receipt.recovery_dir).unwrap();
    let recovered = fs::read(&database).unwrap();
    assert_eq!(
        recovered,
        fs::read(receipt.recovery_dir.join("recovered/library.sqlite3")).unwrap()
    );
    assert!(!journal_of(&database).exists());

    // Put the receipt back to what it was just before the last write.
    let receipt_path = receipt.recovery_dir.join("receipt.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
    value["state"] = serde_json::Value::String("applying".into());
    value["applied_at"] = serde_json::Value::Null;
    fs::write(&receipt_path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();

    let again = apply_journal_recovery(&database, &receipt.recovery_dir);
    let outcome = again
        .as_ref()
        .map(|r| format!("{:?}", r.state))
        .map_err(|e| e.to_string());
    assert_eq!(
        fs::read(&database).unwrap(),
        recovered,
        "a repeated apply changed a recovered library"
    );
    assert_eq!(committed_rows(&database), ROWS as i64);
    let state = read_journal_recovery_receipt(&receipt.recovery_dir)
        .unwrap()
        .state;
    assert!(
        again.is_ok() && state == JournalRecoveryState::Applied,
        "the receipt is left saying the library may be part-way through a rollback: \
         apply returned {outcome:?}, receipt state {state:?}"
    );
}

// ---- Independent re-review tests (engine/recovery re-review of 9e87d192), as written ----
fn review_mark_applying(recovery_dir: &Path) {
    let receipt_path = recovery_dir.join("receipt.json");
    let mut value: serde_json::Value =
        serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
    value["state"] = serde_json::Value::String("applying".into());
    fs::write(&receipt_path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
}

fn review_untouched_or_recovered(database: &Path, recovery_dir: &Path, cut: Vec<u8>) {
    let journal_before = fs::read(journal_of(database)).unwrap();
    let recovered = fs::read(recovery_dir.join("recovered/library.sqlite3")).unwrap();
    let result = apply_journal_recovery(database, recovery_dir);
    let outcome = result
        .as_ref()
        .map(|r| format!("{:?}", r.state))
        .map_err(|e| e.to_string());
    let now = fs::read(database).unwrap();
    if result.is_ok() {
        assert_eq!(
            now, recovered,
            "apply succeeded on something else: {outcome:?}"
        );
        assert!(!journal_of(database).exists());
    } else {
        assert!(
            now == cut,
            "apply refused but changed the database ({} -> {} bytes): {outcome:?}",
            cut.len(),
            now.len()
        );
        assert!(
            journal_of(database).exists()
                && fs::read(journal_of(database)).unwrap() == journal_before,
            "apply refused but the journal is gone or changed: {outcome:?}"
        );
    }
}

/// J3. A zero-length file has no page that differs from either copy, so
/// `every_page_from_either` accepts it. SQLite deletes a hot journal that
/// sits beside an empty database instead of replaying it.
#[test]
fn review_an_emptied_database_is_not_taken_for_a_part_finished_rollback() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let receipt = prepare_journal_recovery(&database).unwrap();
    review_mark_applying(&receipt.recovery_dir);
    fs::write(&database, b"").unwrap();
    review_untouched_or_recovered(&database, &receipt.recovery_dir, Vec::new());
}

/// J4. The first half of the preserved database, cut at a page boundary (an
/// interrupted copy, say). Every page in it is a preserved page, but a
/// rollback never leaves a file of that length.
#[test]
fn review_a_cut_short_database_ends_untouched_or_exactly_recovered() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let receipt = prepare_journal_recovery(&database).unwrap();
    review_mark_applying(&receipt.recovery_dir);
    let whole = fs::read(&database).unwrap();
    let page = match u16::from_be_bytes([whole[16], whole[17]]) {
        1 => 65_536_usize,
        size => usize::from(size),
    };
    let pages = whole.len() / page;
    assert!(pages >= 4, "{pages} pages");
    let cut = whole[..(pages / 2) * page].to_vec();
    fs::write(&database, &cut).unwrap();
    review_untouched_or_recovered(&database, &receipt.recovery_dir, cut);
}

// ---- Classification, listing and undo (guided repair in Blue) --------------

use super::journal_recovery::{
    InterruptedWrite, UNDO_OUTSIDER, UNDO_STOP, UndoStop, changed_since_journal_recovery,
    interrupted_write, journal_recoveries, library_database_open_by, undo_journal_recovery,
};

#[test]
fn an_interrupted_library_is_classified_listed_and_cleared_by_recovery() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    assert_eq!(
        interrupted_write(&database).unwrap(),
        InterruptedWrite::NeedsRecovery
    );
    assert!(library_database_open_by(&database).unwrap().is_empty());
    assert!(journal_recoveries(&database).is_empty());
    let prepared = prepare_journal_recovery(&database).unwrap();
    let listed = journal_recoveries(&database);
    assert_eq!(listed, vec![prepared.clone()]);
    apply_journal_recovery(&database, &prepared.recovery_dir).unwrap();
    assert_eq!(
        interrupted_write(&database).unwrap(),
        InterruptedWrite::None
    );
    assert_eq!(
        journal_recoveries(&database)[0].state,
        JournalRecoveryState::Applied
    );
    // A recovery folder of another library beside it is not listed.
    let other = temp.path().join("other.sqlite3");
    assert!(journal_recoveries(&other).is_empty());

    // A writer still at work is told apart from an interrupted one.
    let temp = tempfile::tempdir().unwrap();
    let live = temp.path().join("library.sqlite3");
    let writer = cut_off_write(&live);
    assert_eq!(
        interrupted_write(&live).unwrap(),
        InterruptedWrite::WriterActive
    );
    assert_eq!(
        library_database_open_by(&live).unwrap(),
        vec![std::process::id()]
    );
    drop(writer);
}

#[test]
fn undo_puts_back_the_exact_originals_and_keeps_the_repaired_library() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let originals = library_files(temp.path());
    let prepared = prepare_journal_recovery(&database).unwrap();
    apply_journal_recovery(&database, &prepared.recovery_dir).unwrap();
    let repaired = fs::read(&database).unwrap();

    let undone = undo_journal_recovery(&database, &prepared.recovery_dir).unwrap();
    assert_eq!(undone.state, JournalRecoveryState::Undone);
    // Byte for byte what the repair started from, journal included.
    assert_eq!(library_files(temp.path()), originals);
    assert_eq!(
        interrupted_write(&database).unwrap(),
        InterruptedWrite::NeedsRecovery
    );
    assert!(Database::open_or_create(&database).is_err());
    // What was undone is kept: the library exactly as the repair left it.
    let undo = undone.undo.clone().unwrap();
    assert!(!undo.changed_since_recovery);
    assert!(undo.undone_at.is_some());
    assert!(undo.set_aside_dir.starts_with(&prepared.recovery_dir));
    assert_eq!(
        fs::read(undo.set_aside_dir.join("library.sqlite3")).unwrap(),
        repaired
    );
    assert_eq!(
        read_journal_recovery_receipt(&prepared.recovery_dir).unwrap(),
        undone
    );
    // An undone recovery is neither re-applied nor undone twice.
    let again = apply_journal_recovery(&database, &prepared.recovery_dir)
        .err()
        .unwrap()
        .to_string();
    assert!(again.contains("was undone"), "{again}");
    let twice = undo_journal_recovery(&database, &prepared.recovery_dir)
        .err()
        .unwrap()
        .to_string();
    assert!(twice.contains("already been undone"), "{twice}");
    assert_eq!(library_files(temp.path()), originals);
    // A new repair gives the library back again.
    let second = prepare_journal_recovery(&database).unwrap();
    apply_journal_recovery(&database, &second.recovery_dir).unwrap();
    assert_eq!(committed_rows(&database), ROWS as i64);
}

/// Independent review of a419a93f (R1): Undo after the library was used
/// put back the pre-repair library and silently dropped everything saved
/// since (scans, renames, corrections). It is refused instead, and nothing
/// is changed or created.
#[test]
fn undo_is_refused_once_the_library_has_changed_since_the_repair() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let prepared = prepare_journal_recovery(&database).unwrap();
    let applied = apply_journal_recovery(&database, &prepared.recovery_dir).unwrap();
    assert!(!changed_since_journal_recovery(&database, &applied).unwrap());
    // The library is used after the repair: one row is saved.
    Connection::open(&database)
        .unwrap()
        .execute(
            "UPDATE archives SET display_name = 'played' WHERE id = 1",
            [],
        )
        .unwrap();
    assert!(changed_since_journal_recovery(&database, &applied).unwrap());
    let used = library_files(temp.path());

    let error = undo_journal_recovery(&database, &prepared.recovery_dir)
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("changed since the repair, so Undo would lose those changes"),
        "{error}"
    );
    assert!(error.contains("Nothing was changed"), "{error}");
    // The library, the row saved after the repair and the receipt are as
    // they were; no set-aside folder was made.
    assert_eq!(library_files(temp.path()), used);
    let display: String =
        Connection::open_with_flags(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap()
            .query_row(
                "SELECT display_name FROM archives WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
    assert_eq!(display, "played");
    assert_eq!(
        read_journal_recovery_receipt(&prepared.recovery_dir)
            .unwrap()
            .state,
        JournalRecoveryState::Applied
    );
    assert!(
        !fs::read_dir(&prepared.recovery_dir)
            .unwrap()
            .flatten()
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("before-undo"))
    );
}

#[test]
fn undo_refuses_while_the_library_is_open_and_before_a_repair_finished() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let prepared = prepare_journal_recovery(&database).unwrap();
    // Not applied yet: nothing to undo.
    let error = undo_journal_recovery(&database, &prepared.recovery_dir)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("never completed"), "{error}");
    apply_journal_recovery(&database, &prepared.recovery_dir).unwrap();
    let repaired = library_files(temp.path());
    let reader =
        Connection::open_with_flags(&database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let _: i64 = reader
        .query_row("SELECT COUNT(*) FROM archives", [], |row| row.get(0))
        .unwrap();
    let error = undo_journal_recovery(&database, &prepared.recovery_dir)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("open in a running program"), "{error}");
    assert!(error.contains("Nothing was changed"), "{error}");
    drop(reader);
    assert_eq!(library_files(temp.path()), repaired);
    assert_eq!(
        read_journal_recovery_receipt(&prepared.recovery_dir)
            .unwrap()
            .state,
        JournalRecoveryState::Applied
    );
    assert!(
        !fs::read_dir(&prepared.recovery_dir)
            .unwrap()
            .flatten()
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("before-undo"))
    );
}

#[test]
fn an_undo_cut_off_after_the_journal_went_back_is_finished_by_undoing_again() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let originals = library_files(temp.path());
    let prepared = prepare_journal_recovery(&database).unwrap();
    apply_journal_recovery(&database, &prepared.recovery_dir).unwrap();
    UNDO_STOP.set(Some(UndoStop::JournalBack));
    let stopped = undo_journal_recovery(&database, &prepared.recovery_dir);
    UNDO_STOP.set(None);
    assert!(stopped.is_err());
    let receipt = read_journal_recovery_receipt(&prepared.recovery_dir).unwrap();
    assert_eq!(receipt.state, JournalRecoveryState::Undoing);
    // Halfway the library is never opened: the journal is live again.
    assert_eq!(
        fs::read(journal_of(&database)).unwrap(),
        fs::read(
            prepared
                .recovery_dir
                .join("original/library.sqlite3-journal")
        )
        .unwrap()
    );
    assert!(Database::open_or_create(&database).is_err());
    assert!(
        apply_journal_recovery(&database, &prepared.recovery_dir)
            .err()
            .unwrap()
            .to_string()
            .contains("was undone")
    );
    let finished = undo_journal_recovery(&database, &prepared.recovery_dir).unwrap();
    assert_eq!(finished.state, JournalRecoveryState::Undone);
    assert!(!finished.undo.unwrap().changed_since_recovery);
    assert_eq!(library_files(temp.path()), originals);
}

fn recovery_folder_count(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains(".journal-recovery-")
        })
        .count()
}

/// The check runs by itself at every start: it must not copy the library
/// again each time, and what it gives back must still repair the library.
#[test]
fn a_repeated_check_reuses_the_checked_copy_and_changes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let before = library_files(temp.path());
    let JournalRecoveryCheck::Ready(first) =
        check_journal_recovery(&database, "build-1", false).unwrap()
    else {
        panic!("the copy recovers");
    };
    let JournalRecoveryCheck::Ready(second) =
        check_journal_recovery(&database, "build-1", false).unwrap()
    else {
        panic!("the copy recovers");
    };
    assert_eq!(first, second);
    assert_eq!(recovery_folder_count(temp.path()), 1);
    assert_eq!(library_files(temp.path()), before);
    let applied = apply_journal_recovery(&database, &second.recovery_dir).unwrap();
    assert_eq!(applied.state, JournalRecoveryState::Applied);
    assert_eq!(committed_rows(&database), ROWS as i64);
}

#[test]
fn a_checked_copy_that_no_longer_matches_is_not_reused() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let JournalRecoveryCheck::Ready(first) =
        check_journal_recovery(&database, "build-1", false).unwrap()
    else {
        panic!("the copy recovers");
    };
    let kept = first.recovery_dir.join("recovered/library.sqlite3");
    let mut bytes = fs::read(&kept).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    fs::write(&kept, bytes).unwrap();
    let JournalRecoveryCheck::Ready(second) =
        check_journal_recovery(&database, "build-1", false).unwrap()
    else {
        panic!("the copy recovers");
    };
    assert_ne!(first.recovery_dir, second.recovery_dir);
    assert!(first.recovery_dir.exists(), "nothing is deleted");
    assert_eq!(journal_recoveries(&database).len(), 2);
}

/// A copy that does not recover is said once, found again without another
/// copy, and never becomes something that can be applied.
#[test]
fn a_copy_that_does_not_recover_is_remembered_and_cannot_be_applied() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    // Everything after the first page is damaged, and the journal does not
    // hold those pages: it is cut to its header.
    let mut bytes = fs::read(&database).unwrap();
    for byte in &mut bytes[4096..] {
        *byte = 0x5a;
    }
    fs::write(&database, bytes).unwrap();
    let journal = fs::read(journal_of(&database)).unwrap();
    fs::write(journal_of(&database), &journal[..512]).unwrap();
    let before = library_files(temp.path());
    let JournalRecoveryCheck::CopyFailed {
        recovery_dir,
        reason,
    } = check_journal_recovery(&database, "build-1", false).unwrap()
    else {
        panic!("a damaged copy must not pass");
    };
    assert_eq!(
        check_journal_recovery(&database, "build-1", false).unwrap(),
        JournalRecoveryCheck::CopyFailed {
            recovery_dir: recovery_dir.clone(),
            reason,
        }
    );
    assert_eq!(recovery_folder_count(temp.path()), 1);
    assert!(journal_recoveries(&database).is_empty());
    assert!(apply_journal_recovery(&database, &recovery_dir).is_err());
    assert_eq!(library_files(temp.path()), before);
}

use super::journal_recovery::{
    CHECK_TROUBLE, RECOVERY_NEEDS_ROOM, TEST_FREE_SPACE, UNDO_NEEDS_ROOM, cut_off_journal_recovery,
};

fn ready(check: JournalRecoveryCheck) -> super::JournalRecoveryReceipt {
    match check {
        JournalRecoveryCheck::Ready(receipt) => *receipt,
        other => panic!("the copy recovers: {other:?}"),
    }
}

/// Cuts off another write on a library that is whole.
fn cut_off_again(database: &Path) {
    let staging = tempfile::tempdir().unwrap();
    let live = staging.path().join("library.sqlite3");
    fs::copy(database, &live).unwrap();
    let connection = Connection::open(&live).unwrap();
    connection
        .execute_batch(
            "PRAGMA cache_size=5; BEGIN;
             UPDATE archives SET normalized_name = 'cut off again', display_name = hex(randomblob(310));",
        )
        .unwrap();
    fs::copy(journal_of(&live), journal_of(database)).unwrap();
    fs::copy(&live, database).unwrap();
    drop(connection);
}

fn set_state(recovery_dir: &Path, from: &str, to: &str) {
    let path = recovery_dir.join("receipt.json");
    let text = fs::read_to_string(&path).unwrap();
    let changed = text.replace(&format!("\"{from}\""), &format!("\"{to}\""));
    assert_ne!(text, changed);
    fs::write(&path, changed).unwrap();
}

/// A drive that fails or fills up says nothing about the copy: the next try
/// is a real one, and it can succeed.
#[test]
fn a_check_that_something_got_in_the_way_of_is_not_remembered() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    CHECK_TROUBLE.set(Some("disk I/O error"));
    let error = check_journal_recovery(&database, "build-1", false).unwrap_err();
    assert!(error.to_string().contains("disk I/O error"), "{error}");
    let receipt = ready(check_journal_recovery(&database, "build-1", false).unwrap());
    apply_journal_recovery(&database, &receipt.recovery_dir).unwrap();
    assert_eq!(committed_rows(&database), ROWS as i64);
}

#[test]
fn a_copy_that_did_not_pass_is_checked_again_when_asked_and_by_another_build() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let mut bytes = fs::read(&database).unwrap();
    bytes[4096..].fill(0x5a);
    fs::write(&database, bytes).unwrap();
    let journal = fs::read(journal_of(&database)).unwrap();
    fs::write(journal_of(&database), &journal[..512]).unwrap();
    for (build, asked, folders) in [
        ("build-1", false, 1),
        ("build-1", false, 1),
        ("build-1", true, 2),
        ("build-2", false, 3),
        ("build-2", false, 3),
    ] {
        assert!(matches!(
            check_journal_recovery(&database, build, asked).unwrap(),
            JournalRecoveryCheck::CopyFailed { .. }
        ));
        assert_eq!(recovery_folder_count(temp.path()), folders, "{build}");
    }
}

#[test]
fn a_leftover_note_of_a_step_is_not_offered_for_a_later_cut_off_write() {
    for left_as in ["applying", "undoing"] {
        let temp = tempfile::tempdir().unwrap();
        let database = interrupted_library(temp.path(), true);
        let first = prepare_journal_recovery(&database).unwrap();
        // Really cut off: it is found, and finishes.
        set_state(&first.recovery_dir, "prepared", "applying");
        assert_eq!(
            cut_off_journal_recovery(&database)
                .unwrap()
                .unwrap()
                .recovery_dir,
            first.recovery_dir
        );
        apply_journal_recovery(&database, &first.recovery_dir).unwrap();
        // Done, but the note never said so; then the library went on.
        set_state(&first.recovery_dir, "applied", left_as);
        cut_off_again(&database);
        assert_eq!(cut_off_journal_recovery(&database).unwrap(), None);
        let second = ready(check_journal_recovery(&database, "build-1", false).unwrap());
        assert_ne!(second.recovery_dir, first.recovery_dir);
        apply_journal_recovery(&database, &second.recovery_dir).unwrap();
        assert_eq!(committed_rows(&database), ROWS as i64);
    }
}

/// A safety copy that is damaged cannot finish the step: a new check starts
/// instead of an offer that is refused every time.
#[test]
fn a_cut_off_step_without_a_whole_safety_copy_is_not_offered() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let first = prepare_journal_recovery(&database).unwrap();
    set_state(&first.recovery_dir, "prepared", "applying");
    fs::write(first.recovery_dir.join("recovered/library.sqlite3"), b"x").unwrap();
    assert_eq!(cut_off_journal_recovery(&database).unwrap(), None);
}

#[test]
fn an_undo_that_was_cut_off_is_found_and_finishes() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let originals = library_files(temp.path());
    let receipt = prepare_journal_recovery(&database).unwrap();
    apply_journal_recovery(&database, &receipt.recovery_dir).unwrap();
    UNDO_STOP.set(Some(UndoStop::JournalBack));
    assert!(undo_journal_recovery(&database, &receipt.recovery_dir).is_err());
    UNDO_STOP.set(None);
    let found = cut_off_journal_recovery(&database).unwrap().unwrap();
    assert_eq!(found.state, JournalRecoveryState::Undoing);
    undo_journal_recovery(&database, &found.recovery_dir).unwrap();
    assert_eq!(library_files(temp.path()), originals);
}

#[test]
fn copies_left_unfinished_stop_further_copies_until_asked() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    for _ in 0..2 {
        CHECK_TROUBLE.set(Some("cut off"));
        check_journal_recovery(&database, "build-1", false).unwrap_err();
    }
    let JournalRecoveryCheck::LeftUnfinished { folders } =
        check_journal_recovery(&database, "build-1", false).unwrap()
    else {
        panic!("a third copy was made");
    };
    assert_eq!(folders.len(), 2);
    assert_eq!(recovery_folder_count(temp.path()), 2);
    // Unfinished copies are never taken for a good one.
    assert!(journal_recoveries(&database).is_empty());
    let receipt = ready(check_journal_recovery(&database, "build-1", true).unwrap());
    assert!(!folders.contains(&receipt.recovery_dir));
    assert!(folders.iter().all(|folder| folder.exists()));
}

#[test]
fn copies_need_room_with_a_reserve_and_so_does_undo() {
    const MIB: u64 = 1024 * 1024;
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    // Enough for the copies, not for what stays free beside them.
    TEST_FREE_SPACE.set(Some(1024 * MIB));
    let error = check_journal_recovery(&database, "build-1", false).unwrap_err();
    assert!(error.to_string().contains(RECOVERY_NEEDS_ROOM), "{error}");
    assert_eq!(recovery_folder_count(temp.path()), 0);
    // A person who asks is not held to what an automatic check leaves free.
    ready(check_journal_recovery(&database, "build-1", true).unwrap());
    // A person's own command keeps the smaller reserve.
    let receipt = prepare_journal_recovery(&database).unwrap();
    apply_journal_recovery(&database, &receipt.recovery_dir).unwrap();
    let repaired = library_files(temp.path());
    TEST_FREE_SPACE.set(Some(MIB));
    let error = undo_journal_recovery(&database, &receipt.recovery_dir).unwrap_err();
    assert!(error.to_string().contains(UNDO_NEEDS_ROOM), "{error}");
    TEST_FREE_SPACE.set(None);
    assert_eq!(library_files(temp.path()), repaired);
    assert_eq!(
        read_journal_recovery_receipt(&receipt.recovery_dir)
            .unwrap()
            .state,
        JournalRecoveryState::Applied
    );
    undo_journal_recovery(&database, &receipt.recovery_dir).unwrap();
}

/// The check holds the upgrade lock while it copies. A page that opens the
/// library then is refused at once; it does not wait for the lock.
#[test]
fn opening_a_library_that_needs_repair_does_not_wait_for_the_check() {
    let temp = tempfile::tempdir().unwrap();
    let database = interrupted_library(temp.path(), true);
    let _held = super::backup_ownership::UpgradeLock::acquire(&database).unwrap();
    let existing = |path: &Path| Database::open_existing(path).err();
    let or_create = |path: &Path| Database::open_or_create(path).err();
    for open in [&existing as &dyn Fn(&Path) -> _, &or_create] {
        let started = std::time::Instant::now();
        let error = open(&database).unwrap().to_string();
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert!(error.contains("database-recover-journal"), "{error}");
    }
}

/// A slow writer is told by its lock, not by its journal standing still.
#[test]
fn a_writer_at_work_is_never_taken_for_an_abandoned_journal() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("library.sqlite3");
    let writer = cut_off_write(&database);
    for _ in 0..3 {
        assert_eq!(super::journal_state::abandoned_journal(&database), None);
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    drop(writer);
    let cut_off = interrupted_library(&temp.path().join("other"), true);
    assert!(super::journal_state::abandoned_journal(&cut_off).is_some());
}

/// A repaired library, its interrupted original and the recovery folder.
fn repaired(dir: &Path) -> (PathBuf, Vec<(String, Vec<u8>)>, PathBuf) {
    let database = interrupted_library(dir, true);
    let originals = library_files(dir);
    let receipt = prepare_journal_recovery(&database).unwrap();
    apply_journal_recovery(&database, &receipt.recovery_dir).unwrap();
    (database, originals, receipt.recovery_dir)
}

/// Wherever an undo is cut off, the library is whole, or refused; never the
/// half-saved one opened as if it were whole. Undoing again finishes.
#[test]
fn an_undo_cut_off_anywhere_never_leaves_a_half_saved_library_that_opens() {
    for (stop, opens) in [
        (UndoStop::Staged, true),
        (UndoStop::Recorded, true),
        (UndoStop::JournalBack, false),
        (UndoStop::BothBack, false),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (database, originals, folder) = repaired(temp.path());
        let repaired_file = super::LibraryFile::at(&database).unwrap();
        // What a kill during an earlier undo leaves is no obstacle.
        fs::write(folder.join("undo-ready-database"), b"part").unwrap();
        UNDO_STOP.set(Some(stop));
        assert!(undo_journal_recovery(&database, &folder).is_err());
        UNDO_STOP.set(None);
        assert_eq!(
            Database::open_read_only(&database).is_ok(),
            opens,
            "{stop:?}"
        );
        if opens {
            assert_eq!(committed_rows(&database), ROWS as i64, "{stop:?}");
        } else {
            assert_eq!(
                cut_off_journal_recovery(&database)
                    .unwrap()
                    .unwrap()
                    .recovery_dir,
                folder
            );
        }
        let undone = undo_journal_recovery(&database, &folder).unwrap();
        // Also after a cut-off, the receipt names the first and the last file.
        let step = undone.undo.unwrap().replacement.unwrap();
        assert_eq!(step.before, repaired_file, "{stop:?}");
        assert_eq!(step.after, super::LibraryFile::at(&database).unwrap());
        assert_ne!(step.before, step.after);
        assert_eq!(library_files(temp.path()), originals, "{stop:?}");
        assert!(!folder.join("undo-ready-database").exists());
        assert!(!folder.join("undo-ready-journal").exists());
    }
}

/// The interrupted database is back but its journal is gone: it looks whole
/// to SQLite. EmuWiz refuses it in every way of opening and finishes the undo.
#[test]
fn the_interrupted_library_without_its_journal_is_refused_and_finished() {
    let temp = tempfile::tempdir().unwrap();
    let (database, originals, folder) = repaired(temp.path());
    UNDO_STOP.set(Some(UndoStop::BothBack));
    assert!(undo_journal_recovery(&database, &folder).is_err());
    UNDO_STOP.set(None);
    fs::remove_file(journal_of(&database)).unwrap();
    for error in [
        Database::open_read_only(&database).err().unwrap(),
        Database::open_existing(&database).err().unwrap(),
        Database::open_or_create(&database).err().unwrap(),
    ] {
        assert!(error.to_string().contains("undoing the repair"), "{error}");
    }
    let found = cut_off_journal_recovery(&database).unwrap().unwrap();
    assert_eq!(found.recovery_dir, folder);
    let undone = undo_journal_recovery(&database, &folder).unwrap();
    assert_eq!(undone.state, JournalRecoveryState::Undone);
    assert_eq!(library_files(temp.path()), originals);
    // And it can be repaired again; the old note is in nobody's way.
    let again = prepare_journal_recovery(&database).unwrap();
    apply_journal_recovery(&database, &again.recovery_dir).unwrap();
    assert_eq!(committed_rows(&database), ROWS as i64);
}

/// Another program opens the library between the two steps: SQLite rolls the
/// journal back on the file that is about to go, and removes it.
#[test]
fn a_program_that_opens_the_library_during_the_undo_does_not_take_the_journal() {
    fn open(database: &Path) {
        let connection = Connection::open(database).unwrap();
        connection
            .query_row("SELECT COUNT(*) FROM archives", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap();
        drop(connection);
        assert!(!journal_of(database).exists(), "the journal was not taken");
    }
    let temp = tempfile::tempdir().unwrap();
    let (database, originals, folder) = repaired(temp.path());
    UNDO_OUTSIDER.set(Some((UndoStop::JournalBack, open)));
    let undone = undo_journal_recovery(&database, &folder);
    UNDO_OUTSIDER.set(None);
    assert_eq!(undone.unwrap().state, JournalRecoveryState::Undone);
    assert_eq!(library_files(temp.path()), originals);
}

/// Somebody changes the library while the files are made ready: the undo
/// has not started, and nothing of it is left behind.
#[test]
fn a_library_changed_while_the_undo_is_made_ready_is_left_alone() {
    fn change(database: &Path) {
        let connection = Connection::open(database).unwrap();
        connection
            .execute_batch("UPDATE archives SET normalized_name = 'changed meanwhile'")
            .unwrap();
    }
    let temp = tempfile::tempdir().unwrap();
    let (database, _, folder) = repaired(temp.path());
    UNDO_OUTSIDER.set(Some((UndoStop::Staged, change)));
    let refused = undo_journal_recovery(&database, &folder);
    UNDO_OUTSIDER.set(None);
    let error = refused.unwrap_err().to_string();
    assert!(error.contains("Nothing was changed"), "{error}");
    assert_eq!(
        read_journal_recovery_receipt(&folder).unwrap().state,
        JournalRecoveryState::Applied
    );
    assert!(Database::open_read_only(&database).is_ok());
    let left: Vec<_> = fs::read_dir(&folder)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("undo"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

/// Not only [`Database`] opens the library: folder moves, the collection
/// counts and the health check do too, and none may take it for whole. The
/// drive's number may be another one after a restart.
#[test]
fn every_way_to_the_half_undone_library_is_refused_also_after_a_restart() {
    let temp = tempfile::tempdir().unwrap();
    let (database, originals, folder) = repaired(temp.path());
    assert!(super::open_connection_with(&database, false).is_ok());
    UNDO_STOP.set(Some(UndoStop::BothBack));
    assert!(undo_journal_recovery(&database, &folder).is_err());
    UNDO_STOP.set(None);
    fs::remove_file(journal_of(&database)).unwrap();
    let receipt = folder.join("receipt.json");
    let mut told: serde_json::Value = serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
    let placed = &mut told["undo"]["placed_database"];
    assert!(placed.is_object() && placed.get("device").is_none());
    placed["device"] = 999_999.into();
    fs::write(&receipt, serde_json::to_vec(&told).unwrap()).unwrap();

    let before = fs::read(&database).unwrap();
    for refused in [
        super::open_connection_with(&database, false).map(drop),
        super::open_connection(&database).map(drop),
        super::open_read_only_connection(&database).map(drop),
    ] {
        let error = refused.unwrap_err().to_string();
        assert!(error.contains("choose Finish undoing"), "{error}");
    }
    let report = super::diagnose_database(&database);
    assert_eq!(report.open_outcome, super::DatabaseOpenOutcome::Failed);
    assert!(
        report.diagnostics.iter().any(|found| {
            found.code == super::DatabaseDiagnosticCode::RollbackRecoveryRequired
                && found.message.contains("choose Finish undoing")
        }),
        "{:?}",
        report.diagnostics
    );
    assert_eq!(fs::read(&database).unwrap(), before);
    undo_journal_recovery(&database, &folder).unwrap();
    assert_eq!(library_files(temp.path()), originals);
}
