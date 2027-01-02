//! Tests of Combine Records (a child module of `combine_records`, kept in its own file).

use super::*;
use crate::{Config, scan_and_persist};

fn meta_of(db: &Database, id: i64) -> Option<String> {
    db.connection
        .query_row(
            "SELECT CAST(values_json AS TEXT) FROM screenscraper_enrichments WHERE archive_id=?1",
            [id],
            |r| r.get::<_, String>(0),
        )
        .ok()
}

fn count(db: &Database, sql: &str) -> i64 {
    db.connection.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// A folder is renamed (old rows go missing, new rows appear), the old rows
/// carry a favourite and metadata, one twin already has its own metadata.
pub(crate) fn moved_library() -> (tempfile::TempDir, Database, Vec<CombinePair>, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    std::fs::create_dir_all(games.join("old")).unwrap();
    for n in 0..3 {
        std::fs::write(
            games.join("old").join(format!("g{n}.zip")),
            format!("game {n}"),
        )
        .unwrap();
    }
    let db_path = root.join("library.sqlite3");
    let mut db = Database::open_or_create(&db_path).unwrap();
    let config = Config {
        configured_source_roots: None,
        source_folders: vec![games.clone()],
        mount_root: root.join("mounts"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    scan_and_persist(&mut db, &config, "first").unwrap();
    std::fs::rename(games.join("old"), games.join("new")).unwrap();
    scan_and_persist(&mut db, &config, "second").unwrap();
    let ids = |missing: bool| -> Vec<(i64, String)> {
        let sql = format!(
            "SELECT id, file_name_cached FROM archives WHERE last_verified_missing_at IS {} NULL ORDER BY file_name_cached",
            if missing { "NOT" } else { "" }
        );
        let mut stmt = db.connection.prepare(&sql).unwrap();
        stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get::<_, Vec<u8>>(1)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())?,
            ))
        })
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
    };
    let (old, new) = (ids(true), ids(false));
    assert_eq!((old.len(), new.len()), (3, 3));
    let pairs = old
        .iter()
        .zip(&new)
        .map(|(o, n)| {
            assert_eq!(o.1, n.1);
            CombinePair {
                old: o.0,
                twin: n.0,
                basis: crate::library_cleanup::relocation::Basis::NameSizeDate,
            }
        })
        .collect();
    (dir, db, pairs, db_path)
}

#[test]
fn combining_carries_the_old_records_data_to_the_twin_and_undo_restores_exactly() {
    let (_dir, mut db, pairs, _path) = moved_library();
    let c = &db.connection;
    c.execute(
            "INSERT OR IGNORE INTO game_collections (id,kind,name,name_key,created_at,updated_at) VALUES (1,'favourites','Favourites','favourites','t','t')",
            [],
        )
        .unwrap();
    for p in &pairs {
        c.execute(
                "INSERT INTO game_collection_items (collection_id,archive_id,archive_created_at,source_folder_id,relative_path,absolute_path,size_bytes,title,platform,added_at) \
                 SELECT 1,id,created_at,source_folder_id,relative_path,absolute_path_cached,size_bytes,'T',NULL,'t' FROM archives WHERE id=?1",
                [p.old],
            )
            .unwrap();
    }
    // Old records 0 and 1 have metadata; twin 1 has its own already.
    for (i, p) in pairs.iter().enumerate().take(2) {
        c.execute("INSERT INTO screenscraper_enrichments (archive_id,values_json,receipt_json,updated_at) VALUES (?1,'old','r','t')", [p.old]).unwrap();
        if i == 1 {
            c.execute("INSERT INTO screenscraper_enrichments (archive_id,values_json,receipt_json,updated_at) VALUES (?1,'twin own','r','t')", [p.twin]).unwrap();
        }
    }
    let before_archives = count(&db, "SELECT count(*) FROM archives");
    let backup = Path::new("backup-placeholder");
    let cancel = AtomicBool::new(false);
    let result = db
        .combine_records(&pairs, backup, &mut |_, _| {}, &cancel)
        .unwrap();
    assert_eq!(result.combined, 3);
    assert_eq!(
        count(&db, "SELECT count(*) FROM archives"),
        before_archives - 3
    );
    // The favourite moved to every twin; the old records are gone.
    for p in &pairs {
        assert_eq!(
            count(
                &db,
                &format!(
                    "SELECT count(*) FROM game_collection_items WHERE archive_id={} AND collection_id=1",
                    p.twin
                )
            ),
            1
        );
    }
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM game_collection_items WHERE archive_id NOT IN (SELECT id FROM archives)"
        ),
        0
    );
    // Metadata: carried where the twin lacked it, never over the twin's own.

    assert_eq!(meta_of(&db, pairs[0].twin).as_deref(), Some("old"));
    assert_eq!(meta_of(&db, pairs[1].twin).as_deref(), Some("twin own"));
    assert_eq!(meta_of(&db, pairs[2].twin), None);

    // Undo puts the old records back and removes only the copies.
    assert_eq!(
        db.undo_combine_records(&result.receipt_path, &cancel)
            .unwrap(),
        3
    );
    assert_eq!(count(&db, "SELECT count(*) FROM archives"), before_archives);
    assert_eq!(count(&db, "SELECT count(*) FROM game_collection_items"), 3);
    for p in &pairs {
        assert_eq!(
            count(
                &db,
                &format!(
                    "SELECT count(*) FROM game_collection_items WHERE archive_id={}",
                    p.old
                )
            ),
            1
        );
        assert_eq!(
            count(
                &db,
                &format!(
                    "SELECT count(*) FROM game_collection_items WHERE archive_id={}",
                    p.twin
                )
            ),
            0
        );
    }
    assert_eq!(meta_of(&db, pairs[0].twin), None);
    assert_eq!(meta_of(&db, pairs[1].twin).as_deref(), Some("twin own"));
    assert_eq!(meta_of(&db, pairs[0].old).as_deref(), Some("old"));
    // A second undo is refused.
    assert!(
        db.undo_combine_records(&result.receipt_path, &cancel)
            .is_err()
    );
}

