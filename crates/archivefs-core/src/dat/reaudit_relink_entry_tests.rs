//! A newer release of a list (other content, new id): a verified result is
//! kept when the very entry it matched is in the new list unchanged, from
//! the saved facts alone; one whose entry changed, and every result without
//! a match, is left for a new check.
use super::*;
use crate::dat::catalogue_selection::CatalogueRef;
use std::fs;

const NAME: &str = "Sinclair ZX Spectrum - Games - [TAP]";
const ALPHA: &str = "1111111111111111111111111111111111111111";
const BETA_THEN: &str = "2222222222222222222222222222222222222222";
const BETA_NOW: &str = "3333333333333333333333333333333333333333";

fn dat(beta: &str) -> String {
    dat_with(beta, "")
}

fn dat_with(beta: &str, more: &str) -> String {
    format!(
        r#"<?xml version="1.0"?>
<datafile>
  <header><name>{NAME}</name><description>{NAME}</description><version>2026-12-29</version></header>
  <game name="Alpha"><description>Alpha</description><rom name="Alpha.tap" size="24" crc="0000000a" sha1="{ALPHA}"/></game>
  <game name="Beta"><description>Beta</description><rom name="Beta.tap" size="24" crc="0000000b" sha1="{beta}"/></game>
{more}</datafile>
"#
    )
}

fn save(db: &Database, archive: i64, ecosystem: &str, state: &str, game: &str, sha1: &str) {
    let facts = format!(
        r#"{{"source":{{"source_id":"tosec-pack-old","catalogue_sha256":"{}","ecosystem":"{ecosystem}","catalogue_names":["{NAME}"],"dat_path":"/gone/list.dat"}},"matched_entries":[{{"source_id":"tosec-pack-old","game_name":"{game}","rom_name":"{game}.tap"}}],"audited_hashes":{{"size_bytes":24}},"hash_evidence":{{"matched_algorithm":"SHA-1","matched_value":"{sha1}"}}}}"#,
        "9".repeat(64)
    );
    db.connection_for_tests()
        .execute(
            "INSERT INTO library_dat_identities \
             (archive_id, dat_source_id, verification_state, completeness, audited_at, \
              facts_json, created_at, updated_at) \
             VALUES (?1, 'tosec-pack-old', ?2, 'exhaustive', 'then', CAST(?3 AS BLOB), 'then', 'then')",
            rusqlite::params![archive, state, facts],
        )
        .unwrap();
}

fn source_of(path: &Path, archive: i64) -> String {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT dat_source_id FROM library_dat_identities WHERE archive_id = ?1",
            [archive],
            |row| row.get(0),
        )
        .unwrap()
}

struct Run {
    _root: tempfile::TempDir,
    db: PathBuf,
    ids: Vec<i64>,
    report: crate::database::RelinkReport,
}

/// Three games verified against an older list, then the newer list
/// `list_text` installed under a new id and the carry-over run.
fn run(list_text: String) -> Run {
    run_installed_as(list_text, "tosec-pack-new")
}

/// The same, with the newer list installed under `installed_id`.
fn run_installed_as(list_text: String, installed_id: &str) -> Run {
    run_beside(list_text, installed_id, None)
}

