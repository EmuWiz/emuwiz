//! A drive with another device number: the saved checks under a confirmed
//! folder. The "former" number is written into a disposable library; the
//! files are real, so whether a check holds is decided by the real rule.
use super::checks_follow_drive::{
    TEST_AFTER_BATCH, TEST_BATCH_RECORDS, TEST_FREE_BYTES, copy_path, lock_path, unfinished_path,
};
use super::*;
use crate::catalogue_health::{
    SavedChecks, SourceRebindReview, SourceRootBinding, TEST_FILESYSTEM_ID,
};
use crate::dat::library_identity_summary::DiscFileState;
use crate::identity_source::hashing::FileFingerprint;
use serde_json::{Value, json};

const NO_MATCH: &str = "dat_catalogue_set_no_matches";
const CHECKS: &str = "library_dat_identities";

/// The last line was cut off.
const DAMAGED: &[u8] = b"{\"source_folder_id\":1,\"old_number\":1}\n{\"table\":\"lib";

struct Fixture {
    temp: tempfile::TempDir,
    db: Database,
    root: PathBuf,
    source: i64,
    /// The number the drive has now, and the one on record.
    now: u64,
    former: u64,
}

impl Drop for Fixture {
    /// Another test may run on this thread.
    fn drop(&mut self) {
        TEST_FILESYSTEM_ID.set(None);
        TEST_FREE_BYTES.set(None);
        TEST_BATCH_RECORDS.set(None);
        TEST_AFTER_BATCH.set(None);
    }
}

