use super::*;
use crate::dat::rename_apply::RollbackResult;
use crate::dat::rename_apply::journal::{journal_path, read_journal};
use crate::database::GameCollectionKind;
use crate::repair::{
    DuplicateHashCache, KeeperEvidence, apply_quarantine_transaction, build_quarantine_transaction,
    plan_duplicate_quarantine, rollback_quarantine_entries,
};
use crate::safe_read::TrustedRoots;
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

/// Three identical copies, `a` staying, in a library of their own.
struct Bench {
    temp: tempfile::TempDir,
    db: Database,
    a: (PathBuf, i64),
    b: (PathBuf, i64),
    c: (PathBuf, i64),
}

impl Bench {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(&root).unwrap();
        let mut db = Database::open_or_create(temp.path().join("library.sqlite3")).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let mut game = |name: &str| {
            let path = root.join(name);
            std::fs::write(&path, b"the same bytes").unwrap();
            let archive = crate::Archive::from_path(&path).unwrap();
            let id = db
                .upsert_archive(folder, &root, &archive)
                .unwrap()
                .archive_id;
            (path, id)
        };
        let (a, b, c) = (game("a.nes"), game("b.nes"), game("c.nes"));
        Self { temp, db, a, b, c }
    }

    fn journals(&self) -> PathBuf {
        self.temp.path().join("journal")
    }

    fn library(&self) -> PathBuf {
        self.temp.path().join("library.sqlite3")
    }

    fn root(&self) -> PathBuf {
        self.temp.path().join("games")
    }

    /// Moves `copies` to quarantine, `a` staying, as the page does it.
    fn quarantine(&self, copies: &[&Path], settle_now: bool) -> RenameTransaction {
        let root = self.root();
        let keeper = |path: &Path, canonical: bool| KeeperEvidence {
            path: path.to_path_buf(),
            already_canonical: canonical,
            verified_confident: canonical,
            dat_source_id: Some("src".into()),
            dat_source_display: Some("Source".into()),
            game_name: Some("Game".into()),
            rom_name: Some("a.nes".into()),
            verdict_label: Some("Exact".into()),
        };
        let evidence: Vec<KeeperEvidence> = std::iter::once(keeper(&self.a.0, true))
            .chain(copies.iter().map(|copy| keeper(copy, false)))
            .collect();
        let mut cache = DuplicateHashCache::new();
        let trusted = TrustedRoots::from_paths([root.as_path()]);
        let plan = plan_duplicate_quarantine(&evidence, &root, &trusted, &mut cache, None).unwrap();
        assert_eq!(plan.proposals.len(), copies.len());
        let mut transaction = build_quarantine_transaction(
            &plan.proposals,
            &self.a.0,
            &root,
            0,
            &mut cache,
            &trusted,
            None,
        )
        .unwrap();
        note_before_moving(&self.library(), &self.journals(), &transaction).unwrap();
        apply_quarantine_transaction(
            &mut transaction,
            &self.a.0,
            &root,
            0,
            trusted,
            &self.journals(),
            &AtomicBool::new(false),
            &mut cache,
        )
        .unwrap();
        if settle_now {
            assert_eq!(
                settle(&self.journals(), &transaction).unwrap(),
                copies.len()
            );
        }
        transaction
    }

    fn put_back(&self, transaction: &mut RenameTransaction, only: Option<&Path>) {
        let only = only.map(|source| {
            transaction
                .entries
                .iter()
                .filter(|entry| entry.source_path == source)
                .map(|entry| entry.destination_path.clone())
                .collect::<BTreeSet<_>>()
        });
        let outcome = rollback_quarantine_entries(
            transaction,
            &self.journals(),
            &AtomicBool::new(false),
            &self.root(),
            only.as_ref(),
        )
        .unwrap();
        if only.is_none() {
            assert_eq!(outcome.rollback.result, RollbackResult::FullyRolledBack);
        }
        settle(&self.journals(), transaction).unwrap();
    }

    /// (collection, game, when it was added) of every saved game.
    fn saved(&self) -> BTreeSet<(String, i64, String)> {
        self.db
            .load_game_collections()
            .unwrap()
            .into_iter()
            .flat_map(|collection| {
                let name = collection.name.clone();
                collection
                    .items
                    .into_iter()
                    .map(move |item| (name.clone(), item.stored_archive_id, item.added_at))
            })
            .collect()
    }

    fn games_in(&self, name: &str) -> Vec<i64> {
        self.saved()
            .into_iter()
            .filter(|(collection, ..)| collection == name)
            .map(|(_, id, _)| id)
            .collect()
    }
}

