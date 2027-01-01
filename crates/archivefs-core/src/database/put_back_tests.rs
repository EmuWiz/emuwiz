//! A file that was moved aside and put back keeps its saved check; a file
//! that changed meanwhile does not.
use super::*;
use crate::dat::rename_apply::identity::capture_identity;
use crate::dat::rename_apply::model::{EntryState, TransactionEntry};
use std::sync::atomic::AtomicBool;

struct Fixture {
    temp: tempfile::TempDir,
    db: Database,
    path: PathBuf,
    archive: i64,
    entry: TransactionEntry,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        fs::create_dir(&root).unwrap();
        let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let source = db.list_source_folders().unwrap()[0].id;
        let path = root.join("Game.gb");
        fs::write(&path, b"the game").unwrap();
        let archive = Archive::from_path_in_root(&path, &root).unwrap();
        let archive = db
            .upsert_archive(source, &root, &archive)
            .unwrap()
            .archive_id;
        let hashes = crate::identity_source::hashing::hash_file(
            &path,
            &crate::safe_read::TrustedRoots::none(),
            None,
        )
        .unwrap();
        let facts = serde_json::json!({
            "audited_hashes": {"sha1": hashes.sha1, "size_bytes": 8},
            "audit_file": hashes.fingerprint,
        });
        db.connection
            .execute(
                "INSERT INTO library_dat_identities(archive_id,dat_source_id,verification_state,\
                 completeness,audited_at,facts_json,created_at,updated_at) \
                 VALUES(?1,'s','verified','complete','t',?2,'t','t')",
                params![archive, serde_json::to_vec(&facts).unwrap()],
            )
            .unwrap();
        let entry = TransactionEntry {
            source_path: path.clone(),
            destination_path: temp.path().join("aside.gb"),
            original_basename: "Game.gb".into(),
            proposed_basename: "aside.gb".into(),
            identity: capture_identity(&path).unwrap(),
            operation: Default::default(),
            preflight_passed: true,
            preflight_failures: Vec::new(),
            state: EntryState::RolledBack,
            failure_reason: None,
            applied_at_unix: Some(1),
            rolled_back_at_unix: Some(1),
            unknown: Default::default(),
        };
        Self {
            temp,
            db,
            path,
            archive,
            entry,
        }
    }

    /// The move to another folder and back, with `meanwhile` in between.
    fn aside_and_back(&self, meanwhile: impl Fn(&Path)) {
        let aside = self.temp.path().join("aside.gb");
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::rename(&self.path, &aside).unwrap();
        meanwhile(&aside);
        fs::rename(&aside, &self.path).unwrap();
    }

    fn is_current(&self) -> bool {
        let stored: Vec<u8> = self
            .db
            .connection
            .query_row(
                "SELECT facts_json FROM library_dat_identities WHERE archive_id=?1",
                [self.archive],
                |r| r.get(0),
            )
            .unwrap();
        let facts: serde_json::Value = serde_json::from_slice(&stored).unwrap();
        let recorded: FileFingerprint =
            serde_json::from_value(facts["audit_file"].clone()).unwrap();
        recorded.still_current()
    }

    fn confirm(&self) -> usize {
        reattest_put_back(self.db.path(), &[&self.entry], &AtomicBool::new(false)).unwrap()
    }
}

#[test]
fn a_file_put_back_unchanged_keeps_its_saved_check() {
    let f = Fixture::new();
    f.aside_and_back(|_| {});
    assert!(!f.is_current(), "the moves changed the change time");
    assert_eq!(f.confirm(), 1);
    assert!(f.is_current());
    assert_eq!(f.confirm(), 0, "nothing is left to do");
}

#[test]
fn a_file_with_other_contents_and_the_old_date_is_checked_again() {
    let f = Fixture::new();
    f.aside_and_back(|aside| {
        let date = fs::metadata(aside).unwrap().modified().unwrap();
        fs::write(aside, b"new game").unwrap();
        fs::File::options()
            .write(true)
            .open(aside)
            .unwrap()
            .set_modified(date)
            .unwrap();
    });
    assert_eq!(f.confirm(), 0);
    assert!(!f.is_current());
}
