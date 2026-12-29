//! Saving a validated catalogue's expected list while the library is busy
//! with other work (such as the identification pass writing its batches).
use super::*;
use crate::dat::limits::DatLimits;
use crate::dat::sources::{DatSourceEntry, DatSourceKind};

const SOURCE: &str = "no-intro-busy-test";

fn dat_with(names: &[&str]) -> String {
    let games: String = names
        .iter()
        .map(|name| {
            format!(
                r#"<game name="{name}"><rom name="{name}.bin" size="4" crc="00000001" md5="00000000000000000000000000000001" sha1="0000000000000000000000000000000000000001"/></game>"#
            )
        })
        .collect();
    format!(
        r#"<?xml version="1.0"?><datafile><header><name>Test - System</name><version>2026-12-29</version><author>test</author></header>{games}</datafile>"#
    )
}

fn validated(
    root: &std::path::Path,
    names: &[&str],
) -> (
    crate::dat::sources::validation::DatValidationReport,
    crate::dat::expected_inventory::ExpectedDatInventoryProjection,
) {
    let path = root.join("list.dat");
    std::fs::write(&path, dat_with(names)).unwrap();
    crate::dat::sources::validate_dat_source(
        &DatSourceEntry::new(SOURCE.into(), "Busy test".into(), path, DatSourceKind::File),
        DatLimits::default(),
    )
}

/// Another connection holds the library's write lock for `millis`.
fn hold_write_lock(path: &std::path::Path, millis: u64) -> std::thread::JoinHandle<()> {
    let path = path.to_path_buf();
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
}

fn open(root: &std::path::Path) -> Database {
    let database = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    // The library's real wait is five seconds; a short one keeps the test quick
    // and still shorter than the other writer's hold.
    database
        .connection
        .busy_timeout(Duration::from_millis(10))
        .unwrap();
    database
}

/// A save that meets another writer waits for it and then goes through: the
/// validation is not lost because identification was writing at that moment.
#[test]
fn a_catalogue_save_waits_for_another_writer_and_then_saves() {
    let root = tempfile::tempdir().unwrap();
    let mut database = open(root.path());
    let (report, expected) = validated(root.path(), &["Orbit (USA)", "Comet (Europe)"]);
    let writer = hold_write_lock(&root.path().join("library.sqlite3"), 300);
    let written = database
        .persist_validated_dat_inventory(&report, &expected)
        .expect("saved after the other writer let go");
    writer.join().unwrap();
    assert_eq!(written, 2);
    assert_eq!(database.expected_dat_entry_count(SOURCE).unwrap(), 2);
}

/// A writer that never lets go within the wait: the save says so plainly, and
/// the catalogue's earlier saved list is exactly as it was.
#[test]
fn a_catalogue_save_that_cannot_get_the_library_leaves_the_earlier_list_untouched() {
    let root = tempfile::tempdir().unwrap();
    let mut database = open(root.path());
    let (report, expected) = validated(root.path(), &["Orbit (USA)", "Comet (Europe)"]);
    database
        .persist_validated_dat_inventory(&report, &expected)
        .unwrap();
    let mut before = database.expected_dat_entry_names(SOURCE).unwrap();
    before.sort();
    let (report, expected) = validated(root.path(), &["Nova (Japan)", "Pulsar (World)", "Quasar"]);
    let writer = hold_write_lock(&root.path().join("library.sqlite3"), 4000);
    let text = database
        .persist_validated_dat_inventory(&report, &expected)
        .unwrap_err()
        .to_string();
    writer.join().unwrap();
    assert!(text.contains("Not saved"), "{text}");
    assert!(says_library_is_busy(&text), "{text}");
    assert!(text.contains("previous saved list is unchanged"), "{text}");
    let mut after = database.expected_dat_entry_names(SOURCE).unwrap();
    after.sort();
    assert_eq!(before, after);
    assert_eq!(database.expected_dat_entry_count(SOURCE).unwrap(), 2);
}
