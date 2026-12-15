//! Archiving older upgrade backups at the cap. Temporary SQLite files only.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::Connection;

use super::{
    MAX_RETAINED_UPGRADE_BACKUPS, Migration, UpgradeBackupState, archive_folder_for, delete_backup,
    list_backups, make_room_for_upgrade_backup, restore_archived,
    upgrade_library_database_with_migrations, verify_backup,
};

const STEP_EIGHT: [Migration; 1] = [Migration {
    version: 8,
    description: "synthetic step eight",
    sql: "CREATE TABLE step_eight (id INTEGER PRIMARY KEY);",
}];

/// A schema-7 library whose content differs with `n`: an upgrade that finds
/// an earlier verified backup with identical bytes reuses it instead of
/// keeping a second copy, so each fixture backup needs its own bytes.
fn make_schema_seven(path: &Path, n: usize) {
    let _ = fs::remove_file(path);
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, description TEXT, \
             applied_at TEXT);
             CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO items (name) VALUES ('alpha');
             PRAGMA user_version = 7;",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO items (name) VALUES (?1)",
            [format!("copy {n}")],
        )
        .unwrap();
}

/// A folder holding the database and `count` verified backups, the Nth
/// backup `count - N` days old, so ages are known.
fn library_with_backups(count: usize) -> (tempfile::TempDir, PathBuf, Vec<PathBuf>) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("library.sqlite3");
    let mut backups = Vec::new();
    for n in 0..count {
        make_schema_seven(&db, n);
        let report = upgrade_library_database_with_migrations(&db, &STEP_EIGHT).unwrap();
        backups.push(report.backup_path);
    }
    for (at, backup) in backups.iter().enumerate() {
        let age = Duration::from_secs(86_400 * (count - at) as u64);
        let file = fs::File::options().write(true).open(backup).unwrap();
        file.set_modified(SystemTime::now() - age).unwrap();
    }
    make_schema_seven(&db, count);
    (dir, db, backups)
}

#[test]
fn at_the_cap_the_older_backups_are_archived_the_latest_kept_and_the_upgrade_proceeds() {
    let (_dir, db, backups) = library_with_backups(MAX_RETAINED_UPGRADE_BACKUPS);
    let bytes: Vec<Vec<u8>> = backups.iter().map(|b| fs::read(b).unwrap()).collect();
    // Before: the cap refuses.
    let refused = upgrade_library_database_with_migrations(&db, &STEP_EIGHT)
        .unwrap_err()
        .to_string();
    assert!(refused.contains("already retained"), "{refused}");

    let report = make_room_for_upgrade_backup(&db).unwrap();
    assert_eq!(report.moved.len(), MAX_RETAINED_UPGRADE_BACKUPS - 3);
    let archive = archive_folder_for(&db);
    // Nothing deleted: every old backup and receipt is byte-identical in the archive.
    for (at, backup) in backups.iter().enumerate() {
        if at < MAX_RETAINED_UPGRADE_BACKUPS - 3 {
            assert!(!backup.exists());
            assert_eq!(
                fs::read(archive.join(backup.file_name().unwrap())).unwrap(),
                bytes[at]
            );
        } else {
            assert_eq!(fs::read(backup).unwrap(), bytes[at], "the latest stay");
        }
    }
    let manifest = fs::read_to_string(archive.join("MANIFEST.txt")).unwrap();
    assert_eq!(manifest.lines().count(), report.moved.len());
    assert!(manifest.contains("sha256="));

    // After: the upgrade goes through.
    let upgraded = upgrade_library_database_with_migrations(&db, &STEP_EIGHT).unwrap();
    assert!(upgraded.backup_path.exists());

    // The page sees active and archived, newest first.
    let rows = list_backups(&db).unwrap();
    assert_eq!(
        rows.iter().filter(|r| r.archived).count(),
        report.moved.len()
    );
    assert!(rows.iter().take(3).all(|r| !r.archived));
}

#[test]
fn restoring_moves_the_file_back_and_below_the_cap_nothing_moves() {
    let (_dir, db, backups) = library_with_backups(4);
    assert!(make_room_for_upgrade_backup(&db).unwrap().moved.is_empty());
    let report = super::archive_older_backups(&db, 3).unwrap();
    assert_eq!(report.moved.len(), 1);
    let name = report.moved[0].clone();
    restore_archived(&db, &name).unwrap();
    assert!(backups[0].exists());
    assert!(matches!(
        verify_backup(&db, &backups[0]),
        UpgradeBackupState::Verified { .. }
    ));
}