#[test]
fn a_stored_checksum_that_differs_leaves_the_pair_as_it_is() {
    let (_dir, mut db, pairs, _path) = moved_library();
    db.connection
        .execute(
            "UPDATE archives SET content_hash='sha256:aa' WHERE id=?1",
            [pairs[0].old],
        )
        .unwrap();
    db.connection
        .execute(
            "UPDATE archives SET content_hash='sha256:bb' WHERE id=?1",
            [pairs[0].twin],
        )
        .unwrap();
    let before = count(&db, "SELECT count(*) FROM archives");
    let cancel = AtomicBool::new(false);
    let result = db
        .combine_records(&pairs, Path::new("b"), &mut |_, _| {}, &cancel)
        .unwrap();
    // That pair is left and counted; the two others go on.
    assert_eq!((result.combined, result.changed), (2, 1));
    let left = format!("SELECT count(*) FROM archives WHERE id={}", pairs[0].old);
    assert_eq!(count(&db, &left), 1);
    db.undo_combine_records(&result.receipt_path, &cancel)
        .unwrap();
    assert_eq!(count(&db, "SELECT count(*) FROM archives"), before);
}

#[test]
fn a_pair_that_changed_is_left_out_of_the_receipt_and_undo_stays_possible() {
    let (_dir, mut db, mut pairs, _path) = moved_library();
    let other = pairs[1].twin;
    pairs[2].twin = other; // the third pair no longer holds
    let before = count(&db, "SELECT count(*) FROM archives");
    let cancel = AtomicBool::new(false);
    let result = db
        .combine_records_in_chunks(
            &pairs,
            Some(Path::new("b")),
            None,
            &mut |_, _| {},
            &cancel,
            1,
        )
        .unwrap();
    assert_eq!((result.combined, result.changed), (2, 1));
    assert_eq!(result.failed, None);
    assert_eq!(count(&db, "SELECT count(*) FROM archives"), before - 2);
    assert_eq!(
        db.undo_combine_records(&result.receipt_path, &cancel)
            .unwrap(),
        2
    );
    assert_eq!(count(&db, "SELECT count(*) FROM archives"), before);
}

