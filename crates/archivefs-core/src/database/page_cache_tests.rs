//! The page cache of library connections: every connection opens with the
//! everyday one, and a scan holds its larger one only while it runs. With it
//! other tasks read while the scan works, so the scan's commit can meet a
//! read that is still running: it waits for that read, for a bounded time.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::Connection;

use super::{
    Config, Database, LIBRARY_PAGE_CACHE, SCAN_COMMIT_WAIT_IN_TEST, SCAN_PAGE_CACHE, ScanPageCache,
    is_sqlite_busy, open_connection_with, open_read_only_connection, says_scan_was_not_saved,
    scan_and_persist, scan_and_persist_folders,
};

fn page_cache_of(connection: &Connection) -> i64 {
    connection
        .pragma_query_value(None, "cache_size", |row| row.get(0))
        .unwrap()
}

/// A value no EmuWiz code sets. After a scan it can only have been replaced
/// by the scan's own guard.
const MARKER: i64 = -1_234;

fn one_game_folder(temp: &Path) -> (Vec<PathBuf>, Config) {
    let source = temp.join("source");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("game.zip"), b"contents").unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![source.clone()],
        mount_root: temp.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    (vec![source], config)
}

#[test]
fn every_library_connection_opens_with_the_everyday_page_cache() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("library.sqlite3");

    let created = Database::open_or_create(&path).unwrap();
    assert_eq!(page_cache_of(&created.connection), LIBRARY_PAGE_CACHE);
    created.close().unwrap();

    let existing = Database::open_existing(&path).unwrap();
    assert_eq!(page_cache_of(&existing.connection), LIBRARY_PAGE_CACHE);
    let read_only = Database::open_read_only(&path).unwrap();
    assert_eq!(page_cache_of(&read_only.connection), LIBRARY_PAGE_CACHE);
    // The two openers every other reader and writer of the library uses.
    assert_eq!(
        page_cache_of(&open_connection_with(&path, false).unwrap()),
        LIBRARY_PAGE_CACHE
    );
    assert_eq!(
        page_cache_of(&open_read_only_connection(&path).unwrap()),
        LIBRARY_PAGE_CACHE
    );
}

#[test]
fn a_library_locked_at_the_moment_of_opening_is_still_opened_and_read_after_the_wait() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("library.sqlite3");
    Database::open_or_create(&path).unwrap().close().unwrap();

    let (locked, ready) = std::sync::mpsc::channel();
    let writer_path = path.clone();
    let writer = std::thread::spawn(move || {
        let connection = Connection::open(&writer_path).unwrap();
        connection.execute_batch("BEGIN EXCLUSIVE").unwrap();
        locked.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        connection.execute_batch("ROLLBACK").unwrap();
    });
    ready.recv().unwrap();

    // Asking for the page cache does not wait and is not a reason to refuse:
    // the open succeeds, and the first real statement waits for the lock.
    let connection = open_read_only_connection(&path).unwrap();
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    writer.join().unwrap();
    assert_eq!(version, super::latest_schema_version());
}

#[test]
fn the_scan_guard_holds_the_larger_page_cache_and_puts_the_everyday_one_back() {
    let temp = tempfile::tempdir().unwrap();
    let mut database = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    {
        let mut raised = ScanPageCache::raise(&mut database);
        assert_eq!(
            page_cache_of(&raised.database().connection),
            SCAN_PAGE_CACHE
        );
    }
    assert_eq!(page_cache_of(&database.connection), LIBRARY_PAGE_CACHE);
}

#[test]
fn a_scan_that_saved_leaves_the_everyday_page_cache() {
    let temp = tempfile::tempdir().unwrap();
    let (_, config) = one_game_folder(temp.path());
    let mut database = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    database.set_page_cache(MARKER);

    let summary = scan_and_persist(&mut database, &config, "test").unwrap();

    assert_eq!(summary.counts.archives_added, 1);
    assert_eq!(page_cache_of(&database.connection), LIBRARY_PAGE_CACHE);
}

