//! Verifying a chosen set of games in one call: every game ends in one honest
//! state, nothing current is read again, and nothing is guessed.
use super::first_matching::inputs_for;
use super::*;
use crate::dat::bulk_verify::{GameVerdict, verify_games};
use std::collections::BTreeSet;

fn verify(
    f: &Fixture,
    ids: &[i64],
    cancel: &AtomicBool,
) -> crate::dat::bulk_verify::BulkVerification {
    f.sized();
    let registry = f.registry();
    verify_games(
        &f.db,
        &ids.iter().copied().collect::<BTreeSet<_>>(),
        inputs_for(&registry, f),
        &TrustedRoots::none(),
        cancel,
        &|_| {},
    )
    .unwrap()
}

/// Games 1 and 2 are in the catalogue, 3 is not, 4 is a NES game with no
/// catalogue installed, 5 has no known system.
fn library() -> Fixture {
    let f = Fixture::new();
    f.write_games_dat(2, "v1");
    f.add(1, "g0000.tap", Some(&body(0)), Some("ZX Spectrum"));
    f.add(2, "g0001.tap", Some(&body(1)), Some("ZX Spectrum"));
    f.add(
        3,
        "other.tap",
        Some(b"not in any catalogue"),
        Some("ZX Spectrum"),
    );
    f.add(4, "x.nes", Some(b"nes game"), Some("NES"));
    f.add(5, "mystery.bin", Some(b"?"), None);
    f
}

#[test]
fn each_selected_game_ends_in_one_plain_state() {
    let f = library();
    let done = verify(&f, &[1, 2, 3, 4, 5, 99], &AtomicBool::new(false));
    assert!(
        matches!(&done.games[&1], GameVerdict::Verified { catalogue } if catalogue == "Synthetic TOSEC"),
        "{:?}",
        done.games[&1]
    );
    assert!(matches!(&done.games[&2], GameVerdict::Verified { .. }));
    assert_eq!(done.games[&3], GameVerdict::NoMatchInInstalled);
    assert!(
        matches!(&done.games[&4], GameVerdict::NeedsCatalogue { .. }),
        "{:?}",
        done.games[&4]
    );
    assert!(matches!(&done.games[&5], GameVerdict::NotChecked { .. }));
    assert!(matches!(&done.games[&99], GameVerdict::NotChecked { .. }));
    assert_eq!(done.verified(), 2);
}

#[test]
fn a_game_with_current_evidence_is_not_read_again() {
    let f = library();
    let first = verify(&f, &[1, 2, 3], &AtomicBool::new(false));
    assert_eq!(first.already_current, 0);
    let again = verify(&f, &[1, 2, 3], &AtomicBool::new(false));
    assert_eq!(again.already_current, 2);
    assert_eq!(again.games, first.games, "the answer does not change");
}

/// Owner, 2027-01-02 ("forced rechecking"): asked to, every chosen file is
/// read, also where a saved result holds, and no saved checksum stands in. A
/// match the content no longer supports goes.
#[test]
fn asked_to_read_again_every_chosen_file_is_read_and_a_wrong_match_goes() {
    let f = library();
    let ids = BTreeSet::from([1, 2, 3]);
    let first = verify(&f, &[1, 2, 3], &AtomicBool::new(false));
    crate::dat::sources::archive_reads::let_files_settle();
    // (when it was read, whether it was saved without a read)
    let saved = |id: i64| -> (String, bool) {
        rusqlite::Connection::open(&f.db)
            .unwrap()
            .query_row(
                "SELECT audited_at, json_extract(CAST(facts_json AS TEXT), \
                 '$.saved_without_read_at') IS NOT NULL \
                 FROM library_dat_identities WHERE archive_id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    };
    let before: Vec<_> = [1, 2].map(saved).to_vec();
    let read_again = || {
        f.sized();
        let registry = f.registry();
        crate::dat::bulk_verify::read_games_again(
            &f.db,
            &ids,
            inputs_for(&registry, &f),
            &TrustedRoots::none(),
            &AtomicBool::new(false),
            &|_| {},
        )
        .unwrap()
    };
    let again = read_again();
    assert_eq!(again.already_current, 0, "none was taken as it was");
    assert_eq!(again.games, first.games);
    for (id, (read, _)) in [1, 2].into_iter().zip(&before) {
        let (now, reused) = saved(id);
        assert!(now > *read, "{now} after {read}");
        assert!(!reused);
    }
    std::fs::write(f.root.join("g0000.tap"), b"another game altogether").unwrap();
    let after = read_again();
    assert_eq!(after.games[&1], GameVerdict::NoMatchInInstalled);
    assert!(matches!(&after.games[&2], GameVerdict::Verified { .. }));
}

#[test]
fn only_the_chosen_games_are_checked() {
    let f = library();
    let done = verify(&f, &[1], &AtomicBool::new(false));
    assert_eq!(done.games.len(), 1);
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    let saved: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM library_dat_identities WHERE archive_id <> 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(saved, 0, "games outside the selection were not touched");
}

#[test]
fn a_changed_file_is_reported_outdated_or_rechecked_never_kept_verified() {
    let f = library();
    verify(&f, &[1], &AtomicBool::new(false));
    // The file now holds something else: the old match must not stand.
    std::fs::write(f.root.join("g0000.tap"), b"replaced content").unwrap();
    let done = verify(&f, &[1], &AtomicBool::new(false));
    assert!(
        !matches!(done.games[&1], GameVerdict::Verified { .. }),
        "{:?}",
        done.games[&1]
    );
}

#[test]
fn a_stopped_check_says_so_for_games_it_did_not_reach() {
    let f = library();
    let cancel = AtomicBool::new(true);
    let done = verify(&f, &[1, 2, 3], &cancel);
    assert!(done.stopped);
    for id in [1, 2, 3] {
        assert!(
            matches!(done.games[&id], GameVerdict::NotChecked { .. }),
            "{id}: {:?}",
            done.games[&id]
        );
    }
}

/// Found in the window 2026-12-25: after a catalogue switch every game of a
/// system said "no catalogue entry matches" although nothing had been proved.
/// "No match" is said only of a game whose read left that record.
#[test]
fn a_game_that_was_planned_but_left_no_result_is_not_called_unlisted() {
    let f = library();
    // Readable when planned, unreadable as a file when the audit opens it.
    let path = f.root.join("other.tap");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let done = verify(&f, &[3], &AtomicBool::new(false));
    assert!(
        !matches!(done.games[&3], GameVerdict::NoMatchInInstalled),
        "{:?}",
        done.games[&3]
    );
}