#[test]
fn unverified_backups_are_never_moved_and_a_full_cap_of_them_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("library.sqlite3");
    make_schema_seven(&db, 0);
    for index in 0..MAX_RETAINED_UPGRADE_BACKUPS {
        let suffix = if index == 0 {
            String::new()
        } else {
            format!(".{index}")
        };
        fs::write(
            dir.path()
                .join(format!("library.sqlite3.schema-7-before-8.backup{suffix}")),
            "no receipt",
        )
        .unwrap();
    }
    let error = make_room_for_upgrade_backup(&db).unwrap_err().to_string();
    assert!(error.contains("not verified"), "{error}");
    assert_eq!(
        list_backups(&db).unwrap().len(),
        MAX_RETAINED_UPGRADE_BACKUPS
    );
    assert!(!archive_folder_for(&db).exists());
}

#[test]
fn delete_needs_the_exact_name_and_never_takes_the_newest_verified_backup() {
    let (_dir, db, backups) = library_with_backups(3);
    let oldest = &backups[0];
    let newest = backups.last().unwrap();
    let wrong = delete_backup(&db, oldest, "something else")
        .unwrap_err()
        .to_string();
    assert!(wrong.contains("did not match"), "{wrong}");
    assert!(oldest.exists());
    let refused = delete_backup(&db, newest, &newest.file_name().unwrap().to_string_lossy())
        .unwrap_err()
        .to_string();
    assert!(refused.contains("newest verified"), "{refused}");
    assert!(newest.exists());
    delete_backup(&db, oldest, &oldest.file_name().unwrap().to_string_lossy()).unwrap();
    assert!(!oldest.exists());
}

fn snapshot(paths: &[PathBuf]) -> Vec<Vec<u8>> {
    paths.iter().map(|p| fs::read(p).unwrap()).collect()
}

#[test]
fn an_archived_backup_is_listed_and_restores_byte_identical() {
    let (_dir, db, backups) = library_with_backups(4);
    let before = snapshot(&backups);
    let report = super::archive_older_backups(&db, 3).unwrap();
    let name = report.moved[0].clone();
    let rows = list_backups(&db).unwrap();
    assert!(rows.iter().any(|r| r.archived && r.name() == name));
    restore_archived(&db, &name).unwrap();
    assert_eq!(snapshot(&backups), before);
    assert!(
        fs::read_dir(archive_folder_for(&db))
            .unwrap()
            .flatten()
            .all(|e| e.file_name() != name.as_str())
    );
}

#[test]
fn a_failed_archive_never_loses_the_original() {
    // An archive folder that cannot be made (a plain file is in its place;
    // unlike permission bits this also fails for root).
    let (_dir, db, backups) = library_with_backups(4);
    let before = snapshot(&backups);
    fs::write(archive_folder_for(&db), b"not a folder").unwrap();
    assert!(super::archive_older_backups(&db, 3).is_err());
    assert_eq!(snapshot(&backups), before, "unchanged after a refused move");

    // A same-named file already in the archive: nothing is replaced.
    let (_dir, db, backups) = library_with_backups(4);
    let before = snapshot(&backups);
    let archive = archive_folder_for(&db);
    fs::create_dir(&archive).unwrap();
    fs::write(archive.join(backups[0].file_name().unwrap()), b"other").unwrap();
    assert!(super::archive_older_backups(&db, 3).is_err());
    assert_eq!(snapshot(&backups), before);
    assert_eq!(
        fs::read(archive.join(backups[0].file_name().unwrap())).unwrap(),
        b"other"
    );

    // A manifest that cannot be written: the move is rolled back.
    let (_dir, db, backups) = library_with_backups(4);
    let before = snapshot(&backups);
    let archive = archive_folder_for(&db);
    fs::create_dir_all(archive.join("MANIFEST.txt")).unwrap();
    assert!(super::archive_older_backups(&db, 3).is_err());
    assert_eq!(snapshot(&backups), before, "put back beside the library");
    assert!(matches!(
        verify_backup(&db, &backups[0]),
        UpgradeBackupState::Verified { .. }
    ));
}