/// The same, with an older revision of the list in use beside the newer one.
fn run_beside(list_text: String, installed_id: &str, older: Option<String>) -> Run {
    let root = tempfile::tempdir().unwrap();
    let games = root.path().join("games").join("zx");
    fs::create_dir_all(&games).unwrap();
    for name in ["Alpha.tap", "Beta.tap", "Gamma.tap"] {
        fs::write(games.join(name), name.as_bytes()).unwrap();
    }
    let config = crate::Config {
        configured_source_roots: Some(vec![root.path().join("games")]),
        source_folders: vec![root.path().join("games")],
        mount_root: root.path().join("mount"),
        ratarmount_bin: "ratarmount".into(),
        master_rom_root: None,
    };
    let db_path = root.path().join("library.sqlite3");
    let mut db = Database::open_or_create(&db_path).unwrap();
    crate::scan_and_persist(&mut db, &config, "test").unwrap();
    let ids: Vec<i64> = db
        .load_archives()
        .unwrap()
        .into_iter()
        .map(|a| a.id)
        .collect();
    let list_path = root.path().join(format!("{NAME} (TOSEC-v2026-12-29).dat"));
    fs::write(&list_path, list_text).unwrap();
    let ecosystem = serde_json::to_value(
        crate::dat::parsers::parse_dat_file(&list_path, crate::dat::limits::DatLimits::default())
            .unwrap()
            .dat
            .source
            .ecosystem,
    )
    .unwrap()
    .as_str()
    .unwrap()
    .to_string();
    save(
        &db,
        ids[0],
        &ecosystem,
        "verified_single_match",
        "Alpha",
        ALPHA,
    );
    save(
        &db,
        ids[1],
        &ecosystem,
        "verified_single_match",
        "Beta",
        BETA_THEN,
    );
    save(&db, ids[2], &ecosystem, "no_match", "Gamma", ALPHA);
    drop(db);
    let digest = crate::save_continuity::sha256_hex(&fs::read(&list_path).unwrap());
    let mut configured: HashMap<String, ConfiguredCatalogue> = [(
        installed_id.to_string(),
        ConfiguredCatalogue {
            reference: CatalogueRef::local(installed_id),
            source_id: installed_id.into(),
            display_name: NAME.into(),
            path: list_path.clone(),
            kind: DatSourceKind::File,
            sha256: Some(digest),
            revision: Some("2026-12-29".into()),
            needs_system: false,
            older_part: false,
            naming: Default::default(),
        },
    )]
    .into_iter()
    .collect();
    if let Some(older) = older {
        let path = root.path().join("older.dat");
        fs::write(&path, &older).unwrap();
        let mut list = configured[installed_id].clone();
        list.reference = CatalogueRef::local("older");
        list.source_id = "older".into();
        list.path = path;
        list.sha256 = Some(crate::save_continuity::sha256_hex(older.as_bytes()));
        configured.insert("older".into(), list);
    }
    let report = relink_saved_results(&db_path, &configured, &HashMap::new()).unwrap();
    Run {
        _root: root,
        db: db_path,
        ids,
        report,
    }
}

#[test]
fn a_verified_result_is_kept_when_its_entry_is_in_the_newer_list_unchanged() {
    let Run {
        db: db_path,
        ids,
        report,
        _root: _kept,
    } = run(dat(BETA_NOW));
    assert_eq!(report.relinked, 1, "{report:?}");
    assert_eq!(
        source_of(&db_path, ids[0]),
        "tosec-pack-new",
        "Alpha's entry is unchanged"
    );
    assert_eq!(
        source_of(&db_path, ids[1]),
        "tosec-pack-old",
        "Beta's entry changed"
    );
    assert_eq!(
        source_of(&db_path, ids[2]),
        "tosec-pack-old",
        "no match is never carried"
    );
}

/// The newer list dropped Beta's dump, and the older revision stays in use for
/// it: both games stay verified, each by the list that has its entry.
#[test]
fn a_dropped_entry_keeps_its_result_by_the_older_revision() {
    let older: String = dat(BETA_THEN)
        .replace("2026-12-29", "2026-01-01")
        .lines()
        .filter(|line| !line.contains("Alpha"))
        .collect();
    let run = run_beside(dat(BETA_NOW), "tosec-pack-new", Some(older));
    assert_eq!(run.report.relinked, 2, "{:?}", run.report);
    assert_eq!(source_of(&run.db, run.ids[0]), "tosec-pack-new");
    assert_eq!(source_of(&run.db, run.ids[1]), "older");
    assert_eq!(source_of(&run.db, run.ids[2]), "tosec-pack-old");
}

/// A newer list that gives the same dump to a second game too: a new check
/// would say "several matches", so the single match is not carried.
#[test]
fn a_result_is_not_carried_when_the_newer_list_gives_its_dump_to_another_game_too() {
    let twin = format!(
        "  <game name=\"Alpha (Rev 1)\"><description>Alpha</description><rom name=\"Alpha (Rev 1).tap\" size=\"24\" crc=\"0000000c\" sha1=\"{ALPHA}\"/></game>\n"
    );
    let Run {
        db,
        ids,
        report,
        _root: _kept,
    } = run(dat_with(BETA_NOW, &twin));
    assert_eq!(report.relinked, 0, "{report:?}");
    assert_eq!(source_of(&db, ids[0]), "tosec-pack-old");
}