#[test]
fn undo_finds_the_copies_even_if_the_receipt_was_never_updated_after_the_commit() {
    let (_dir, mut db, pairs, _path) = moved_library();
    for (i, p) in pairs.iter().enumerate() {
        for (id, text) in [(p.old, "old"), (p.twin, "twin own")] {
            if id == p.old || i == 1 {
                db.connection
                        .execute(
                            "INSERT INTO screenscraper_enrichments (archive_id,values_json,receipt_json,updated_at) VALUES (?1,?2,'r','t')",
                            rusqlite::params![id, text],
                        )
                        .unwrap();
            }
        }
    }
    let before = count(&db, "SELECT count(*) FROM archives");
    let cancel = AtomicBool::new(false);
    let result = db
        .combine_records(&pairs, Path::new("b"), &mut |_, _| {}, &cancel)
        .unwrap();
    // As if the program stopped right after the commit: the receipt still
    // says "pending" and lists no copies.
    let mut receipt = read_receipt(&result.receipt_path).unwrap();
    receipt.copied.clear();
    receipt.pending = Some(PendingChunk {
        olds: pairs.iter().map(|p| p.old).collect(),
        twins: pairs.iter().map(|p| p.twin).collect(),
        twin_rows: vec![("screenscraper_enrichments".into(), pairs[1].twin)],
    });
    write_receipt(&result.receipt_path, &receipt).unwrap();
    assert_eq!(
        db.undo_combine_records(&result.receipt_path, &cancel)
            .unwrap(),
        3
    );
    assert_eq!(count(&db, "SELECT count(*) FROM archives"), before);
    assert_eq!(
        meta_of(&db, pairs[0].twin),
        None,
        "the carried copy is gone"
    );
    assert_eq!(meta_of(&db, pairs[1].twin).as_deref(), Some("twin own"));
    assert_eq!(meta_of(&db, pairs[0].old).as_deref(), Some("old"));
}

/// Owner: "Filename and size matches alone must not be treated as
/// independently verified identities". A catalogue result, and a system that
/// counts as verified, go to the other record only when the move is proven;
/// the person's own choice of system goes either way. Undo restores all.
#[test]
fn a_probable_match_never_passes_on_a_verified_result() {
    for (proven, source) in [
        (false, "verified_dat"),
        (false, "header_identity"),
        (false, "manual"),
        (true, "verified_dat"),
    ] {
        let (_dir, mut db, mut pairs, _path) = moved_library();
        if proven {
            // Every game has been read, each with its own checksum: only then
            // is the twin known to be the one copy.
            for (n, pair) in pairs.iter().enumerate() {
                db.connection
                    .execute(
                        "UPDATE archives SET archive_hash=?3 WHERE id IN (?1, ?2)",
                        rusqlite::params![pair.old, pair.twin, (n + 1).to_string().repeat(64)],
                    )
                    .unwrap();
            }
            pairs[0].basis = Basis::SameChecksum;
        }
        pairs.truncate(1);
        let pair = pairs[0];
        db.connection
            .execute(
                "INSERT INTO library_dat_identities \
                 (archive_id, dat_source_id, verification_state, completeness, audited_at, \
                  facts_json, created_at, updated_at) \
                 VALUES (?1, 'list', 'verified_single_match', 'exhaustive', 't', X'7B7D', 't', 't')",
                [pair.old],
            )
            .unwrap();
        db.connection
            .execute(
                "DELETE FROM platform_assignments WHERE archive_id IN (?1, ?2)",
                [pair.old, pair.twin],
            )
            .unwrap();
        db.connection
            .execute(
                "INSERT INTO platform_assignments \
                 (archive_id, platform, source, confidence, is_current, assigned_at) \
                 VALUES (?1, 'Xbox', ?2, 'x', 1, 't')",
                rusqlite::params![pair.old, source],
            )
            .unwrap();
        let systems = |db: &Database, id: i64| {
            count(
                db,
                &format!("SELECT count(*) FROM platform_assignments WHERE archive_id={id}"),
            )
        };
        let results = |db: &Database, id: i64| {
            count(
                db,
                &format!("SELECT count(*) FROM library_dat_identities WHERE archive_id={id}"),
            )
        };
        let cancel = AtomicBool::new(false);
        let done = db
            .combine_records(&pairs, Path::new("b"), &mut |_, _| {}, &cancel)
            .unwrap();
        assert_eq!(done.combined, 1, "proven: {proven}");
        assert_eq!(results(&db, pair.twin), i64::from(proven));
        assert_eq!(
            systems(&db, pair.twin),
            i64::from(proven || source == "manual"),
            "proven: {proven}, {source}"
        );
        db.undo_combine_records(&done.receipt_path, &cancel)
            .unwrap();
        assert_eq!(
            (results(&db, pair.old), results(&db, pair.twin)),
            (1, 0),
            "proven: {proven}"
        );
        assert_eq!(
            (systems(&db, pair.old), systems(&db, pair.twin)),
            (1, 0),
            "proven: {proven}, {source}"
        );
    }
}

