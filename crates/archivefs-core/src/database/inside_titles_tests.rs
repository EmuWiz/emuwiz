//! Titles read from inside a file: saved by a scan, kept apart from
//! verification, and never shown for another file. Disposable libraries only.

use std::fs;
use std::path::{Path, PathBuf};

use super::{Config, Database, scan_and_persist};
use crate::ingestion::InsideTitleSource;
use crate::ingestion::whdload_hdf_fixture::{flat_whdload_hdf, named_whdload_slave};

fn config(source: &Path, root: &Path) -> Config {
    Config {
        configured_source_roots: Some(vec![source.to_path_buf()]),
        source_folders: vec![source.to_path_buf()],
        mount_root: root.join("mount"),
        ratarmount_bin: "ratarmount".to_string(),
        master_rom_root: None,
    }
}

fn table_exists(database: &Database) -> bool {
    database
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'archive_inside_titles'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap()
        == 1
}

fn id_of(database: &Database, path: &Path) -> (i64, Option<i64>, Option<i64>) {
    use std::os::unix::ffi::OsStrExt;
    database
        .connection
        .query_row(
            "SELECT id, size_bytes, modified_time_unix_seconds FROM archives \
             WHERE absolute_path_cached = ?1",
            [path.as_os_str().as_bytes()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

/// The owner's case: a WHDLoad hard-disk image no catalogue lists. After a
/// scan the library knows its title, publisher line and install version from
/// inside, with where that came from; the game is not verified by it; the
/// library's schema number is unchanged (an older EmuWiz still opens it).
#[test]
fn a_scan_saves_the_title_a_whdload_hard_disk_image_gives_and_verifies_nothing() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("games");
    let amiga = source.join("amiga");
    fs::create_dir_all(&amiga).unwrap();
    let image: PathBuf = amiga.join("NineteenFortyThree_v1.2_CD32.hdf");
    fs::write(
        &image,
        flat_whdload_hdf(&named_whdload_slave(
            "Nineteen Forty Three",
            "1987 Somebody",
            "Install done by Nobody\nVersion 1.2 (20.08.2006)",
        )),
    )
    .unwrap();
    let mut database = Database::open_or_create(root.path().join("library.sqlite3")).unwrap();
    // A library nothing was read for has no table, and reads as no titles.
    assert!(!table_exists(&database));
    assert!(database.all_inside_titles().unwrap().is_empty());
    assert!(database.inside_title(1).unwrap().is_none());
    let schema_before: i64 = database
        .connection
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .unwrap();

    scan_and_persist(&mut database, &config(&source, root.path()), "test").unwrap();

    let (id, size, modified) = id_of(&database, &image);
    let saved = database
        .inside_title(id)
        .unwrap()
        .expect("the scan saved the title read from inside the image");
    assert_eq!(saved.inside.title, "Nineteen Forty Three");
    assert_eq!(saved.inside.publisher.as_deref(), Some("1987 Somebody"));
    assert_eq!(
        saved.inside.install_version.as_deref(),
        Some("Version 1.2 (20.08.2006)")
    );
    assert_eq!(saved.inside.source, InsideTitleSource::WhdloadSlave);
    assert!(saved.inside.cd32, "the file name says CD32");
    assert!(saved.stands_for(size, modified));
    assert_eq!(database.all_inside_titles().unwrap(), vec![saved.clone()]);
    // Not a catalogue match: nothing verified was written for the game.
    let verified: i64 = database
        .connection
        .query_row(
            "SELECT COUNT(*) FROM library_dat_identities WHERE archive_id = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(verified, 0);
    let schema_after: i64 = database
        .connection
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(schema_after, schema_before);

    // The file changes: the saved title no longer stands for it.
    assert!(!saved.stands_for(size.map(|size| size + 512), modified));
    // The game's row now names another path (a rename by any EmuWiz
    // version): the title is not shown for it until its file is read again.
    database
        .connection
        .execute(
            "UPDATE archives SET absolute_path_cached = CAST('/elsewhere/Other.hdf' AS BLOB) \
             WHERE id = ?1",
            [id],
        )
        .unwrap();
    assert!(database.inside_title(id).unwrap().is_none());
    assert!(database.all_inside_titles().unwrap().is_empty());
}