/// The digest a result names for its list, and whether it is marked stale.
fn list_digest_of(path: &Path, archive: i64) -> (String, bool) {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row(
            "SELECT json_extract(CAST(facts_json AS TEXT), '$.source.catalogue_sha256'), \
                    revision_marked_stale FROM library_dat_identities WHERE archive_id = ?1",
            [archive],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

/// A managed list updated in place keeps its id and gets new content. The
/// verified game whose entry is unchanged stays verified against the new
/// content without being read; the one whose entry changed, and the game
/// without a match, are left for a new check.
#[test]
fn a_list_updated_in_place_keeps_the_verified_results_whose_entries_did_not_change() {
    let Run {
        db,
        ids,
        report,
        _root: _kept,
    } = run_installed_as(dat(BETA_NOW), "tosec-pack-old");
    let then = "9".repeat(64);
    assert_eq!(report.relinked, 1, "{report:?}");
    let (alpha, stale) = list_digest_of(&db, ids[0]);
    assert_ne!(
        alpha, then,
        "Alpha's entry is unchanged: it names the new content"
    );
    assert!(!stale);
    assert_eq!(list_digest_of(&db, ids[1]).0, then, "Beta's entry changed");
    assert_eq!(
        list_digest_of(&db, ids[2]).0,
        then,
        "no match is never carried"
    );
    let history: i64 = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM library_dat_identity_history \
             WHERE replaced_by_state = 'relinked_by_entry'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(history, 1, "the earlier row is kept in the history");
}

/// The ids of a No-Intro pack begin anew with each pack, so the id a result
/// names is soon another list's. Nothing is read from a game, and Undo brings
/// the earlier list and its results back.
#[test]
fn results_find_their_list_when_its_id_is_another_lists_now() {
    let run = run_installed_as(dat(BETA_THEN), "1");
    let root = run.db.parent().unwrap();
    let put = |file: &str, text: String| {
        let path = root.join(format!("{file}.dat"));
        fs::write(&path, &text).unwrap();
        (path, crate::save_continuity::sha256_hex(text.as_bytes()))
    };
    let list = |id: &str, name: &str, (path, sha256): &(PathBuf, String)| {
        (
            id.to_string(),
            ConfiguredCatalogue {
                reference: CatalogueRef::local(id),
                source_id: id.into(),
                display_name: name.into(),
                path: path.clone(),
                kind: DatSourceKind::File,
                sha256: Some(sha256.clone()),
                // As in real use: a list file has its version inside only.
                revision: None,
                needs_system: false,
                older_part: false,
                naming: Default::default(),
            },
        )
    };
    let first = put("first", dat(BETA_THEN));
    let other = put("other", dat(BETA_NOW).replace(NAME, "Another System"));
    let newer = put("newer", dat(BETA_NOW).replace("2026-12-29", "2026-12-30"));
    let older: String = dat(BETA_THEN)
        .lines()
        .filter(|line| !line.contains("Alpha"))
        .collect();
    let older = put("older", older.replace("2026-12-29", "2026-01-01"));

    let before: HashMap<_, _> =
        [list("0", "Another System", &other), list("1", NAME, &first)].into();
    relink_saved_results(&run.db, &before, &HashMap::new()).unwrap();
    let is = |game: usize, id: &str, list: &(PathBuf, String)| {
        assert_eq!(source_of(&run.db, run.ids[game]), id);
        let (digest, stale) = list_digest_of(&run.db, run.ids[game]);
        assert_eq!(digest, list.1);
        assert!(!stale);
    };
    is(0, "1", &first);
    is(1, "1", &first);

    // The lists in another order, and Beta's dump only in the older revision.
    let after: HashMap<_, _> = [
        list("0", NAME, &newer),
        list("1", "Another System", &other),
        list("2", NAME, &older),
    ]
    .into();
    relink_saved_results(&run.db, &after, &HashMap::new()).unwrap();
    is(0, "0", &newer);
    is(1, "2", &older);
    let revision: String = rusqlite::Connection::open(&run.db)
        .unwrap()
        .query_row(
            "SELECT source_revision FROM library_dat_identities WHERE archive_id = ?1",
            [run.ids[1]],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(revision, "2026-01-01", "the older one's own date");
    let revision: String = rusqlite::Connection::open(&run.db)
        .unwrap()
        .query_row(
            "SELECT source_revision FROM library_dat_identities WHERE archive_id = ?1",
            [run.ids[0]],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(revision, "2026-12-30", "the newer one's");
    // A list that has Beta by its CRC only cannot prove it; the older one can.
    let crc_only = put(
        "crc",
        dat(BETA_THEN).replace(&format!(" sha1=\"{BETA_THEN}\""), ""),
    );
    let mut by_crc = after.clone();
    by_crc.extend([list("0", NAME, &crc_only)]);
    relink_saved_results(&run.db, &by_crc, &HashMap::new()).unwrap();
    is(0, "0", &crc_only);
    is(1, "2", &older);
    relink_saved_results(&run.db, &after, &HashMap::new()).unwrap();

    let again = relink_saved_results(&run.db, &after, &HashMap::new()).unwrap();
    assert_eq!(again.relinked, 0, "{again:?}");

    relink_saved_results(&run.db, &before, &HashMap::new()).unwrap();
    is(0, "1", &first);
    is(1, "1", &first);
}

/// A pack taken in again keeps its lists in a new place, and the save marks
/// their results stale. With the same content they stay verified; a mark made
/// while the list stays where it is was meant, and stays.
#[test]
fn a_list_that_only_moved_keeps_its_results_current() {
    let run = run_installed_as(dat(BETA_THEN), "pack-1");
    let root = run.db.parent().unwrap();
    let place = |folder: &str| {
        let folder = root.join(folder);
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("list.dat");
        fs::write(&path, dat(BETA_THEN)).unwrap();
        path
    };
    let installed = |path: &Path| -> HashMap<String, ConfiguredCatalogue> {
        let list = ConfiguredCatalogue {
            reference: CatalogueRef::local("pack-1"),
            source_id: "pack-1".into(),
            display_name: NAME.into(),
            path: path.into(),
            kind: DatSourceKind::File,
            sha256: Some(crate::save_continuity::sha256_hex(&fs::read(path).unwrap())),
            revision: Some("2026-12-29".into()),
            needs_system: false,
            older_part: false,
            naming: Default::default(),
        };
        [("pack-1".to_string(), list)].into()
    };
    let mark = || {
        let mut db = Database::open_or_create(&run.db).unwrap();
        let marked = db.mark_library_dat_identities_stale_for_source("pack-1");
        assert_eq!(marked.unwrap(), 2);
    };
    let stale = |game: usize| list_digest_of(&run.db, run.ids[game]).1;
    let moved = installed(&place("new"));
    mark();
    assert!(stale(0) && stale(1));
    // The person took the list's system back: nothing vouches for the games.
    let mut without = moved.clone();
    without.get_mut("pack-1").unwrap().needs_system = true;
    relink_saved_results(&run.db, &without, &HashMap::new()).unwrap();
    assert!(stale(0) && stale(1));
    // For another system than when the games were checked: checked again.
    let other = [("pack-1".to_string(), "Another".to_string())].into();
    relink_saved_results(&run.db, &moved, &other).unwrap();
    assert!(stale(0) && stale(1));
    relink_saved_results(&run.db, &moved, &HashMap::new()).unwrap();
    assert!(!stale(0) && !stale(1));

    mark();
    relink_saved_results(&run.db, &moved, &HashMap::new()).unwrap();
    assert!(stale(0) && stale(1), "the list is where it was");
}

/// Lists that were just saved: what still holds is carried over, only the rest
/// is marked, and doing it again after EmuWiz was closed changes nothing.
#[test]
fn only_what_cannot_be_carried_over_is_marked_and_nothing_is_moved_twice() {
    let run = run(dat(BETA_NOW));
    let path = run._root.path().join("next.dat");
    let text = dat(BETA_NOW).replace("2026-12-29", "2026-12-30");
    fs::write(&path, &text).unwrap();
    let sha256 = crate::save_continuity::sha256_hex(text.as_bytes());
    let list = ConfiguredCatalogue {
        reference: CatalogueRef::local("tosec-pack-new"),
        source_id: "tosec-pack-new".into(),
        display_name: NAME.into(),
        path,
        kind: DatSourceKind::File,
        sha256: Some(sha256.clone()),
        revision: None,
        needs_system: false,
        older_part: false,
        naming: Default::default(),
    };
    let lists: HashMap<_, _> = [("tosec-pack-new".to_string(), list)].into();
    let changed = ["tosec-pack-new".to_string(), "tosec-pack-old".to_string()];
    let history = || -> i64 {
        rusqlite::Connection::open(&run.db)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM library_dat_identity_history",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    let mut kept = None;
    for _ in 0..2 {
        carry_over_then_mark(&run.db, &lists, &HashMap::new(), &changed).unwrap();
        assert_eq!(
            list_digest_of(&run.db, run.ids[0]),
            (sha256.clone(), false),
            "Alpha stays verified"
        );
        for waits in [1, 2] {
            assert!(list_digest_of(&run.db, run.ids[waits]).1);
        }
        assert_eq!(*kept.get_or_insert_with(history), history());
    }
}

/// The same list at a new place, and nothing marked before: its results stay
/// as good as they were and name the new place, and a second time nothing is
/// left to do. So it is with a list that is not for a system yet.
#[test]
fn a_moved_list_keeps_its_results_and_they_name_the_new_place() {
    let run = run(dat(BETA_NOW));
    let text = dat(BETA_NOW);
    let path = run._root.path().join("moved.dat");
    fs::write(&path, &text).unwrap();
    let list = ConfiguredCatalogue {
        reference: CatalogueRef::local("tosec-pack-new"),
        source_id: "tosec-pack-new".into(),
        display_name: NAME.into(),
        path: path.clone(),
        kind: DatSourceKind::File,
        sha256: Some(crate::save_continuity::sha256_hex(text.as_bytes())),
        revision: None,
        needs_system: true,
        older_part: false,
        naming: Default::default(),
    };
    let lists: HashMap<_, _> = [("tosec-pack-new".to_string(), list)].into();
    let row = || -> (String, bool, String) {
        rusqlite::Connection::open(&run.db)
            .unwrap()
            .query_row(
                "SELECT json_extract(CAST(facts_json AS TEXT), '$.source.dat_path'), \
                        revision_marked_stale, CAST(facts_json AS TEXT) \
                 FROM library_dat_identities WHERE archive_id = ?1",
                [run.ids[0]],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    };
    assert_ne!(row().0, path.to_string_lossy());
    let changed = ["tosec-pack-new".to_string()];
    carry_over_then_mark(&run.db, &lists, &HashMap::new(), &changed).unwrap();
    let once = row();
    assert_eq!((once.0.as_str(), once.1), (&*path.to_string_lossy(), false));
    carry_over_then_mark(&run.db, &lists, &HashMap::new(), &changed).unwrap();
    assert_eq!(row(), once);
}

/// More results than one portion holds: all are moved.
#[test]
fn results_are_moved_in_portions_and_none_is_left() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("library.sqlite3");
    let db = Database::open_or_create(&path).unwrap();
    let many = 2_050;
    let mut connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .pragma_update(None, "foreign_keys", false)
        .unwrap();
    drop(db);
    let transaction = connection.transaction().unwrap();
    for archive in 1..=many {
        transaction
            .execute(
                "INSERT INTO library_dat_identities \
                 (archive_id, dat_source_id, verification_state, completeness, audited_at, \
                  facts_json, created_at, updated_at) \
                 VALUES (?1, 'old', 'verified_single_match', 'exhaustive', 'then', \
                         CAST('{\"source\":{\"catalogue_sha256\":\"same\"}}' AS BLOB), 'then', 'then')",
                [archive],
            )
            .unwrap();
    }
    transaction.commit().unwrap();
    drop(connection);
    let mut db = Database::open_or_create(&path).unwrap();
    db.connection_for_tests()
        .pragma_update(None, "foreign_keys", false)
        .unwrap();
    let report = db
        .relink_results_to_unchanged_lists(&[crate::database::InstalledList {
            source_id: "new".into(),
            sha256: "same".into(),
            path: "/new/list.dat".into(),
        }])
        .unwrap();
    assert_eq!(report.relinked, many as usize);
}