impl Fixture {
    fn new() -> Self {
        // A drive with an identity of its own, on every machine.
        TEST_FILESYSTEM_ID.set(Some(*b"emuwiz-1"));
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

    fn confirm(&self, review: &SourceRebindReview) -> Result<SavedChecks> {
        crate::rebind_source_after_review_at(self.db.path(), review)
    }

    /// The lines of the safety copy, or `None` without one.
    fn copy(&self) -> Option<Vec<Value>> {
        Self::lines(&copy_path(self.db.path(), self.source))
    }

    fn unfinished(&self) -> Option<Vec<Value>> {
        Self::lines(&unfinished_path(self.db.path(), self.source))
    }

    fn lines(copy: &Path) -> Option<Vec<Value>> {
        let text = fs::read_to_string(copy).ok()?;
        Some(
            text.lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
        )
    }

    /// Puts the records back from the safety copy alone.
    fn put_back(&self) {
        for line in self.copy().unwrap() {
            if line.get("table").is_none() {
                continue;
            }
            let table = line["table"].as_str().unwrap();
            let key = line["key"].as_i64().unwrap();
            let connection = &self.db.connection;
            let archive = line["archive_id"].as_i64().unwrap();
            let changed = match line["facts_json"].as_str() {
                Some(facts) => {
                    let column = if table == CHECKS { "id" } else { "archive_id" };
                    connection.execute(
                        &format!(
                            "UPDATE {table} SET facts_json=?1 WHERE {column}=?2 AND archive_id=?3"
                        ),
                        params![facts.as_bytes(), key, archive],
                    )
                }
                None => connection.execute(
                    &format!("UPDATE {table} SET file_device=?1 WHERE id=?2 AND archive_id=?3"),
                    params![line["file_device"].as_i64().unwrap(), key, archive],
                ),
            };
            assert_eq!(changed.unwrap(), 1);
        }
    }

    /// Every record that a change could touch, as stored.
    fn records(&self) -> Vec<(i64, Vec<u8>)> {
        self.db
            .connection
            .prepare(
                "SELECT archive_id,facts_json FROM library_dat_identities \
                 UNION ALL SELECT archive_id,facts_json FROM dat_catalogue_set_no_matches \
                 UNION ALL SELECT archive_id,CAST(file_device AS BLOB) \
                 FROM verified_identity_facts",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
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
            params![f.source, "other-drive"],
        )
        .unwrap();
    let before = f.saved(kept);
    let review = f.review_after(|known| known.device = former);
    let all_before = f.records();
    fs::write(f.root.join("changed.zip"), b"rewritten since the check").unwrap();

    assert_eq!(
        f.confirm(&review).unwrap(),
        SavedChecks::Kept(4),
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

    // Once only, and the copy alone puts back every record byte by byte.
    assert!(f.confirm(&review).is_err());
    let copy = f.copy().unwrap();
    assert_eq!(copy[0]["old_number"], former);
    assert!(f.unfinished().is_none(), "it has its final name");
    assert_eq!(copy.len() - 1, 5, "four checks and one identity fact");
    assert_ne!(f.records(), all_before);
    f.put_back();
    assert_eq!(f.records(), all_before);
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
        assert_eq!(
            f.confirm(&review).unwrap(),
            SavedChecks::DriveNotProven,
            "{case}"
        );
        assert_eq!(f.saved(game), json!({ "audit_file": file }), "{case}");
        assert!(f.copy().is_none(), "{case}: nothing to copy for");
        assert!(
            f.db.source_binding_current(f.source, &f.root).unwrap(),
            "{case}: the folder itself is confirmed as before"
        );
    }
}

/// The folder is confirmed whether or not the copy can be made; without it no
/// check is changed, and the person is told.
#[test]
fn a_folder_is_confirmed_without_a_copy_but_keeps_no_check() {
    for case in ["no space", "no copy", "no file"] {
        let mut f = Fixture::new();
        let former = f.former;
        let (game, file) = f.game("game.zip", former);
        f.check(game, json!({ "audit_file": file }));
        let review = f.review_after(|known| known.device = former);
        let expected = if case == "no space" {
            TEST_FREE_BYTES.set(Some(1024 * 1024));
            SavedChecks::NoSpace
        } else if case == "no file" {
            // Something else is where it would be written.
            let unfinished = unfinished_path(f.db.path(), f.source);
            let part = unfinished.to_string_lossy().replace(".unfinished", ".part");
            fs::create_dir(&part).unwrap();
            SavedChecks::NotCopied
        } else {
            // An unfinished copy that cannot be read is never written over.
            let unfinished = unfinished_path(f.db.path(), f.source);
            fs::write(&unfinished, DAMAGED).unwrap();
            SavedChecks::DamagedCopy(unfinished)
        };
        assert_eq!(f.confirm(&review).unwrap(), expected, "{case}");
        TEST_FREE_BYTES.set(None);
        assert_eq!(f.saved(game), json!({ "audit_file": file }), "{case}");
        assert!(f.copy().is_none(), "{case}");
        if case == "no copy" {
            let left = fs::read(unfinished_path(f.db.path(), f.source)).unwrap();
            assert_eq!(left, DAMAGED);
        }
        assert!(
            f.db.source_binding_current(f.source, &f.root).unwrap(),
            "{case}: the folder itself is confirmed"
        );
        let left = fs::read_dir(f.temp.path())
            .unwrap()
            .filter(|entry| {
                let entry = entry.as_ref().unwrap();
                // Not the folder "no file" put there itself.
                entry.file_type().unwrap().is_file()
                    && entry.file_name().to_string_lossy().contains(".part")
            })
            .count();
        assert_eq!(left, 0, "{case}: no half copy stays");
    }
}

/// The old number stands only in the folder's record. While a check cannot be
/// changed the folder is therefore not confirmed, and a later try does it all.
#[test]
fn a_check_that_cannot_be_changed_now_holds_the_confirmation_back() {
    let (f, games, review) = one_game_a_batch(2);
    f.db.connection
        .execute_batch(&format!(
            "CREATE TRIGGER refuse BEFORE UPDATE ON library_dat_identities \
             WHEN NEW.archive_id={} BEGIN SELECT RAISE(ABORT,'refused'); END",
            games[1]
        ))
        .unwrap();
    let why = f.confirm(&review).unwrap_err().to_string();
    assert!(why.contains("Try again"), "{why}");
    assert!(
        why.contains(crate::catalogue_health::CHECKS_CARRIED_OVER),
        "{why}"
    );
    assert_eq!(carried(&f, &games), 1);
    assert!(!f.db.source_binding_current(f.source, &f.root).unwrap());
    f.db.connection
        .execute_batch("DROP TRIGGER refuse")
        .unwrap();
    assert_eq!(f.confirm(&review).unwrap(), SavedChecks::Kept(1));
    assert_eq!(carried(&f, &games), 2);
}

/// One bad record blocks nothing: it stays as it is and is counted.
#[test]
fn a_record_that_cannot_be_read_does_not_hold_the_folder_back() {
    let (mut f, games, _) = one_game_a_batch(1);
    let bad = [
        ("cut.zip", "CAST('{\"audit_file\":{\"pa' AS BLOB)"),
        ("text.zip", "'{}'"),
        ("odd.zip", "CAST('{\"audit_file\":{\"path\":5}}' AS BLOB)"),
    ];
    for (name, value) in bad {
        let former = f.former;
        let (game, _) = f.game(name, former);
        f.check(game, json!({}));
        f.db.connection
            .execute(
                &format!("UPDATE {CHECKS} SET facts_json={value} WHERE archive_id=?1"),
                [game],
            )
            .unwrap();
    }
    let stored = |f: &Fixture| -> Vec<String> {
        let sql = format!("SELECT quote(facts_json) FROM {CHECKS} WHERE archive_id<>?1");
        let mut statement = f.db.connection.prepare(&sql).unwrap();
        let rows = statement.query_map([games[0]], |r| r.get(0)).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    };
    let before = stored(&f);
    assert_eq!(before.len(), 3);
    let review = f.db.review_source_rebind(f.source).unwrap();
    assert_eq!(
        f.confirm(&review).unwrap(),
        SavedChecks::KeptReadable {
            games: 1,
            unreadable: 3
        }
    );
    assert_eq!(stored(&f), before);
    assert!(f.db.source_binding_current(f.source, &f.root).unwrap());
}

/// Another program keeps the library to itself for longer than EmuWiz waits.
#[test]
fn a_busy_library_holds_the_confirmation_back() {
    let (f, games, review) = one_game_a_batch(3);
    let library = f.db.path().to_path_buf();
    let mut busy = None;
    TEST_AFTER_BATCH.set(Some(Box::new(move || {
        if busy.is_none() {
            let other = Connection::open(&library).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            busy = Some(other);
        }
    })));
    assert!(f.confirm(&review).is_err());
    assert_eq!(carried(&f, &games), 1);
    assert!(!f.db.source_binding_current(f.source, &f.root).unwrap());
    // Closes the other connection.
    TEST_AFTER_BATCH.set(None);
    assert_eq!(f.confirm(&review).unwrap(), SavedChecks::Kept(2));
    assert_eq!(carried(&f, &games), 3);
}

/// Two EmuWiz windows confirm at the same time: the second one waits its turn
/// and touches neither the folder's record nor the first one's copy.
#[test]
fn a_second_emuwiz_at_the_same_work_is_told_to_try_again() {
    let (f, games, review) = one_game_a_batch(2);
    let first = fs::File::create(lock_path(f.db.path())).unwrap();
    first.lock().unwrap();
    let unfinished = unfinished_path(f.db.path(), f.source);
    fs::write(&unfinished, "the first one's").unwrap();
    let before = f.records();
    let why = f.confirm(&review).unwrap_err().to_string();
    assert!(why.contains("another EmuWiz window"), "{why}");
    assert_eq!(f.records(), before);
    assert_eq!(fs::read(&unfinished).unwrap(), b"the first one's");
    assert!(!f.db.source_binding_current(f.source, &f.root).unwrap());
    fs::remove_file(&unfinished).unwrap();
    drop(first);
    assert_eq!(f.confirm(&review).unwrap(), SavedChecks::Kept(2));
    assert_eq!(carried(&f, &games), 2);
}

/// Interrupted, and yet another number before the next confirmation: the
/// unfinished copy tells which number the first part got. One of another
/// change does not.
#[test]
fn a_third_number_after_an_interruption_loses_nothing() {
    for (same_change, kept) in [(true, 2), (false, 1)] {
        let mut f = Fixture::new();
        let former = f.former;
        for (name, device) in [("left.zip", former), ("done.zip", former + 7)] {
            let (game, file) = f.game(name, device);
            f.check(game, json!({ "audit_file": file }));
        }
        let review = f.review_after(|known| known.device = former);
        let recorded = if same_change {
            serde_json::to_string(&review.recorded).unwrap()
        } else {
            "another".to_string()
        };
        let heading = json!({
            "source_folder_id": f.source, "recorded": recorded,
            "old_number": former, "new_number": former + 7,
        });
        fs::write(
            unfinished_path(f.db.path(), f.source),
            format!("{heading}\n"),
        )
        .unwrap();
        assert_eq!(f.confirm(&review).unwrap(), SavedChecks::Kept(kept));
        let headings = |line: &&Value| line.get("new_number").is_some();
        assert_eq!(f.copy().unwrap().iter().filter(headings).count(), 2);
    }
}

/// Every restart can bring another number: one copy per folder, the newest.
#[test]
fn a_second_new_number_replaces_the_copy() {
    let mut f = Fixture::new();
    let former = f.former;
    let (game, file) = f.game("game.zip", former);
    f.check(game, json!({ "audit_file": file }));
    let review = f.review_after(|known| known.device = former);
    assert_eq!(f.confirm(&review).unwrap(), SavedChecks::Kept(1));
    let mut again = f.saved(game);
    again["audit_file"]["object"]["device"] = (former + 7).into();
    f.db.connection
        .execute(
            "UPDATE library_dat_identities SET facts_json=?1",
            [serde_json::to_vec(&again).unwrap()],
        )
        .unwrap();
    let review = f.review_after(|known| known.device = former + 7);
    assert_eq!(f.confirm(&review).unwrap(), SavedChecks::Kept(1));
    assert_eq!(f.copy().unwrap()[0]["old_number"], former + 7);
    let copies = fs::read_dir(f.temp.path())
        .unwrap()
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            let name = name.to_string_lossy();
            // Beside the copy there is the lock, which stays.
            name.contains("before-drive-number") && name.ends_with(".jsonl")
        })
        .count();
    assert_eq!(copies, 1);
}

