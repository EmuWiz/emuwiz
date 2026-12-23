//! A drive with another device number: the saved checks under a confirmed
//! folder. The "former" number is written into a disposable library; the
//! files are real, so whether a check holds is decided by the real rule.
use super::*;
use crate::catalogue_health::{SourceRebindReview, SourceRootBinding, own_filesystem_id};
use crate::dat::library_identity_summary::DiscFileState;
use crate::identity_source::hashing::FileFingerprint;
use serde_json::{Value, json};

const NO_MATCH: &str = "dat_catalogue_set_no_matches";
const CHECKS: &str = "library_dat_identities";

struct Fixture {
    temp: tempfile::TempDir,
    db: Database,
    root: PathBuf,
    source: i64,
    /// The number the drive has now, and the one on record.
    now: u64,
    former: u64,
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
        let first = db.review_source_rebind(source).unwrap();
        db.confirm_source_rebind(&first).unwrap();
        let now = first.current.device;
        Self {
            temp,
            db,
            root,
            source,
            now,
            former: now + 1000,
        }
    }

    /// A game and what a check of it saw, on a drive with the number `device`.
    fn game(&mut self, relative: &str, device: u64) -> (i64, Value) {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, relative).unwrap();
        let archive = Archive::from_path_in_root(&path, &self.root).unwrap();
        let id = self
            .db
            .upsert_archive(self.source, &self.root, &archive)
            .unwrap()
            .archive_id;
        (id, self.seen(&path, device))
    }

    fn seen(&self, path: &Path, device: u64) -> Value {
        let mut seen = serde_json::to_value(FileFingerprint::observe(path).unwrap()).unwrap();
        seen["object"]["device"] = device.into();
        seen
    }

    fn check(&self, archive: i64, facts: Value) {
        self.db
            .connection
            .execute(
                "INSERT INTO library_dat_identities(archive_id,dat_source_id,verification_state,\
                 completeness,audited_at,facts_json,created_at,updated_at) \
                 VALUES(?1,'s','verified','complete','t',?2,'t','t')",
                params![archive, serde_json::to_vec(&facts).unwrap()],
            )
            .unwrap();
    }

    fn facts(connection: &Connection, table: &str, archive: i64) -> Value {
        let stored: Vec<u8> = connection
            .query_row(
                &format!("SELECT facts_json FROM {table} WHERE archive_id=?1"),
                [archive],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_slice(&stored).unwrap()
    }

    fn saved(&self, archive: i64) -> Value {
        Self::facts(&self.db.connection, CHECKS, archive)
    }

    /// Records the folder as `change` leaves it, and reviews it.
    fn review_after(&self, change: impl Fn(&mut SourceRootBinding)) -> SourceRebindReview {
        let mut recorded = SourceRootBinding::inspect(&self.root).unwrap();
        change(&mut recorded);
        self.db
            .connection
            .execute(
                "UPDATE source_scan_bindings SET root_identity_json=?1",
                [serde_json::to_string(&recorded).unwrap()],
            )
            .unwrap();
        self.db.review_source_rebind(self.source).unwrap()
    }

    fn confirm(&self, review: &SourceRebindReview) -> Result<usize> {
        crate::rebind_source_after_review_at(self.db.path(), review)
    }

    fn backups(&self) -> Vec<PathBuf> {
        fs::read_dir(self.temp.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains("before-drive-number"))
            .collect()
    }
}

fn state(file: &Value) -> DiscFileState {
    DiscFileState::of(&serde_json::from_value(file.clone()).unwrap())
}

