//! The page cache of library connections: every connection opens with the
//! everyday one, and a scan holds its larger one only while it runs.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::Connection;

use super::{
    Config, Database, LIBRARY_PAGE_CACHE, SCAN_PAGE_CACHE, ScanPageCache, open_connection_with,
    open_read_only_connection, scan_and_persist, scan_and_persist_folders,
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