/// A review that is out of date changes no check and makes no copy.
#[test]
fn an_outdated_review_keeps_no_check() {
    let mut f = Fixture::new();
    let former = f.former;
    let (game, file) = f.game("game.zip", former);
    f.check(game, json!({ "audit_file": file }));
    let review = f.review_after(|known| known.device = former);
    fs::remove_file(f.root.join("game.zip")).unwrap();
    assert!(
        f.confirm(&review).is_err(),
        "the game shown as found is gone"
    );
    assert!(!f.db.source_binding_current(f.source, &f.root).unwrap());
    assert!(f.copy().is_none());
    assert_eq!(f.saved(game), json!({ "audit_file": file }));
}

/// `count` games with a check under the former number, one per batch.
fn one_game_a_batch(count: usize) -> (Fixture, Vec<i64>, SourceRebindReview) {
    let mut f = Fixture::new();
    let former = f.former;
    let games = (0..count)
        .map(|n| {
            let (game, file) = f.game(&format!("game-{n}.zip"), former);
            f.check(game, json!({ "audit_file": file }));
            game
        })
        .collect();
    let review = f.review_after(|known| known.device = former);
    TEST_BATCH_RECORDS.set(Some(1));
    (f, games, review)
}

fn carried(f: &Fixture, games: &[i64]) -> usize {
    let now = |game: &&i64| f.saved(**game)["audit_file"]["object"]["device"] == f.now;
    games.iter().filter(now).count()
}

