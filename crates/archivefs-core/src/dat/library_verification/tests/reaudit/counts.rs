//! The collection counts add up and move as games are checked.
use super::first_matching::inputs_for;
use super::*;
use crate::dat::bulk_verify::verify_games;
use crate::dat::collection_counts::{CollectionCounts, WaitingFor, collection_counts};
use std::collections::BTreeSet;

fn counts(f: &Fixture) -> CollectionCounts {
    f.sized();
    let registry = f.registry();
    collection_counts(&f.db, inputs_for(&registry, f)).unwrap()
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
fn unchecked_games_are_ready_or_waiting_for_a_stated_reason() {
    let f = library();
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!(c.current_games, 5);
    assert_eq!(c.historical_records, 0);
    assert_eq!(c.verified, 0);
    assert_eq!(c.ready_to_check, 3);
    assert_eq!(c.waiting.get(&WaitingFor::Catalogue), Some(&1));
    assert_eq!(c.waiting.get(&WaitingFor::SystemKnown), Some(&1));
    assert_eq!(c.unplaced, 0);
}

#[test]
fn checking_moves_games_out_of_ready_and_the_parts_still_add_up() {
    let f = library();
    f.sized();
    let registry = f.registry();
    verify_games(
        &f.db,
        &BTreeSet::from([1, 2, 3, 4, 5]),
        inputs_for(&registry, &f),
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!(c.verified, 2);
    assert_eq!(c.checked_no_match, 1);
    assert_eq!(c.ready_to_check, 0);
    assert_eq!(c.unchecked(), 2, "the NES game and the unknown system wait");
}

/// A list of applications says nothing about a system's games: the one it
/// does not name still waits for a normal list, also once it was compared.
#[test]
fn a_special_list_is_no_normal_list_for_its_system() {
    let f = library();
    let waits = |c: &CollectionCounts| {
        let systems = crate::dat::workflow_status::systems_without_catalogue(c);
        let one = systems.iter().find(|one| one.system == "ZX Spectrum");
        one.map(|one| (one.games, one.has_normal_list))
    };
    let c = counts(&f);
    let normal = |c: &CollectionCounts, system| c.lists_for(system).map(|lists| lists.normal);
    assert_eq!(normal(&c, "ZX Spectrum"), Some(true));
    assert_eq!(normal(&c, "NES"), None);
    assert_eq!(waits(&c), None);

    let text = std::fs::read_to_string(&f.dat).unwrap();
    std::fs::write(&f.dat, text.replace(" - Games - ", " - Applications - ")).unwrap();
    let c = counts(&f);
    assert_eq!(normal(&c, "ZX Spectrum"), Some(false));
    assert_eq!((waits(&c), c.ready_to_check), (None, 3), "still to check");
    let registry = f.registry();
    verify_games(
        &f.db,
        &BTreeSet::from([1, 2, 3]),
        inputs_for(&registry, &f),
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    let c = counts(&f);
    assert_eq!(c.verified, 2, "what it does name is verified");
    assert_eq!(waits(&c), Some((1, false)));
}

/// Such games were "verified" on Home and "checked without a match" on the
/// catalogue page: an audit by sets of an ordinary list had them as well.
#[test]
fn a_verified_game_stays_verified_when_its_set_was_audited_too() {
    let f = library();
    f.sized();
    let registry = f.registry();
    verify_games(
        &f.db,
        &BTreeSet::from([1, 2]),
        inputs_for(&registry, &f),
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    let db = rusqlite::Connection::open(&f.db).unwrap();
    // Game 1 is in both kinds of list; game 2 was audited by sets of an
    // ordinary one; 3 and 4 are arcade files.
    for (game, list, state) in [
        (1, "m_a_m_e_arcade", "incomplete"),
        (2, "no_intro", "complete"),
        (3, "m_a_m_e_arcade", "complete"),
        (4, "m_a_m_e_arcade", "incomplete"),
        (5, "no_intro", "complete"),
    ] {
        db.execute(
            "INSERT INTO dat_set_audit_results(archive_id,archive_path,source_id,game_name,ecosystem,set_state_json,dependency_state_json,audited_at) \
             VALUES(?1,CAST(?1 AS BLOB),'arcade','A',?2,?3,'\"not_applicable\"','now')",
            rusqlite::params![game, format!("\"{list}\""), format!("\"{state}\"")],
        )
        .unwrap();
    }
    drop(db);
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!((c.verified, c.arcade_sets_checked), (2, 2));
    assert_eq!(c.arcade_sets_complete, 1);
    assert_eq!(c.waiting.get(&WaitingFor::SystemKnown), Some(&1), "game 5");
    let shown = crate::dat::workflow_status::GameCounts::from_collection(&c);
    assert_eq!((shown.verified, shown.arcade_sets), (2, 2));
    assert_eq!(shown.checked_without_match, 0, "a set in an arcade list");
}

/// Such games were "still to check" for ever: nothing can check a game
/// again before its system is known.
#[test]
fn an_outdated_result_of_a_game_without_a_system_waits_for_the_system() {
    let f = library();
    f.sized();
    let registry = f.registry();
    verify_games(
        &f.db,
        &BTreeSet::from([3]),
        inputs_for(&registry, &f),
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    let db = rusqlite::Connection::open(&f.db).unwrap();
    db.execute_batch("UPDATE library_dat_identities SET revision_marked_stale = 1")
        .unwrap();
    assert_eq!(counts(&f).needs_checking_again, 1, "with a system");
    db.execute_batch("UPDATE platform_assignments SET is_current = 0 WHERE archive_id = 3")
        .unwrap();
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!(c.needs_checking_again, 0);
    assert_eq!(c.waiting.get(&WaitingFor::SystemKnown), Some(&2));
    let fix = c.by_game[&3].fix();
    assert_eq!(fix, Some(crate::dat::game_check::CheckFix::SetSystem));
}

/// Tried today and not readable: not "ready to be checked", which would promise
/// a check that waits for a day.
#[test]
fn a_game_that_could_not_be_read_today_has_a_place_of_its_own() {
    use crate::dat::game_check::CheckWhy;
    let f = library();
    let before = counts(&f);
    let reason = "Could not read content: opening it took too long";
    f.tried_before_because(3, &f.spectrum_sha(), reason);
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!((c.ready_to_check, c.tried_again_later), (2, 1));
    assert_eq!(c.unchecked(), before.unchecked(), "it still needs a check");
    assert_eq!(c.by_game[&3].why, CheckWhy::TriedAgainLater);
    let status = crate::dat::workflow_status::GameCounts::from_collection(&c);
    assert_eq!((status.to_check, status.tried_again), (3, 1));
}

#[test]
fn a_game_whose_file_left_its_place_is_an_old_location_not_an_unchecked_game() {
    // Game 3 was marked missing by a scan (its file moved on): it has no
    // result, but it is not a game that still needs checking.
    let f = library();
    let before = counts(&f);
    assert_eq!(before.file_moved, 0);
    assert_eq!(before.ready_to_check, 3);
    f.mark_missing(3);
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!(c.current_games, 5, "nothing is deleted or merged");
    assert_eq!(c.file_moved, 1);
    assert_eq!(c.ready_to_check, 2, "it is no longer queued to be read");
    assert_eq!(
        c.unchecked(),
        before.unchecked() - 1,
        "it is not counted as unchecked"
    );
    assert_eq!(c.by_system["ZX Spectrum"].file_moved, 1);
    // The status names a total and its parts, and they add up.
    let shown = crate::dat::workflow_status::GameCounts::from_collection(&c);
    assert_eq!((shown.games, shown.moved), (4, 1));
    assert_eq!(
        shown.games,
        shown.verified
            + shown.matched_before
            + shown.arcade_sets
            + shown.checked_without_match
            + shown.need_choice
            + shown.to_check
            + shown.waiting
    );
}

#[test]
fn archive_records_are_current_games_plus_historical_records() {
    let f = library();
    let c = counts(&f);
    assert_eq!(c.archive_records, c.current_games + c.historical_records);
}

#[test]
fn every_system_adds_up_and_names_why_games_wait() {
    let f = library();
    let c = counts(&f);
    assert!(c.is_consistent());
    let spectrum = &c.by_system["ZX Spectrum"];
    assert_eq!(spectrum.current_games, 3);
    assert_eq!(spectrum.ready_to_check, 3);
    let nes = &c.by_system["NES"];
    assert_eq!(nes.waiting.get(&WaitingFor::Catalogue), Some(&1));
    let none = &c.by_system["(no system)"];
    assert_eq!(none.waiting.get(&WaitingFor::SystemKnown), Some(&1));
}

#[test]
fn a_3ds_installer_is_named_as_one_and_other_reasons_keep_their_words() {
    use crate::dat::collection_counts::unsettled_text;
    let raw = "Format not represented by this catalogue or unsupported container";
    assert!(unsettled_text(raw, "cia").contains("3DS installer package"));
    assert!(!unsettled_text(raw, "gbc").contains("3DS"));
    assert!(
        unsettled_text(
            "Catalogues of the system name it differently: A says x (names noted)",
            "n64"
        )
        .contains("catalogues")
    );
}

#[test]
fn each_unverified_game_has_the_reason_the_numbers_give() {
    use crate::dat::game_check::{CheckFix, CheckWhy};
    let f = library();
    f.mark_missing(3);
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    let why = |id: i64| c.by_game.get(&id).map(|check| check.why.clone());
    assert_eq!(why(1), Some(CheckWhy::Ready));
    assert_eq!(why(3), Some(CheckWhy::FileMoved));
    assert_eq!(why(4), Some(CheckWhy::Waiting(WaitingFor::Catalogue)));
    assert_eq!(why(5), Some(CheckWhy::Waiting(WaitingFor::SystemKnown)));
    assert_eq!(c.by_game[&5].fix(), Some(CheckFix::SetSystem));
    // One reason per game, and the same games the numbers call unchecked or old.
    assert_eq!(c.by_game.len(), c.current_games);
}

#[test]
fn a_checked_game_loses_its_waiting_reason_and_a_verified_one_has_none() {
    use crate::dat::game_check::CheckWhy;
    let f = library();
    f.sized();
    let registry = f.registry();
    verify_games(
        &f.db,
        &BTreeSet::from([1, 2, 3, 4, 5]),
        inputs_for(&registry, &f),
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    let c = counts(&f);
    assert!(
        !c.by_game.contains_key(&1) && !c.by_game.contains_key(&2),
        "verified"
    );
    assert_eq!(c.by_game[&3].why, CheckWhy::NoMatch);
    assert_eq!(c.by_game.len(), 3);
}

/// The catalogue lists game 1's exact contents under two titles.
fn one_file_two_titles() -> Fixture {
    let f = library();
    let list = std::fs::read_to_string(&f.dat).unwrap();
    let entry = list
        .split_inclusive("</game>")
        .next()
        .and_then(|first| first.find("<game ").map(|at| first[at..].to_string()))
        .unwrap();
    std::fs::write(
        &f.dat,
        list.replace(
            "</datafile>",
            &format!(
                "{}</datafile>",
                entry.replace("<game name=\"Game 0000\">", "<game name=\"Other Title\">")
            ),
        ),
    )
    .unwrap();
    f.sized();
    let registry = f.registry();
    verify_games(
        &f.db,
        &BTreeSet::from([1, 2, 3, 4, 5]),
        inputs_for(&registry, &f),
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
    )
    .unwrap();
    f
}

#[test]
fn only_exact_contents_under_several_titles_and_folders_without_a_system_need_a_person() {
    use crate::dat::game_check::CheckWhy;
    let f = one_file_two_titles();
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!(c.needs_choice, 1, "{c:?}");
    let ids: Vec<i64> = c.decisions.titles.iter().map(|t| t.archive_id).collect();
    assert_eq!(ids, vec![1]);
    // Game 5 has no system: one folder to say something about.
    assert_eq!(c.decisions.folders_to_ask().count(), 1);
    assert_eq!(c.decisions.games_to_ask(), 1);
    // Game 3 is in no catalogue: a result, never a decision.
    assert_eq!(c.by_game[&3].why, CheckWhy::NoMatch);
    assert_eq!(c.decisions.answers(), 2);
}

/// A game that lost its system keeps an old "in no catalogue": the folder
/// still needs a system, and its number is every such game in it.
#[test]
fn a_game_without_a_system_is_asked_about_whatever_was_saved_for_it() {
    let f = one_file_two_titles();
    let before = counts(&f);
    assert_eq!(before.decisions.games_to_ask(), 1);
    let changed = rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute(
            "UPDATE platform_assignments SET is_current = 0 WHERE archive_id = 3",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!(c.waiting.get(&WaitingFor::SystemKnown), Some(&2), "{c:?}");
    assert_eq!(c.decisions.games_to_ask(), 2);
    assert_eq!(c.checked_no_match + 1, before.checked_no_match);
}

#[test]
fn a_missing_file_is_never_a_decision() {
    use crate::dat::game_check::CheckWhy;
    let f = one_file_two_titles();
    f.mark_missing(1);
    f.mark_missing(5);
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!((c.needs_choice, c.decisions.answers()), (0, 0), "{c:?}");
    assert_eq!(c.by_game[&1].why, CheckWhy::FileMoved);
}

/// Marked as gone, but the library never recorded which storage the folder is
/// on, so nothing shows that the file is really gone. Nobody is asked for the
/// system of a game that is not here, and Detect Systems leaves it out too.
#[test]
fn a_game_marked_gone_on_storage_never_recorded_is_no_decision() {
    use crate::dat::game_check::CheckWhy;
    let f = one_file_two_titles();
    f.mark_missing_on_unknown_storage(1);
    f.mark_missing_on_unknown_storage(5);
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!((c.file_moved, c.needs_choice), (0, 0), "{c:?}");
    assert_eq!(c.waiting.get(&WaitingFor::SystemKnown), None);
    assert_eq!((c.decisions.answers(), c.decisions.games_to_ask()), (0, 0));
    for id in [1, 5] {
        let why = &c.by_game[&id].why;
        assert_eq!(*why, CheckWhy::Waiting(WaitingFor::FileAccess));
    }
    let games = Database::open_read_only(&f.db).unwrap().all_folder_games();
    assert!(
        games
            .unwrap()
            .iter()
            .all(|game| ![1, 5].contains(&game.archive_id))
    );
}

/// The catalogue lists the same title twice: there is one title, so nothing to
/// choose. The count says so like the game's own page does.
#[test]
fn a_title_listed_twice_is_not_a_choice() {
    use crate::dat::game_check::CheckWhy;
    let f = one_file_two_titles();
    let changed = rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute(
            "UPDATE library_dat_identities SET facts_json = \
             CAST(json_set(CAST(facts_json AS TEXT), '$.ambiguous_candidates', \
             json('[\"Game 0000\",\"Game 0000\"]')) AS BLOB) \
             WHERE archive_id = 1",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!((c.needs_choice, c.decisions.titles.len()), (0, 0));
    assert_eq!(c.checked_unsettled, 1);
    assert!(matches!(c.by_game[&1].why, CheckWhy::Unsettled(_)));
}

/// A drive that is only disconnected: its files cannot be reached, but no scan
/// found them gone, so no game becomes an old record.
#[test]
fn games_on_a_disconnected_drive_are_not_gone() {
    let f = one_file_two_titles();
    std::fs::rename(&f.root, f.root.with_file_name("unplugged")).unwrap();
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!((c.current_games, c.file_moved), (5, 0), "{c:?}");
    // The folder still needs its system when the drive is back.
    assert_eq!(c.decisions.games_to_ask(), 1);
}

#[test]
fn entries_that_do_not_confirm_a_game_are_a_result_and_not_a_decision() {
    use crate::dat::game_check::{CheckFix, CheckWhy};
    let f = one_file_two_titles();
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute(
            "UPDATE library_dat_identities SET verification_state = 'conflicting', \
             facts_json = CAST(json_set(CAST(facts_json AS TEXT), '$.verification_state', \
             json('{\"state\":\"conflicting\",\"detail\":\"the parts differ\"}')) AS BLOB) \
             WHERE archive_id = 1",
            [],
        )
        .unwrap();
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!((c.needs_choice, c.decisions.titles.len()), (0, 0));
    assert_eq!(c.checked_unsettled, 1);
    assert_eq!(c.decisions.nothing_to_choose.len(), 1);
    assert!(c.decisions.nothing_to_choose[0].sentence.is_some());
    assert!(!c.families_used["ZX Spectrum"].is_empty());
    assert!(matches!(c.by_game[&1].why, CheckWhy::Unsettled(_)));
    assert_eq!(c.by_game[&1].fix(), Some(CheckFix::SeeEvidence));
}

/// Home and Identify Games show the count, Detect Systems shows its list of
/// folders: on one library with a removed game folder both say the same, also
/// after that folder is added again.
#[test]
fn the_count_and_the_list_of_folders_agree_with_a_removed_game_folder() {
    let f = library();
    let old = f.dir.path().join("old");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("still.bin"), b"still there").unwrap();
    // So the later removal always moves the folder's time (coarse ticks).
    crate::record_standing::tests::set_folder_time_in_the_past(&old);
    let set_folders = |folders: &[PathBuf]| {
        crate::Database::open_or_create(&f.db)
            .unwrap()
            .register_source_folders(folders)
            .unwrap()
    };
    let both = [f.root.clone(), old.clone()];
    let source = set_folders(&both)[1].id;
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    // One file is still where it was; the other two are gone.
    for (id, name) in [(11, "still.bin"), (12, "gone.bin"), (13, "lost.bin")] {
        f.add(id, name, None, None);
        conn.execute(
            "UPDATE archives SET source_folder_id = ?1, absolute_path_cached = ?2 WHERE id = ?3",
            rusqlite::params![source, old.join(name).as_os_str().as_bytes(), id],
        )
        .unwrap();
    }
    let agree = |expected: (usize, usize)| {
        let c = counts(&f);
        assert!(c.is_consistent(), "{c:?}");
        let counted = (
            c.decisions.folders_to_ask().count(),
            c.decisions.games_to_ask(),
        );
        let listed = crate::unsystemed_folders::unsystemed_folders(
            &crate::Database::open_read_only(&f.db).unwrap(),
            &crate::confirmed_folders::store_path(&f.db),
            &crate::source_availability::SourceProber::live(),
        )
        .unwrap();
        let games: usize = listed.folders.iter().map(|folder| folder.games).sum();
        assert_eq!((listed.folders.len(), games), counted, "{listed:?}");
        assert_eq!(listed.total_games, games);
        assert_eq!(counted, expected);
    };
    agree((2, 4));
    set_folders(std::slice::from_ref(&f.root));
    // Only the file that is still there is a game; the others are old records.
    agree((2, 2));
    // Removed outside EmuWiz: found by the background pass (never by a
    // page visit), after which the count and the folder list read the same
    // refreshed snapshot.
    std::fs::remove_file(old.join("still.bin")).unwrap();
    let pass = crate::record_standing::refresh_external_changes();
    assert!(pass.changed >= 1, "{pass:?}");
    agree((1, 1));
    set_folders(&both);
    agree((2, 4));
}

#[test]
fn a_current_not_listed_answer_reads_as_checked_and_never_as_waiting_for_a_check() {
    use crate::dat::rom_organisation::name_sources::{
        CHECKED_NO_ANSWER, NO_VERIFIED_NAME, checked_not_listed,
    };
    let reason = checked_not_listed("2026-12-27");
    // The pages that handle a checked game find it by this start.
    assert!(reason.starts_with(CHECKED_NO_ANSWER), "{reason}");
    assert!(reason.contains("none of them lists it"), "{reason}");
    assert!(reason.contains("2026-12-27"), "{reason}");
    assert!(!reason.contains("not been checked"), "{reason}");
    assert_ne!(reason, NO_VERIFIED_NAME);
}

/// A Switch update and a DLC are in the list but not in the total or any part:
/// the parts still add up to the games, and the left-out ones are counted.
#[test]
fn switch_updates_and_dlc_are_left_out_of_the_total_and_counted_apart() {
    let f = library();
    f.add(
        6,
        "Super Game [0100ABCD01234000][v0].nsp",
        Some(b"base"),
        Some("Nintendo Switch"),
    );
    f.add(
        7,
        "Super Game [0100ABCD01234800][v65536].nsp",
        Some(b"update"),
        Some("Nintendo Switch"),
    );
    f.add(
        8,
        "Super Game [0100ABCD01235001][v0].nsp",
        Some(b"dlc"),
        Some("Nintendo Switch"),
    );
    f.add(
        9,
        "Other Game.nsp",
        Some(b"no id, kind not known"),
        Some("Nintendo Switch"),
    );
    let c = counts(&f);
    assert!(c.is_consistent(), "{c:?}");
    assert_eq!(c.updates_and_dlc, 2);
    assert_eq!(
        c.all.current_games,
        5 + 2,
        "the base game and the unknown one count"
    );
    let said = crate::dat::workflow_status::GameCounts::from_collection(&c);
    assert_eq!(said.updates_and_dlc, 2);
    assert_eq!(said.games, 7);
    assert!(
        c.states.contains_key(&7) && c.states.contains_key(&8),
        "rows keep their state"
    );
}

/// An update or DLC known to be missing is left out of the total like the
/// others, but is not said to be here.
#[test]
fn a_missing_update_is_left_out_but_not_counted_as_here() {
    let counts = CollectionCounts {
        updates_and_dlc: 3,
        updates_and_dlc_missing: 1,
        ..Default::default()
    };
    let said = crate::dat::workflow_status::GameCounts::from_collection(&counts);
    assert_eq!(said.updates_and_dlc, 2);
}

/// Owner, 2027-01-01: "Never interpret database timeouts or failed reads as
/// negative identification results." Name decisions that cannot be read are
/// not "no decisions": the count says so instead of asking again.
#[test]
fn name_decisions_that_cannot_be_read_are_an_error_not_no_decisions() {
    let f = library();
    f.sized();
    let registry = f.registry();
    let count = || collection_counts(&f.db, inputs_for(&registry, &f));
    assert!(count().is_ok(), "nothing ever saved is no error");
    let names = crate::database::name_candidates::name_decisions_path(&f.db);
    std::fs::write(&names, [0x5a_u8; 8192]).unwrap();
    let error = count().unwrap_err();
    assert!(error.contains("your choices of name is damaged"), "{error}");
}

/// A catalogue with new contents: the page counts the same games as verified,
/// says how many stand by the earlier revision, and plans them after the games
/// that were never checked. A match by another list then counts once.
#[test]
fn games_of_a_changed_catalogue_stay_counted_and_are_planned() {
    use crate::dat::workflow_status::GameCounts;
    let f = library();
    f.sized();
    let check = |registry: &DatSourceRegistry| {
        verify_games(
            &f.db,
            &BTreeSet::from([1, 2, 3]),
            inputs_for(registry, &f),
            &TrustedRoots::none(),
            &AtomicBool::new(false),
            &|_| {},
        )
        .unwrap();
    };
    let registry = f.registry();
    check(&registry);
    let before = counts(&f);
    assert_eq!((before.verified, before.verified_by_older), (2, 0));

    // The second game is not in the new revision, but in another list.
    f.write_games_dat(2, "v2");
    let other = f.dir.path().join("other.dat");
    std::fs::copy(&f.dat, &other).unwrap();
    f.write_games_dat(1, "v2");
    let after = counts(&f);
    assert!(after.is_consistent(), "{after:?}");
    assert_eq!((after.verified, after.verified_by_older), (2, 2));
    assert_eq!(GameCounts::from_collection(&after).by_older_revision, 2);
    // Only the third game, which the list never had, is asked of it alone.
    let alone: Vec<i64> = (f.plan().groups.iter())
        .flat_map(|group| group.items.iter().map(|item| item.archive_id))
        .collect();
    assert_eq!(alone, [3]);
    let registry = f.registry();
    let plan = super::first_matching::plan_with(&f.db, inputs_for(&registry, &f)).plan;
    assert_eq!(plan.by_status().get(&Status::OlderRevision), Some(&2));

    let arcade = std::fs::read_to_string(&other)
        .unwrap()
        .replace("Games - [TAP]", "Games - Arcade - [TAP]");
    std::fs::write(&other, arcade).unwrap();
    let mut both = f.registry();
    let mut entry = DatSourceEntry::new("other".into(), "Other".into(), other, DatSourceKind::File);
    entry.set_platform_by_person(Some("ZX Spectrum".into()));
    super::first_matching::validated(&mut entry);
    both.add(entry).unwrap();
    // Stopped between the two lists: nobody has answered yet, also after a
    // restart (every count here opens the library anew). No time is left to
    // finish the games being checked.
    crate::dat::reaudit::FINISH_SET_FOR_TEST.set(std::time::Duration::ZERO);
    let stop = AtomicBool::new(false);
    let plan = super::first_matching::plan_with(&f.db, inputs_for(&both, &f)).plan;
    super::first_matching::run_with(&f.db, inputs_for(&both, &f), &plan, 10, &stop, &|event| {
        if matches!(
            event,
            ReauditProgress::CatalogueOfSet {
                index: 2,
                of: 2,
                ..
            }
        ) {
            stop.store(true, Ordering::Relaxed);
        }
    });
    assert!(stop.load(Ordering::Relaxed), "the first list was asked");
    let still = collection_counts(&f.db, inputs_for(&both, &f)).unwrap();
    assert_eq!(
        (still.verified, still.verified_by_older),
        (2, 2),
        "{still:?}"
    );

    check(&both);
    let now = collection_counts(&f.db, inputs_for(&both, &f)).unwrap();
    assert!(now.is_consistent(), "{now:?}");
    assert_eq!((now.verified, now.verified_by_older), (2, 0), "{now:?}");
}