/// The look before the backup found one present copy. A scan during the backup
/// adds a second one: the game did not simply move, so that pair is left and
/// counted, the others go on, and Undo puts back exactly what was combined.
#[test]
fn a_second_copy_that_appears_before_the_write_leaves_its_pair_alone() {
    let (_dir, mut db, mut pairs, _path) = moved_library();
    for (n, pair) in pairs.iter_mut().enumerate() {
        pair.basis = Basis::SameChecksum;
        for id in [pair.old, pair.twin] {
            db.connection
                .execute(
                    "UPDATE archives SET archive_hash=?2 WHERE id=?1",
                    rusqlite::params![id, (n + 1).to_string().repeat(64)],
                )
                .unwrap();
        }
    }
    let cancel = AtomicBool::new(false);
    // With one copy each, all of them hold.
    let all = db
        .combine_records(&pairs, Path::new("b"), &mut |_, _| {}, &cancel)
        .unwrap();
    assert_eq!((all.combined, all.changed), (3, 0));
    db.undo_combine_records(&all.receipt_path, &cancel).unwrap();
    fs::remove_file(&all.receipt_path).unwrap();
    let before = count(&db, "SELECT count(*) FROM archives");

    // One pair to a transaction, and the second copy comes from another
    // program after the first pair was written: the later look sees it.
    let path = db.path().to_path_buf();
    let hash = "3".repeat(64);
    let result = db
        .combine_records_in_chunks(
            &pairs,
            Some(Path::new("b")),
            None,
            &mut |done, _| {
                if done == 1 {
                    let other = rusqlite::Connection::open(&path).unwrap();
                    // Any present record of other contents becomes a copy.
                    let twin_of_another = pairs[0].twin;
                    other
                        .execute(
                            "UPDATE archives SET archive_hash=?2 WHERE id=?1",
                            rusqlite::params![twin_of_another, hash],
                        )
                        .unwrap();
                }
            },
            &cancel,
            1,
        )
        .unwrap();
    assert_eq!((result.combined, result.changed), (2, 1));
    assert_eq!(result.failed, None);
    let left = format!("SELECT count(*) FROM archives WHERE id={}", pairs[2].old);
    assert_eq!(count(&db, &left), 1, "both records stay");
    assert_eq!(
        db.undo_combine_records(&result.receipt_path, &cancel)
            .unwrap(),
        2
    );
    assert_eq!(count(&db, "SELECT count(*) FROM archives"), before);
}

#[test]
fn a_receipt_that_names_another_table_is_refused() {
    let (_dir, mut db, pairs, _path) = moved_library();
    let cancel = AtomicBool::new(false);
    let result = db
        .combine_records(&pairs, Path::new("b"), &mut |_, _| {}, &cancel)
        .unwrap();
    let mut receipt = read_receipt(&result.receipt_path).unwrap();
    receipt.tables[0].table = "source_folders".into();
    write_receipt(&result.receipt_path, &receipt).unwrap();
    let before = count(&db, "SELECT count(*) FROM archives");
    let err = db
        .undo_combine_records(&result.receipt_path, &cancel)
        .unwrap_err();
    assert!(err.to_string().contains("must not touch"), "{err}");
    assert_eq!(count(&db, "SELECT count(*) FROM archives"), before);
}

#[test]
fn when_no_pair_holds_nothing_changes_and_no_receipt_is_left() {
    let (_dir, mut db, mut pairs, _path) = moved_library();
    // Pair the first old record with a twin of another name.
    let other = pairs[1].twin;
    pairs[0].twin = other;
    let before = count(&db, "SELECT count(*) FROM archives");
    let cancel = AtomicBool::new(false);
    let result = db
        .combine_records(&pairs[..1], Path::new("b"), &mut |_, _| {}, &cancel)
        .unwrap();
    assert_eq!((result.combined, result.changed), (0, 1));
    assert!(!result.receipt_path.exists());
    assert_eq!(count(&db, "SELECT count(*) FROM archives"), before);
}