/// Between two batches whoever waits can write.
#[test]
fn others_can_write_between_the_batches() {
    let (f, games, review) = one_game_a_batch(8);
    let library = f.db.path().to_path_buf();
    let running = std::sync::Arc::new(AtomicBool::new(true));
    let (ready, started) = std::sync::mpsc::channel();
    let writer = std::thread::spawn({
        let running = running.clone();
        move || {
            let other = Connection::open(library).unwrap();
            other.busy_timeout(Duration::from_secs(5)).unwrap();
            let (mut writes, mut longest) = (0, Duration::ZERO);
            started.recv().unwrap();
            while running.load(Ordering::SeqCst) {
                let begun = Instant::now();
                other
                    .execute(
                        "UPDATE library_dat_identities SET updated_at='another writer'",
                        [],
                    )
                    .expect("never refused as busy");
                longest = longest.max(begun.elapsed());
                writes += 1;
                std::thread::sleep(Duration::from_millis(5));
            }
            (writes, longest)
        }
    });
    let mut ready = Some(ready);
    TEST_AFTER_BATCH.set(Some(Box::new(move || {
        if let Some(ready) = ready.take() {
            ready.send(()).unwrap();
        }
    })));
    let answer = f.confirm(&review);
    running.store(false, Ordering::SeqCst);
    let (writes, longest) = writer.join().unwrap();
    assert_eq!(answer.unwrap(), SavedChecks::Kept(8));
    assert_eq!(carried(&f, &games), 8);
    eprintln!("another writer wrote {writes} times, the longest wait was {longest:?}");
    assert!(writes >= 7, "one between any two batches: {writes}");
}