#[test]
fn a_scan_refused_because_the_library_is_busy_leaves_the_everyday_page_cache() {
    let temp = tempfile::tempdir().unwrap();
    let (sources, _) = one_game_folder(temp.path());
    let path = temp.path().join("library.sqlite3");
    let mut database = Database::open_or_create(&path).unwrap();
    let folders = database.register_source_folders(&sources).unwrap();
    // Another task is saving: the scan cannot begin its transaction.
    let writer = Connection::open(&path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    database
        .connection
        .busy_timeout(Duration::from_millis(25))
        .unwrap();
    database.set_page_cache(MARKER);

    let refused = scan_and_persist_folders(&mut database, &folders, "test").unwrap_err();

    assert!(
        refused.to_string().contains("locked") || refused.to_string().contains("busy"),
        "{refused}"
    );
    assert_eq!(page_cache_of(&database.connection), LIBRARY_PAGE_CACHE);
    writer.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn a_scan_that_failed_and_was_rolled_back_leaves_the_everyday_page_cache() {
    let temp = tempfile::tempdir().unwrap();
    let (_, config) = one_game_folder(temp.path());
    let mut database = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
    database
        .connection
        .execute_batch(
            "CREATE TRIGGER reject_scan_completion BEFORE UPDATE ON scan_runs \
             WHEN NEW.status = 'completed' \
             BEGIN SELECT RAISE(ABORT, 'forced completion failure'); END;",
        )
        .unwrap();
    database.set_page_cache(MARKER);

    assert!(scan_and_persist(&mut database, &config, "test").is_err());

    assert!(database.load_archives().unwrap().is_empty());
    assert_eq!(page_cache_of(&database.connection), LIBRARY_PAGE_CACHE);
}

/// A test's own wait for the scan's commit, on its thread, taken back when
/// dropped.
struct CommitWait;

impl CommitWait {
    fn of(wait: Duration) -> Self {
        SCAN_COMMIT_WAIT_IN_TEST.set(Some(wait));
        Self
    }
}

impl Drop for CommitWait {
    fn drop(&mut self) {
        SCAN_COMMIT_WAIT_IN_TEST.set(None);
    }
}

#[test]
fn a_scan_whose_commit_meets_a_read_still_running_waits_for_it_and_saves_what_it_found() {
    let temp = tempfile::tempdir().unwrap();
    let (sources, _) = one_game_folder(temp.path());
    let path = temp.path().join("library.sqlite3");
    let mut database = Database::open_or_create(&path).unwrap();
    let folders = database.register_source_folders(&sources).unwrap();
    // One try of the commit waits this long (five seconds in a real library).
    database
        .connection
        .busy_timeout(Duration::from_millis(20))
        .unwrap();

    let (reading, begun) = std::sync::mpsc::channel();
    let reader_path = path.clone();
    let reader = std::thread::spawn(move || {
        // A read that has begun and not ended: a statement stepped once.
        let connection = Connection::open(&reader_path).unwrap();
        let mut statement = connection
            .prepare("SELECT name FROM sqlite_master")
            .unwrap();
        let mut rows = statement.query([]).unwrap();
        assert!(rows.next().unwrap().is_some());
        reading.send(()).unwrap();
        // The scan has come to its commit once no new read is let in.
        let newcomer = Connection::open(&reader_path).unwrap();
        newcomer.busy_timeout(Duration::ZERO).unwrap();
        let watching = Instant::now();
        loop {
            match newcomer.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
                row.get::<_, i64>(0)
            }) {
                Ok(_) => {}
                Err(error) if is_sqlite_busy(&error) => break,
                Err(error) => panic!("{error}"),
            }
            assert!(
                watching.elapsed() < Duration::from_secs(30),
                "the scan never came to its commit"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        // Several tries of the commit are refused; then the read ends.
        std::thread::sleep(Duration::from_millis(200));
        drop(rows);
    });
    begun.recv().unwrap();

    let saved = scan_and_persist_folders(&mut database, &folders, "test");

    reader.join().unwrap();
    assert_eq!(saved.unwrap().counts.archives_added, 1);
    // Committed: another connection reads the game.
    let other = Database::open_read_only(&path).unwrap();
    assert_eq!(other.load_archives().unwrap().len(), 1);
}

#[test]
fn a_scan_whose_commit_meets_a_read_that_never_ends_gives_up_and_saves_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let (sources, _) = one_game_folder(temp.path());
    let path = temp.path().join("library.sqlite3");
    let mut database = Database::open_or_create(&path).unwrap();
    let folders = database.register_source_folders(&sources).unwrap();
    database
        .connection
        .busy_timeout(Duration::from_millis(10))
        .unwrap();
    let wait = Duration::from_millis(150);
    let _short = CommitWait::of(wait);
    // A read that goes on for as long as the scan tries.
    let reading = Connection::open(&path).unwrap();
    let mut statement = reading.prepare("SELECT name FROM sqlite_master").unwrap();
    let mut rows = statement.query([]).unwrap();
    assert!(rows.next().unwrap().is_some());

    let began = Instant::now();
    let refused = scan_and_persist_folders(&mut database, &folders, "test").unwrap_err();

    // It went on trying for its whole wait, then said what had happened.
    assert!(began.elapsed() >= wait, "{:?}", began.elapsed());
    assert!(says_scan_was_not_saved(&refused.to_string()), "{refused}");
    drop(rows);
    // Nothing of the scan is in the library, and the library works on.
    assert!(database.load_archives().unwrap().is_empty());
    let other = Database::open_read_only(&path).unwrap();
    assert!(other.load_archives().unwrap().is_empty());
}