/// Owner, 2027-01-01: "ensure duplicate quarantine preserves or safely
/// transfers favourites, collections, play history … with exact Undo".
#[test]
fn a_quarantined_copys_favourite_and_collections_pass_to_the_copy_that_stays_and_back() {
    let mut bench = Bench::new();
    let favourites = bench.db.favourites_collection_id().unwrap();
    let played = bench.db.create_game_collection("Finished").unwrap();
    let (a, b) = (bench.a.1, bench.b.1);
    bench.db.add_game_to_collection(favourites, b).unwrap();
    // Both copies are in this one: nothing is doubled, and both stay so.
    bench.db.add_game_to_collection(played, a).unwrap();
    bench.db.add_game_to_collection(played, b).unwrap();
    let before = bench.saved();

    let path = bench.b.0.clone();
    let mut receipt = bench.quarantine(&[&path], true);
    assert_eq!(bench.games_in("Favourites"), [a]);
    assert_eq!(bench.games_in("Finished"), [a]);
    // What was played with the copy is shown with the one that stayed.
    let map = stands_for(&bench.journals(), &bench.library());
    assert_eq!(shown_as(&map, b), a);
    assert_eq!(shown_as(&map, a), a);
    // Asked again: nothing more to do.
    assert_eq!(settle(&bench.journals(), &receipt).unwrap(), 0);

    bench.put_back(&mut receipt, None);
    assert_eq!(bench.saved(), before);
    assert!(stands_for(&bench.journals(), &bench.library()).is_empty());
    assert!(
        bench
            .db
            .load_game_collections()
            .unwrap()
            .iter()
            .any(|one| one.kind == GameCollectionKind::Favourites && one.items.len() == 1)
    );
}

/// The person marks the staying copy themselves while the other is away:
/// both are favourites afterwards, and theirs keeps its own date.
#[test]
fn what_the_staying_copy_gained_since_is_kept_when_the_other_comes_back() {
    let mut bench = Bench::new();
    let favourites = bench.db.favourites_collection_id().unwrap();
    let (a, b) = (bench.a.1, bench.b.1);
    bench.db.add_game_to_collection(favourites, b).unwrap();
    // Not the same second as the one the person adds below.
    bench
        .db
        .connection_for_tests()
        .execute(
            "UPDATE game_collection_items SET added_at='2026-01-01T00:00:00Z'",
            [],
        )
        .unwrap();
    let path = bench.b.0.clone();
    let mut receipt = bench.quarantine(&[&path], true);
    bench
        .db
        .remove_current_game_from_collection(favourites, a)
        .unwrap();
    bench.db.add_game_to_collection(favourites, a).unwrap();
    bench.put_back(&mut receipt, None);
    let mut both = [a, b];
    both.sort_unstable();
    assert_eq!(bench.games_in("Favourites"), both);
}

/// Two favourite copies go and one comes back: the staying copy still stands
/// for the other.
#[test]
fn one_of_two_copies_put_back_leaves_the_others_favourite_with_the_staying_copy() {
    let mut bench = Bench::new();
    let favourites = bench.db.favourites_collection_id().unwrap();
    let (a, b, c) = (bench.a.1, bench.b.1, bench.c.1);
    for id in [b, c] {
        bench.db.add_game_to_collection(favourites, id).unwrap();
    }
    let before = bench.saved();
    let (at_b, at_c) = (bench.b.0.clone(), bench.c.0.clone());
    let mut receipt = bench.quarantine(&[&at_b, &at_c], true);
    assert_eq!(bench.games_in("Favourites"), [a]);
    bench.put_back(&mut receipt, Some(&at_b));
    assert_eq!(bench.games_in("Favourites"), [a, b]);
    bench.put_back(&mut receipt, Some(&at_c));
    assert_eq!(bench.saved(), before);
}

/// EmuWiz stops right after the move: the next start hands over. And it does
/// not touch a receipt that was never noted (an older EmuWiz made it).
#[test]
fn a_handover_cut_short_is_finished_at_the_next_start() {
    let mut bench = Bench::new();
    let favourites = bench.db.favourites_collection_id().unwrap();
    let (a, b) = (bench.a.1, bench.b.1);
    bench.db.add_game_to_collection(favourites, b).unwrap();
    let path = bench.b.0.clone();
    let receipt = bench.quarantine(&[&path], false);
    assert_eq!(bench.games_in("Favourites"), [b]);
    assert_eq!(
        unsettled(&bench.journals()),
        [receipt.transaction_id.clone()]
    );
    catch_up(&bench.journals());
    assert_eq!(bench.games_in("Favourites"), [a]);
    assert!(unsettled(&bench.journals()).is_empty());

    let note = record_path(&bench.journals(), &receipt.transaction_id).unwrap();
    std::fs::remove_file(note).unwrap();
    let stored =
        read_journal(&journal_path(&bench.journals(), &receipt.transaction_id).unwrap()).unwrap();
    assert_eq!(settle(&bench.journals(), &stored).unwrap(), 0);
    assert_eq!(bench.games_in("Favourites"), [a]);
}

/// The same the other way: the files are back, and EmuWiz stops before the
/// favourites are.
#[test]
fn a_hand_back_cut_short_is_finished_at_the_next_start() {
    let mut bench = Bench::new();
    let favourites = bench.db.favourites_collection_id().unwrap();
    let (a, b) = (bench.a.1, bench.b.1);
    bench.db.add_game_to_collection(favourites, b).unwrap();
    let before = bench.saved();
    let path = bench.b.0.clone();
    let mut receipt = bench.quarantine(&[&path], true);
    assert!(unsettled(&bench.journals()).is_empty());
    rollback_quarantine_entries(
        &mut receipt,
        &bench.journals(),
        &AtomicBool::new(false),
        &bench.root(),
        None,
    )
    .unwrap();
    assert!(path.is_file());
    assert_eq!(bench.games_in("Favourites"), [a]);
    assert_eq!(
        unsettled(&bench.journals()),
        [receipt.transaction_id.clone()]
    );
    catch_up(&bench.journals());
    assert_eq!(bench.saved(), before);
    assert!(stands_for(&bench.journals(), &bench.library()).is_empty());
    assert!(unsettled(&bench.journals()).is_empty());
}
