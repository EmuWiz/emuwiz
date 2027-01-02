use super::*;
use std::fs;

const OLD: &str = "tosec-pack-aaaaaaaaaaaaaaaaaaaaaaaa";
const NEW: &str = "tosec-pack-bbbbbbbbbbbbbbbbbbbbbbbb";
const SAME: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const OTHER: &str = "2222222222222222222222222222222222222222222222222222222222222222";

fn library() -> (Database, Vec<i64>) {
    let root = tempfile::tempdir().unwrap().keep();
    let games = root.join("games").join("zx");
    fs::create_dir_all(&games).unwrap();
    for name in ["a.tap", "b.tap"] {
        fs::write(games.join(name), name.as_bytes()).unwrap();
    }
    let config = crate::Config {
        configured_source_roots: Some(vec![root.join("games")]),
        source_folders: vec![root.join("games")],
        mount_root: root.join("mount"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    let mut database = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    crate::scan_and_persist(&mut database, &config, "test").unwrap();
    let ids = database
        .load_archives()
        .unwrap()
        .into_iter()
        .map(|archive| archive.id)
        .collect();
    (database, ids)
}

fn save(database: &Database, archive: i64, source: &str, state: &str, digest: &str) {
    let facts = format!(
        r#"{{"source":{{"source_id":"{source}","catalogue_sha256":"{digest}","dat_path":"/gone/list.dat"}}}}"#
    );
    database
        .connection
        .execute(
            "INSERT INTO library_dat_identities \
             (archive_id, dat_source_id, verification_state, completeness, audited_at, \
              facts_json, created_at, updated_at) \
             VALUES (?1, ?2, ?3, 'exhaustive', 'then', CAST(?4 AS BLOB), 'then', 'then')",
            params![archive, source, state, facts],
        )
        .unwrap();
}

fn installed(source: &str, digest: &str) -> InstalledList {
    InstalledList {
        source_id: source.into(),
        sha256: digest.into(),
        path: PathBuf::from("/lists/now.dat"),
    }
}

fn source_of(database: &Database, archive: i64) -> (String, Option<String>) {
    database
        .connection
        .query_row(
            "SELECT dat_source_id, json_extract(CAST(facts_json AS TEXT), '$.source.source_id') \
             FROM library_dat_identities WHERE archive_id = ?1",
            params![archive],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

#[test]
fn a_pack_update_with_the_same_list_content_keeps_every_result() {
    let (mut database, ids) = library();
    save(&database, ids[0], OLD, "verified_single_match", SAME);
    save(&database, ids[1], OLD, "no_match", SAME);
    let report = database
        .relink_results_to_unchanged_lists(&[installed(NEW, SAME)])
        .unwrap();
    assert_eq!(report.relinked, 2);
    for id in &ids {
        assert_eq!(
            source_of(&database, *id),
            (NEW.to_string(), Some(NEW.to_string()))
        );
    }
    // The replaced rows stay in the history, naming the earlier id.
    let kept: i64 = database
        .connection
        .query_row(
            "SELECT COUNT(*) FROM library_dat_identity_history \
             WHERE dat_source_id = ?1 AND replaced_by_state = 'relinked'",
            params![OLD],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept, 2);
    // Asked again, nothing is left to move.
    let again = database
        .relink_results_to_unchanged_lists(&[installed(NEW, SAME)])
        .unwrap();
    assert_eq!(again, RelinkReport::default());
}

#[test]
fn a_list_whose_content_changed_or_is_held_twice_never_takes_a_result_over() {
    let (mut database, ids) = library();
    save(&database, ids[0], OLD, "verified_single_match", SAME);
    save(
        &database,
        ids[1],
        "tosec-pack-cccccccccccccccccccccccc",
        "verified_single_match",
        SAME,
    );
    // The new list has other content: the result needs a new check.
    let changed = database
        .relink_results_to_unchanged_lists(&[installed(NEW, OTHER)])
        .unwrap();
    assert_eq!((changed.relinked, changed.no_equal_list), (0, 2));
    // Two lists with the same content: which one it was is not known.
    let twice = database
        .relink_results_to_unchanged_lists(&[installed(NEW, SAME), installed("other-id", SAME)])
        .unwrap();
    assert_eq!((twice.relinked, twice.ambiguous), (0, 2));
    assert_eq!(source_of(&database, ids[0]).0, OLD);
}

#[test]
fn a_result_still_installed_or_already_present_is_not_touched() {
    let (mut database, ids) = library();
    save(&database, ids[0], NEW, "verified_single_match", SAME);
    save(&database, ids[1], OLD, "verified_single_match", SAME);
    save(&database, ids[1], NEW, "no_match", SAME);
    let report = database
        .relink_results_to_unchanged_lists(&[installed(NEW, SAME)])
        .unwrap();
    assert_eq!((report.relinked, report.already_there), (0, 1));
    assert_eq!(source_of(&database, ids[0]).0, NEW);
}

#[test]
fn a_moved_result_keeps_the_file_state_it_was_saved_with_so_a_changed_game_still_needs_a_check() {
    // Currentness of a result also rests on what was recorded of the game's
    // file when it was read. The move must change the list's id and path and
    // nothing else, so a game that changed since is still out of date.
    let (mut database, ids) = library();
    let facts = format!(
        r#"{{"source":{{"source_id":"{OLD}","catalogue_sha256":"{SAME}","dat_path":"/gone/list.dat"}},"audit_file":{{"size_bytes":10,"modified":"then"}},"audited_hashes":{{"sha1":"abc","size_bytes":10}},"verification_state":{{"state":"verified_single_match"}}}}"#
    );
    database
        .connection
        .execute(
            "INSERT INTO library_dat_identities \
             (archive_id, dat_source_id, verification_state, completeness, audited_at, \
              facts_json, created_at, updated_at) \
             VALUES (?1, ?2, 'verified_single_match', 'exhaustive', 'then', CAST(?3 AS BLOB), 'x', 'x')",
            params![ids[0], OLD, facts],
        )
        .unwrap();
    let rest = |database: &Database| -> (String, String, String) {
        database
            .connection
            .query_row(
                "SELECT json_remove(CAST(facts_json AS TEXT), '$.source.source_id', \
                        '$.source.dat_path'), audited_at, verification_state \
                 FROM library_dat_identities WHERE archive_id = ?1",
                params![ids[0]],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    };
    let before = rest(&database);
    database
        .relink_results_to_unchanged_lists(&[installed(NEW, SAME)])
        .unwrap();
    assert_eq!(rest(&database), before);
    assert_eq!(
        source_of(&database, ids[0]),
        (NEW.to_string(), Some(NEW.to_string()))
    );
}

#[test]
fn a_result_without_a_list_digest_is_never_moved() {
    let (mut database, ids) = library();
    database
        .connection
        .execute(
            "INSERT INTO library_dat_identities \
             (archive_id, dat_source_id, verification_state, completeness, audited_at, \
              facts_json, created_at, updated_at) \
             VALUES (?1, ?2, 'verified_single_match', 'exhaustive', 'then', X'7B7D', 'x', 'x')",
            params![ids[0], OLD],
        )
        .unwrap();
    let report = database
        .relink_results_to_unchanged_lists(&[installed(NEW, SAME)])
        .unwrap();
    assert_eq!((report.relinked, report.no_digest), (0, 1));
    assert_eq!(source_of(&database, ids[0]).0, OLD);
}

/// A save of results already read waits out a second writer instead of
/// reporting the games as not checked, and says plainly when the wait runs out.
#[test]
fn a_busy_library_is_waited_for_and_a_wait_that_runs_out_says_nothing_was_saved() {
    let (mut db, _) = library();
    db.connection
        .busy_timeout(Duration::from_millis(10))
        .unwrap();
    let path = db.connection.path().map(std::path::PathBuf::from).unwrap();
    let write = |db: &mut Database| -> Result<()> {
        let tx = db
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| db_error("failed to start library DAT identity transaction", error))?;
        tx.commit()
            .map_err(|error| db_error("failed to commit library DAT identity transaction", error))
    };
    let hold = |millis: u64| {
        let path = path.clone();
        let (held, wait) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let other = Connection::open(path).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            held.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(millis));
            other.execute_batch("ROLLBACK").unwrap();
        });
        wait.recv().unwrap();
        writer
    };
    // Without the wait the save is refused as busy ...
    let writer = hold(300);
    let refused = write(&mut db).unwrap_err().to_string();
    assert!(says_library_is_busy(&refused), "{refused}");
    writer.join().unwrap();
    // ... with it, the same save goes through once the other writer is done.
    let writer = hold(300);
    retry_while_library_busy(7, || write(&mut db)).expect("saved after the wait");
    writer.join().unwrap();
    // A writer that never lets go: not saved, with the count, and how to go on.
    let writer = hold(3000);
    let text = retry_while_library_busy(7, || write(&mut db))
        .unwrap_err()
        .to_string();
    assert!(text.contains("Not saved"), "{text}");
    assert!(text.contains("7 checked game"), "{text}");
    assert!(text.contains("Check again"), "{text}");
    writer.join().unwrap();
}

/// The Rename page marks what was saved about each game when it made its row,
/// and makes again the rows whose mark changed. A relink moves the result to
/// another list id: that must change the mark, or a page opened before the
/// relink keeps saying "not checked" for a game whose result only moved.
#[test]
fn a_relinked_result_changes_the_mark_a_page_made_its_row_with() {
    let (mut database, ids) = library();
    save(&database, ids[0], OLD, "verified_single_match", SAME);
    save(
        &database,
        ids[1],
        "tosec-pack-cccccccccccccccccccccccc",
        "verified_single_match",
        OTHER,
    );
    let before: Vec<u64> = ids
        .iter()
        .map(|id| database.dat_evidence_mark(*id).unwrap())
        .collect();
    database
        .relink_results_to_unchanged_lists(&[installed(NEW, SAME)])
        .unwrap();
    let after: Vec<u64> = ids
        .iter()
        .map(|id| database.dat_evidence_mark(*id).unwrap())
        .collect();
    assert_ne!(before[0], after[0], "the moved result must show as changed");
    assert_eq!(
        before[1], after[1],
        "a result that did not move is not news"
    );
}

fn save_matched(database: &Database, archive: i64, source: &str, state: &str, game: &str) {
    let facts = format!(
        r#"{{"source":{{"source_id":"{source}","catalogue_sha256":"{SAME}","ecosystem":"tosec","catalogue_names":["Sinclair ZX Spectrum - Games - [TAP]"],"dat_path":"/gone/list.dat"}},"matched_entries":[{{"source_id":"{source}","game_name":"{game}","rom_name":"{game}.tap"}}],"audited_hashes":{{"size_bytes":24}},"hash_evidence":{{"matched_algorithm":"SHA-1","matched_value":"ABCDEF"}}}}"#
    );
    database
        .connection
        .execute(
            "INSERT INTO library_dat_identities \
             (archive_id, dat_source_id, verification_state, completeness, audited_at, \
              facts_json, created_at, updated_at) \
             VALUES (?1, ?2, ?3, 'exhaustive', 'then', CAST(?4 AS BLOB), 'then', 'then')",
            params![archive, source, state, facts],
        )
        .unwrap();
}

/// A newer release of a list (other content): a verified result is read with
/// the entry it matched, and moved only by the caller's decision; a result
/// without a match is never offered (the new list may list the game now).
#[test]
fn verified_results_of_a_replaced_list_carry_their_entry_and_move_with_history() {
    let (mut database, ids) = library();
    save_matched(&database, ids[0], OLD, "verified_single_match", "Alpha");
    save_matched(&database, ids[1], OLD, "no_match", "Beta");
    let known: HashSet<&str> = [NEW].into_iter().collect();
    let gone = database.verified_results_of_gone_lists(&known).unwrap();
    assert_eq!(gone.len(), 1, "only the verified result is offered");
    let result = &gone[0];
    assert_eq!(result.archive_id, ids[0]);
    assert_eq!(result.list, "Sinclair ZX Spectrum - Games - [TAP]");
    assert_eq!(result.ecosystem, "tosec");
    assert_eq!(
        result.entry,
        ListedEntry {
            game: "Alpha".into(),
            rom: "Alpha.tap".into(),
            size: 24,
            algorithm: "sha-1".into(),
            value: "abcdef".into(),
        }
    );
    let list = installed(NEW, OTHER);
    let report = database
        .relink_results_by_entry(&[(result, &list, None, None)])
        .unwrap();
    assert_eq!(report.relinked, 1);
    assert_eq!(
        source_of(&database, ids[0]),
        (NEW.to_string(), Some(NEW.to_string()))
    );
    let digest: String = database
        .connection
        .query_row(
            "SELECT json_extract(CAST(facts_json AS TEXT), '$.source.catalogue_sha256') \
             FROM library_dat_identities WHERE archive_id = ?1",
            params![ids[0]],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        digest, OTHER,
        "the result now names the list it is valid in"
    );
    let kept: i64 = database
        .connection
        .query_row(
            "SELECT COUNT(*) FROM library_dat_identity_history \
             WHERE dat_source_id = ?1 AND replaced_by_state = 'relinked_by_entry'",
            params![OLD],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(kept, 1);
    // The no-match result stays with the list it came from.
    assert_eq!(source_of(&database, ids[1]).0, OLD.to_string());
}

/// A check saves a game's result anew between the reading and the move: that
/// answer stays as it was saved, under its own list, and is counted as left.
#[test]
fn a_result_saved_anew_meanwhile_is_never_given_another_list() {
    let (mut database, ids) = library();
    save_matched(&database, ids[0], OLD, "verified_single_match", "Alpha");
    save_matched(&database, ids[1], OLD, "verified_single_match", "Beta");
    let known: HashSet<&str> = [NEW].into_iter().collect();
    let gone = database.verified_results_of_gone_lists(&known).unwrap();
    assert_eq!(gone.len(), 2);
    database
        .connection
        .execute(
            "UPDATE library_dat_identities SET updated_at = 'now' WHERE archive_id = ?1",
            params![ids[0]],
        )
        .unwrap();
    // Within the same second, with another dump.
    database
        .connection
        .execute(
            "UPDATE library_dat_identities SET facts_json = CAST(json_set( \
               CAST(facts_json AS TEXT), '$.hash_evidence.matched_value', 'FEDCBA') AS BLOB) \
             WHERE archive_id = ?1",
            params![ids[1]],
        )
        .unwrap();
    let list = installed(NEW, OTHER);
    let moves: Vec<_> = (gone.iter().map(|result| (result, &list, None, None))).collect();
    let report = database.relink_results_by_entry(&moves).unwrap();
    assert_eq!((report.relinked, report.changed_meanwhile), (0, 2));
    let here = installed(OLD, OTHER);
    let keeps: Vec<_> = gone.iter().map(|result| (result, &here, None)).collect();
    let report = database.keep_results_in_updated_lists(&keeps).unwrap();
    assert_eq!((report.relinked, report.changed_meanwhile), (0, 2));
    for id in [ids[0], ids[1]] {
        assert_eq!(source_of(&database, id).0, OLD);
    }
    let history: i64 = database
        .connection
        .query_row(
            "SELECT COUNT(*) FROM library_dat_identity_history",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(history, 0);
}
