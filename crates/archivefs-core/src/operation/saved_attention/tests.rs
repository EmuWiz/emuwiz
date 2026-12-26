use super::*;
use std::fs;

struct Fixture {
    root: tempfile::TempDir,
    database: PathBuf,
    receipts: AttentionReceiptPaths,
    saved: SavedAttention,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("data/library.sqlite3");
    let folder = |name: &str| {
        let path = root.path().join(name);
        fs::create_dir(&path).unwrap();
        Some(path)
    };
    let receipts = AttentionReceiptPaths {
        rename: folder("rename"),
        library_views: folder("views"),
        shared_apply: folder("shared"),
        database: Some(database.clone()),
    };
    drop(crate::Database::open_or_create(&database).unwrap());
    Fixture {
        root,
        database,
        receipts,
        // The files here were made a moment ago; the wait has its own test.
        saved: SavedAttention {
            settled_after: 0,
            ..SavedAttention::default()
        },
    }
}

impl Fixture {
    fn load(&mut self) -> AttentionSnapshot {
        self.saved.load(Some(&self.database), &self.receipts)
    }

    /// The same evidence read from nothing, as every look did before.
    fn fresh(&self) -> AttentionSnapshot {
        SavedAttention::default().load(Some(&self.database), &self.receipts)
    }

    fn reads(&self) -> (usize, usize) {
        (self.saved.library_reads, self.saved.receipt_reads)
    }

    /// A connection of its own, as another EmuWiz process has.
    fn other_process(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(&self.database).unwrap()
    }

    fn view_receipt(&self, name: &str, view: &str, success: bool) {
        let receipt = crate::LibraryViewHistoryRecord {
            schema_version: 1,
            timestamp: "2026-01-01T00:00:00Z".into(),
            operation: crate::LibraryViewHistoryOperation::Apply,
            view_id: view.into(),
            view_name: "Test view".into(),
            profile_kind: crate::FrontendProfileKind::Generic,
            destination_root: "/absent/destination".into(),
            manifest_path: "/absent/manifest".into(),
            planned_count: 3,
            created: 0,
            repaired: 0,
            removed: 0,
            unchanged: 0,
            failed: 3,
            skipped_or_collision: Some(0),
            success,
            warnings: Vec::new(),
        };
        fs::write(
            self.root.path().join("views").join(name),
            serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap();
    }
}

fn add_failed_source(connection: &rusqlite::Connection, id: i64) {
    connection
        .execute(
            "INSERT INTO source_folders(id,path,first_seen_at,last_seen_in_config_at,last_scan_status) \
             VALUES(?1,CAST('/roms/'||?1 AS BLOB),'2026-01-01','2026-01-01','failed')",
            [id],
        )
        .unwrap();
}

fn assert_same(kept: &AttentionSnapshot, fresh: &AttentionSnapshot) {
    let items = |snapshot: &AttentionSnapshot| snapshot.items().cloned().collect::<Vec<_>>();
    assert_eq!(items(kept), items(fresh));
    assert_eq!(kept.coverage_notes, fresh.coverage_notes);
    assert_eq!(kept.source_rows, fresh.source_rows);
    assert_eq!(kept.limited, fresh.limited);
}

fn problems(snapshot: &AttentionSnapshot) -> usize {
    snapshot.counts().iter().sum()
}

#[test]
fn an_unchanged_library_is_not_read_again() {
    let mut f = fixture();
    add_failed_source(&f.other_process(), 1);
    f.view_receipt("a.json", "view-1", false);
    let first = f.load();
    assert_eq!(problems(&first), 2);
    for _ in 0..3 {
        assert_same(&f.load(), &first);
    }
    assert_eq!(f.reads(), (1, 1));
    assert_same(&f.load(), &f.fresh());
}

#[test]
fn a_change_by_another_process_shows_at_the_next_look() {
    for journal in ["delete", "wal"] {
        let mut f = fixture();
        let other = f.other_process();
        other.pragma_update(None, "journal_mode", journal).unwrap();
        assert_eq!(problems(&f.load()), 0);
        // The connection stays open, so in "wal" the library file itself is
        // not touched: only the log beside it is.
        for sources in 1..=3 {
            add_failed_source(&other, sources);
            let now = f.load();
            assert_eq!(problems(&now), sources as usize, "{journal}");
            assert_same(&now, &f.fresh());
        }
        f.load();
        assert_eq!(f.reads(), (4, 1), "{journal}: the receipts did not change");
    }
}

#[test]
fn a_new_changed_or_removed_receipt_is_read_without_reading_the_library() {
    let mut f = fixture();
    assert_eq!(problems(&f.load()), 0);
    f.view_receipt("a.json", "view-1", false);
    assert_eq!(problems(&f.load()), 1);
    f.view_receipt("b.json", "view-2", false);
    assert_eq!(problems(&f.load()), 2);
    f.view_receipt("b.json", "view-2", true);
    let now = f.load();
    assert_eq!(problems(&now), 1);
    assert_same(&now, &f.fresh());
    fs::remove_file(f.root.path().join("views/a.json")).unwrap();
    assert_eq!(problems(&f.load()), 0);
    f.load();
    assert_eq!(f.reads(), (1, 5));
}

#[test]
fn every_receipt_folder_is_watched() {
    let mut f = fixture();
    f.load();
    for (index, path) in [
        "rename/x.json",
        "views/x.json",
        "shared/x.json",
        "data/library.sqlite3.restore-1.json",
    ]
    .into_iter()
    .enumerate()
    {
        fs::write(f.root.path().join(path), b"{}").unwrap();
        assert_same(&f.load(), &f.fresh());
        assert_eq!(f.reads(), (1, index + 2), "{path}");
    }
    // Other files beside the library are not receipts.
    fs::write(f.root.path().join("data/other.json"), b"{}").unwrap();
    f.load();
    assert_eq!(f.reads(), (1, 5));
}

#[test]
fn a_file_changed_a_moment_ago_is_read_again() {
    let mut f = fixture();
    // Far longer than this test takes, so a slow computer cannot pass it.
    f.saved.settled_after = 3600;
    f.view_receipt("a.json", "view-1", false);
    f.load();
    f.load();
    assert_eq!(f.reads(), (2, 2));
}

#[test]
fn a_failed_read_is_tried_again() {
    let mut f = fixture();
    let away = f.root.path().join("away");
    fs::rename(&f.database, &away).unwrap();
    for _ in 0..2 {
        assert!(
            f.load()
                .coverage_notes
                .iter()
                .any(|note| note.contains("Catalogue evidence unavailable"))
        );
    }
    assert_eq!(f.reads().0, 2);
    fs::rename(&away, &f.database).unwrap();
    assert!(
        !f.load()
            .coverage_notes
            .iter()
            .any(|note| note.contains("Catalogue evidence unavailable"))
    );
}