#[test]
fn the_saved_checks_of_a_proven_drive_follow_its_new_number() {
    let mut f = Fixture::new();
    let (now, former) = (f.now, f.former);
    let (kept, kept_file) = f.game("kept.zip", former);
    let (changed, changed_file) = f.game("changed.zip", former);
    let (elsewhere, elsewhere_file) = f.game("elsewhere.zip", former + 1);
    let (inside, inside_file) = f.game("other-drive/inside.zip", former);
    let (fresh, fresh_file) = f.game("fresh.zip", now);
    let (disc, sheet) = f.game("disc.zip", former);
    let (unlisted, unlisted_file) = f.game("unlisted.zip", former);
    f.check(
        kept,
        json!({"audit_file": kept_file, "raw_disks_as_dim": true}),
    );
    f.check(changed, json!({ "audit_file": changed_file }));
    f.check(elsewhere, json!({ "audit_file": elsewhere_file }));
    f.check(inside, json!({ "audit_file": inside_file }));
    f.check(fresh, json!({ "audit_file": fresh_file }));
    f.check(disc, json!({ "disc_members": [sheet, inside_file] }));
    let connection = &f.db.connection;
    let path = f.root.join("unlisted.zip");
    connection
        .execute(
            "INSERT INTO dat_catalogue_set_no_matches VALUES(?1,?2,'nes','s',1,'t',?3)",
            params![
                unlisted,
                path.as_os_str().as_bytes(),
                serde_json::to_vec(&json!({ "audit_file": unlisted_file })).unwrap()
            ],
        )
        .unwrap();
    for archive in [kept, inside] {
        connection
            .execute(
                "INSERT INTO verified_identity_facts(archive_id,kind,value,confidence,observed_at,\
                 file_device,file_inode,file_size_bytes,created_at,updated_at) \
                 VALUES(?1,'k','v','verified','t',?2,5,6,'t','t')",
                params![archive, former as i64],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO source_nested_boundaries VALUES(?1,?2,NULL)",
            params![f.source, b"other-drive".as_slice()],
        )
        .unwrap();
    let before = f.saved(kept);
    let review = f.review_after(|known| known.device = former);
    if !own_filesystem_id(review.current.device, &review.current.filesystem_id) {
        // Nothing proves a drive here (a container's overlay, FAT): nothing
        // is taken over, which the next test is about.
        assert_eq!(f.confirm(&review).unwrap(), 0);
        assert_eq!(f.saved(kept), before);
        return;
    }
    fs::write(f.root.join("changed.zip"), b"rewritten since the check").unwrap();

    assert_eq!(
        f.confirm(&review).unwrap(),
        4,
        "kept, changed, disc, unlisted"
    );

    // Only the number is another, and the file itself decides.
    let mut expected = before.clone();
    expected["audit_file"]["object"]["device"] = now.into();
    assert_eq!(f.saved(kept), expected);
    assert!(!matches!(
        state(&f.saved(kept)["audit_file"]),
        DiscFileState::Changed(_) | DiscFileState::Missing(_)
    ));
    assert_eq!(
        f.saved(kept)["audit_file"],
        serde_json::to_value(FileFingerprint::observe(&f.root.join("kept.zip")).unwrap()).unwrap()
    );
    assert!(matches!(
        state(&f.saved(changed)["audit_file"]),
        DiscFileState::Changed(_)
    ));
    let listed = Fixture::facts(&f.db.connection, NO_MATCH, unlisted);
    assert_eq!(listed["audit_file"]["object"]["device"], now);
    let members = f.saved(disc)["disc_members"].clone();
    assert_eq!(members[0]["object"]["device"], now);
    // Another number, another drive inside the folder, a check made since.
    assert_eq!(members[1]["object"]["device"], former);
    assert_eq!(f.saved(elsewhere), json!({ "audit_file": elsewhere_file }));
    assert_eq!(f.saved(inside), json!({ "audit_file": inside_file }));
    assert_eq!(f.saved(fresh), json!({ "audit_file": fresh_file }));
    let device = |archive: i64| -> i64 {
        f.db.connection
            .query_row(
                "SELECT file_device FROM verified_identity_facts WHERE archive_id=?1",
                [archive],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!((device(kept), device(inside)), (now as i64, former as i64));

    // One verified backup, from before.
    let backups = f.backups();
    assert_eq!(backups.len(), 1, "{backups:?}");
    let copy = Connection::open(&backups[0]).unwrap();
    assert_eq!(Fixture::facts(&copy, CHECKS, kept), before);
    // Once only.
    assert!(f.confirm(&review).is_err());
    assert_eq!(f.backups().len(), 1);
}

#[test]
fn an_unproven_drive_keeps_no_check() {
    let former_fat = |known: &mut SourceRootBinding, former: u64| {
        // As FAT and exFAT: the filesystem's id is the device number again.
        let number = crate::catalogue_health::device_number_as_filesystem_id(former);
        known.device = former;
        known.filesystem_id = [number as u32, (number >> 32) as u32]
            .map(u32::to_ne_bytes)
            .concat();
    };
    for case in ["another drive", "another folder", "another type", "FAT"] {
        let mut f = Fixture::new();
        let former = f.former;
        let (game, file) = f.game("game.zip", former);
        f.check(game, json!({ "audit_file": file }));
        let review = f.review_after(|known| {
            known.device = former;
            match case {
                "another drive" => known.filesystem_id[0] ^= 0xff,
                "another folder" => known.inode += 1,
                "another type" => known.filesystem_type += 1,
                _ => former_fat(known, former),
            }
        });
        assert_eq!(f.confirm(&review).unwrap(), 0, "{case}");
        assert_eq!(f.saved(game), json!({ "audit_file": file }), "{case}");
        assert!(f.backups().is_empty(), "{case}: nothing to back up for");
        assert!(
            f.db.source_binding_current(f.source, &f.root).unwrap(),
            "{case}: the folder itself is confirmed as before"
        );
    }
}

/// No check is changed without a backup, and none is made for a review that
/// is out of date.
#[test]
fn checks_are_only_kept_with_a_backup_and_a_current_review() {
    let mut f = Fixture::new();
    let former = f.former;
    let (game, file) = f.game("game.zip", former);
    f.check(game, json!({ "audit_file": file }));
    let review = f.review_after(|known| known.device = former);
    fs::remove_file(f.root.join("game.zip")).unwrap();
    let refused = f.confirm(&review).map(|_| ());
    if own_filesystem_id(review.current.device, &review.current.filesystem_id) {
        assert!(refused.is_err(), "the game shown as found is gone");
        assert!(f.backups().is_empty());
        let again = f.db.review_source_rebind(f.source).unwrap();
        f.db.confirm_source_rebind(&again).unwrap();
    }
    assert_eq!(f.saved(game), json!({ "audit_file": file }));
}