fn title_of(db: &Database, id: i64) -> String {
    db.connection
        .query_row("SELECT display_name FROM archives WHERE id=?1", [id], |r| {
            r.get(0)
        })
        .unwrap()
}

/// Sets a title the way the person does, beside the library.
fn set_title_for_tests(db: &mut Database, path: &Path, title: &str) {
    use super::super::library_titles::{TitleOrigin, TitleRequest};
    let id = db.find_archive_id_by_absolute_path(path).unwrap().unwrap();
    let seen = title_of(db, id);
    let dir = db.path().parent().unwrap().join("title-changes");
    let done = db
        .apply_title_changes(
            &dir,
            &[TitleRequest {
                path: path.to_path_buf(),
                seen_title: seen,
                new_title: title.into(),
                origin: TitleOrigin::Manual,
            }],
        )
        .unwrap();
    assert_eq!(done.changed, 1, "{:?}", done.skipped);
}

/// A title the person gave a game (for a 7z or RAR, the only name it can
/// change) was lost when the moved file's old record was combined into the
/// new one: the new record kept the title made from the file name.
#[test]
fn combining_a_moved_game_keeps_the_title_the_person_gave_it_and_undo_restores_both() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let games = root.join("games");
    std::fs::create_dir_all(games.join("old")).unwrap();
    for name in ["Quest.zip", "Other.zip"] {
        std::fs::write(games.join("old").join(name), name).unwrap();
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
    set_title_for_tests(&mut db, &games.join("old").join("Quest.zip"), "My Quest");
    set_title_for_tests(&mut db, &games.join("old").join("Other.zip"), "Old Other");
    std::fs::rename(games.join("old"), games.join("new")).unwrap();
    scan_and_persist(&mut db, &config, "second").unwrap();
    let id = |folder: &str, name: &str| {
        db.find_archive_id_by_absolute_path(&games.join(folder).join(name))
            .unwrap()
            .unwrap()
    };
    let (quest, quest_twin) = (id("old", "Quest.zip"), id("new", "Quest.zip"));
    let (other, other_twin) = (id("old", "Other.zip"), id("new", "Other.zip"));
    let derived = title_of(&db, quest_twin);
    assert_ne!(derived, "My Quest");
    // The twin of the other one got a title of the person's own after the move.
    set_title_for_tests(&mut db, &games.join("new").join("Other.zip"), "New Other");
    let pairs = [(quest, quest_twin), (other, other_twin)].map(|(old, twin)| CombinePair {
        old,
        twin,
        basis: crate::library_cleanup::relocation::Basis::NameSizeDate,
    });
    let cancel = AtomicBool::new(false);
    let result = db
        .combine_records(
            &pairs,
            Path::new("backup-placeholder"),
            &mut |_, _| {},
            &cancel,
        )
        .unwrap();
    assert_eq!(result.combined, 2);
    assert_eq!(title_of(&db, quest_twin), "My Quest");
    assert_eq!(
        title_of(&db, other_twin),
        "New Other",
        "its own title stays"
    );

    db.undo_combine_records(&result.receipt_path, &cancel)
        .unwrap();
    assert_eq!(title_of(&db, quest), "My Quest");
    assert_eq!(title_of(&db, quest_twin), derived);
    assert_eq!(title_of(&db, other), "Old Other");
    assert_eq!(title_of(&db, other_twin), "New Other");
}

/// A present file of that size with no checksum may be a second copy.
#[test]
fn a_file_of_the_same_size_without_a_checksum_leaves_the_pairs_by_contents_alone() {
    let (_dir, mut db, mut pairs, _path) = moved_library();
    for (n, pair) in pairs.iter_mut().enumerate().skip(1) {
        pair.basis = Basis::SameChecksum;
        for id in [pair.old, pair.twin] {
            db.connection
                .execute(
                    "UPDATE archives SET archive_hash=?2 WHERE id=?1",
                    rusqlite::params![id, n.to_string().repeat(64)],
                )
                .unwrap();
        }
    }
    let cancel = AtomicBool::new(false);
    let result = db
        .combine_records(&pairs, Path::new("b"), &mut |_, _| {}, &cancel)
        .unwrap();
    assert_eq!((result.combined, result.changed), (1, 2));
}