/// Not a test of its own: started, and ended in the middle, by the next one.
#[test]
#[ignore = "the interrupted EmuWiz of the test below"]
fn an_emuwiz_that_ends_after_two_batches() {
    let library = PathBuf::from(std::env::var_os("EMUWIZ_TEST_INTERRUPTED").unwrap());
    TEST_FILESYSTEM_ID.set(Some(*b"emuwiz-1"));
    TEST_BATCH_RECORDS.set(Some(1));
    let mut batches = 0;
    TEST_AFTER_BATCH.set(Some(Box::new(move || {
        batches += 1;
        if batches == 2 {
            std::process::abort();
        }
    })));
    let db = Database::open_or_create(&library).unwrap();
    let source = db.list_source_folders().unwrap()[0].id;
    let review = db.review_source_rebind(source).unwrap();
    let _ = crate::rebind_source_after_review_at(&library, &review);
}

/// EmuWiz ends between two batches: the folder is not confirmed yet, and the
/// next confirmation does the rest from the same copy.
#[test]
fn an_interrupted_change_is_finished_by_the_next_confirmation() {
    let (mut f, games, _) = one_game_a_batch(4);
    let before = f.records();
    let ended = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "database::checks_follow_drive_tests::an_emuwiz_that_ends_after_two_batches",
        ])
        .env("EMUWIZ_TEST_INTERRUPTED", f.db.path())
        .output()
        .unwrap();
    assert!(!ended.status.success(), "it was ended in the middle");
    assert_eq!(carried(&f, &games), 2);
    assert!(!f.db.source_binding_current(f.source, &f.root).unwrap());
    assert!(f.copy().is_none());
    assert_eq!(f.unfinished().unwrap().len(), 1 + 4);

    // A game checked meanwhile, under the former number too.
    let former = f.former;
    let (new, file) = f.game("new.zip", former);
    f.check(new, json!({ "audit_file": file }));
    let all_before: Vec<_> = before
        .into_iter()
        .chain([(new, f.records()[4].1.clone())])
        .collect();
    let review = f.db.review_source_rebind(f.source).unwrap();
    assert_eq!(
        f.confirm(&review).unwrap(),
        SavedChecks::Kept(3),
        "the two that were left and the new one"
    );
    assert_eq!(carried(&f, &games), 4);
    assert!(f.db.source_binding_current(f.source, &f.root).unwrap());
    // Two headings, and every record once, with its value from the beginning.
    assert!(f.unfinished().is_none());
    assert_eq!(f.copy().unwrap().len(), 2 + 5);
    f.put_back();
    assert_eq!(f.records(), all_before);
}

/// Another drive in the middle, or a game gone at the end: not confirmed, and
/// the answer says what was already done.
#[test]
fn a_refusal_says_which_checks_were_carried_over() {
    for (case, expected) in [("another drive", 1), ("a game is gone", 3)] {
        let (f, games, review) = one_game_a_batch(3);
        let gone = f.root.join("game-1.zip");
        let mut batches = 0;
        TEST_AFTER_BATCH.set(Some(Box::new(move || {
            batches += 1;
            if case == "another drive" {
                TEST_FILESYSTEM_ID.set(Some(*b"emuwiz-2"));
            } else if batches == 3 {
                fs::remove_file(&gone).unwrap();
            }
        })));
        // Something else was written since the review, so it is looked at again.
        f.db.connection
            .execute("UPDATE catalogue_health_epoch SET revision=revision+1", [])
            .unwrap();
        let why = f.confirm(&review).unwrap_err().to_string();
        let said = format!("{}{expected}", crate::catalogue_health::CHECKS_CARRIED_OVER);
        assert!(why.ends_with(&said), "{case}: {why}");
        assert_eq!(carried(&f, &games), expected, "{case}");
        TEST_FILESYSTEM_ID.set(Some(*b"emuwiz-1"));
        assert!(
            !f.db.source_binding_current(f.source, &f.root).unwrap(),
            "{case}"
        );
        assert!(f.copy().is_none() && f.unfinished().is_some(), "{case}");
    }
}

/// A check made anew between the copy and its batch is not touched.
#[test]
fn a_check_changed_since_the_copy_is_left_alone() {
    let (f, games, review) = one_game_a_batch(2);
    let library = f.db.path().to_path_buf();
    let second = games[1];
    TEST_AFTER_BATCH.set(Some(Box::new(move || {
        Connection::open(&library)
            .unwrap()
            .execute(
                "UPDATE library_dat_identities SET facts_json=?1 WHERE archive_id=?2",
                params![br#"{"made":"anew"}"#.as_slice(), second],
            )
            .unwrap();
    })));
    assert_eq!(f.confirm(&review).unwrap(), SavedChecks::Kept(1));
    assert_eq!(f.saved(second), json!({"made": "anew"}));
}
