use super::lists::{
    families_missing, folder_words, gone_words, suggested, unlisted_help, what_is_left,
};
use super::*;
use archivefs_core::dat::game_check::{CheckWhy, GameCheck};
use archivefs_core::dat::model::DatEcosystem;
use archivefs_core::dat::open_decisions::{FolderSystem, OpenDecisions, OpenTitle, UnknownFolder};

fn card(platform: &str, not_checked: usize) -> Card {
    Card {
        platform: platform.into(),
        tally: Tally {
            games: 10,
            identified: 10 - not_checked,
            not_checked,
            counted: true,
            ..Default::default()
        },
        installed: 0,
    }
}

fn open_title(archive_id: i64, suggested: Option<&str>) -> OpenTitle {
    OpenTitle {
        archive_id,
        source_id: "list".into(),
        suggested: suggested.map(Into::into),
    }
}

/// Six titles, one folder that asks and one that has its system, and games
/// that are a result: in no catalogue, not confirmed, or gone.
fn counts() -> CollectionCounts {
    let part = Buckets {
        current_games: 2_106,
        verified: 40,
        needs_choice: 6,
        checked_no_match: 2_000,
        checked_unsettled: 10,
        file_moved: 50,
        ..Default::default()
    };
    let folder = |name: &str, system, games| UnknownFolder {
        folder: name.into(),
        system,
        games,
        kinds: [".d64".to_string()].into(),
    };
    CollectionCounts {
        all: part.clone(),
        by_system: [("NDS".to_string(), part)].into(),
        decisions: OpenDecisions {
            titles: (1..=6).map(|id| open_title(id, None)).collect(),
            folders: vec![
                folder("/g/ipf", FolderSystem::Ask("No name.".into()), vec![8, 9]),
                folder(
                    "/g/dreamcast",
                    FolderSystem::ConfirmedButNotUsed {
                        platform: "Dreamcast".into(),
                        wrong_kind: true,
                    },
                    vec![7],
                ),
            ],
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn only_titles_and_unnamed_folders_are_decisions() {
    let points = what_is_left(&counts(), 6);
    let decisions: Vec<_> = points.iter().filter(|point| point.decision).collect();
    assert_eq!(decisions.len(), 2);
    assert_eq!(decisions[0].listed, Listed::Titles);
    assert!(decisions[0].words.starts_with("6 games are listed"));
    assert_eq!(decisions[1].listed, Listed::Folders);
    assert_eq!(decisions[1].words, "1 folder has no system yet (2 games)");
    let results: Vec<_> = points.iter().filter(|point| !point.decision).collect();
    assert_eq!(results.len(), 3);
    assert!(results[0].words.starts_with("1 game left out"));
    assert!(results[1].words.starts_with("2,000 games checked"));
    assert!(results[2].words.starts_with("10 games checked"));
    assert!(what_is_left(&CollectionCounts::default(), 0).is_empty());
}

/// A folder that has its system is no question any more, but it stays findable
/// with which files were left out and why.
#[test]
fn files_left_out_of_an_answered_folder_are_a_result_with_its_reason() {
    let answered = |wrong_kind| UnknownFolder {
        folder: "/g/saturn".into(),
        system: FolderSystem::ConfirmedButNotUsed {
            platform: "Saturn".into(),
            wrong_kind,
        },
        games: vec![1, 2, 3],
        kinds: [".d64".to_string(), ".tap".to_string()].into(),
    };
    let counts = CollectionCounts {
        decisions: OpenDecisions {
            folders: vec![answered(true)],
            ..Default::default()
        },
        ..Default::default()
    };
    let points = what_is_left(&counts, 0);
    assert_eq!(points.len(), 1);
    assert!(!points[0].decision);
    assert_eq!(points[0].listed, Listed::Folders);
    assert_eq!(
        points[0].words,
        "3 games left out in 1 folder that already has a system"
    );
    let why = folder_words(&answered(true));
    assert!(why.contains("does not use .d64, .tap files"), "{why}");
    let away = folder_words(&answered(false));
    assert!(away.contains("Another drive"), "{away}");
}

#[test]
fn records_whose_file_is_gone_are_said_and_never_asked_about() {
    let mut counts = counts();
    assert_eq!(
        gone_words(&counts).as_deref(),
        Some("50 old records whose file is no longer there")
    );
    let part = Buckets {
        current_games: 3,
        file_moved: 3,
        ..Default::default()
    };
    counts.by_system.insert("(no system)".into(), part);
    assert_eq!(
        gone_words(&counts).as_deref(),
        Some("50 old records whose file is no longer there (3 of them never had a system)")
    );
    let asked = what_is_left(&counts, 6);
    assert!(asked.iter().all(|point| !point.words.contains("no longer")));
    assert_eq!(gone_words(&CollectionCounts::default()), None);
}

#[test]
fn a_card_counts_present_games_only_and_each_once() {
    let systems = tallies(&counts());
    let tally = systems.values().next().unwrap();
    assert_eq!(tally.games, 2_106 - 50);
    assert_eq!(
        tally.identified + tally.choose + tally.not_listed + tally.not_confirmed,
        tally.games
    );
    // Games without a system are folders, not a system's card.
    let part = Buckets {
        current_games: 1,
        ..Default::default()
    };
    let none = CollectionCounts {
        by_system: [("(no system)".to_string(), part)].into(),
        ..Default::default()
    };
    assert!(tallies(&none).is_empty());
}

/// Every part of a count is on the card once, also one that is new.
#[test]
fn the_parts_of_a_card_add_up_to_its_games() {
    let waiting = [
        (WaitingFor::Catalogue, 1),
        (WaitingFor::SystemKnown, 2),
        (WaitingFor::FileAccess, 3),
        (WaitingFor::NetworkStorage, 4),
    ];
    let part = Buckets {
        current_games: 100,
        verified: 5,
        verified_unconfirmed: 2,
        arcade_sets_checked: 6,
        arcade_sets_complete: 1,
        checked_no_match: 7,
        checked_unsettled: 8,
        needs_choice: 9,
        file_moved: 10,
        needs_checking_again: 11,
        checked_again_later: 3,
        ready_to_check: 12,
        tried_again_later: 13,
        unplaced: 9,
        waiting: waiting.into(),
        ..Default::default()
    };
    for special in [false, true] {
        let mut tally = Tally::default();
        tally.add(&part, special);
        assert_eq!(tally.games, 90);
        let parts = tally.identified
            + tally.choose
            + tally.not_confirmed
            + tally.not_listed
            + tally.not_checked
            + tally.no_catalogue
            + tally.no_system;
        assert_eq!(parts, tally.games, "{tally:?}");
    }
}

/// The card and the installed games are together what the Library shows.
#[test]
fn a_card_names_the_installed_games_apart() {
    let mut card = card("PS3", 0);
    assert_eq!(card.games_words(), "10 games");
    card.installed = 1;
    assert_eq!(card.games_words(), "10 games and 1 installed game");
    card.installed = 1_200;
    assert_eq!(card.games_words(), "10 games and 1,200 installed games");
}

/// Compared with special lists only: waiting for a catalogue, here as on the
/// catalogue page, and in no list of results.
#[test]
fn what_special_lists_do_not_name_is_no_result() {
    use archivefs_core::dat::catalogue_selection::ListsInUse;
    use archivefs_core::dat::workflow_status::GameCounts;
    let mut counts = counts();
    let part = Buckets {
        current_games: 30,
        checked_no_match: 20,
        checked_unsettled: 10,
        ..Default::default()
    };
    counts.all.current_games += 30;
    counts.all.checked_no_match += 20;
    counts.all.checked_unsettled += 10;
    counts.by_system.insert("GameCube".into(), part);
    let only_special = ListsInUse {
        normal: false,
        managed: false,
    };
    counts.lists.insert("GameCube".into(), only_special);
    let points = what_is_left(&counts, 0);
    let words = |listed| {
        let point = points.iter().find(|point| point.listed == listed);
        point.map(|point| point.words.as_str())
    };
    let same = "2,000 games checked, no catalogue match";
    assert_eq!(words(Listed::InNoCatalogue), Some(same));
    let same = "10 games checked, but not confirmed";
    assert_eq!(words(Listed::NotConfirmed), Some(same));
    let special = "30 games checked with special lists only";
    assert_eq!(words(Listed::SpecialListsOnly), Some(special));
    let waiting: usize = tallies(&counts).values().map(|one| one.no_catalogue).sum();
    let status = GameCounts::from_collection(&counts);
    assert_eq!((waiting, status.why_waiting.no_catalogue), (30, 30));
    assert_eq!(status.checked_without_match, 2_000 + 10);
    let check = GameCheck {
        why: CheckWhy::NoMatch,
    };
    let label = row_label(&check, true).unwrap().1;
    assert_eq!(label, "checked with special lists only");
}

#[test]
fn wizzy_says_what_needs_the_person_then_what_is_unchecked() {
    let cards = [card("PSX", 0), card("Dreamcast", 4)];
    let first = advice(&cards, Some((6, 1, 2))).unwrap();
    assert!(
        first.words.starts_with(
            "6 games need you to say which title is yours, and 1 folder needs a system (2 games)."
        ),
        "{}",
        first.words
    );
    assert_eq!(first.opens, Some(Opens::List(Listed::Titles)));
    let folders = advice(&cards, Some((0, 1, 2))).unwrap();
    assert_eq!(folders.opens, Some(Opens::List(Listed::Folders)));
    let unchecked = advice(&cards, Some((0, 0, 0))).unwrap();
    assert!(
        unchecked
            .words
            .starts_with("4 games are awaiting their first check."),
        "{}",
        unchecked.words
    );
    assert_eq!(unchecked.opens, Some(Opens::System("Dreamcast".into())));
    let done = advice(&[card("PSX", 0)], Some((0, 0, 0))).unwrap();
    assert_eq!(done.opens, None);
    assert!(advice(&[], None).is_none());
}

/// Work in several systems, or on network storage only, is one press for
/// everything: nobody has to visit the systems one by one.
#[test]
fn wizzy_offers_the_whole_library_when_more_than_one_system_waits() {
    let several = [card("PSX", 3), card("Dreamcast", 4)];
    let asked = advice(&several, Some((0, 0, 0))).unwrap();
    assert_eq!(asked.opens, None, "the one button stands below");
    assert!(
        asked.words.starts_with(
            "7 games are awaiting their first check. \u{201c}Identify the whole library\u{201d} below"
        ),
        "{}",
        asked.words
    );
    let mut network = card("GBA", 2);
    network.tally.on_network = 2;
    let arcade = card("Arcade", 9);
    let left = to_identify(&[network.clone(), arcade]);
    assert_eq!((left.first, left.network, left.games(true)), (0, 2, 2));
    let only = advice(&[network], Some((0, 0, 0))).unwrap();
    assert!(only.words.contains("says first how much"), "{}", only.words);
    assert!(
        only.words
            .contains("2 games are on network storage, which is read only when you ask."),
        "{}",
        only.words
    );
}

#[test]
fn before_the_count_nothing_is_called_final() {
    let counting = advice(&[card("PSX", 1)], None).unwrap();
    assert!(counting.words.contains("still counting"));
    let tally = Tally::before_the_count(
        5,
        &CheckSummary {
            verified: 2,
            no_match: 3,
            ..Default::default()
        },
    );
    assert_eq!((tally.not_listed, tally.choose), (0, 0));
    assert!(plain_result(&tally).starts_with("Checking"));
}

#[test]
fn results_read_as_plain_sentences() {
    let tally = |games, identified, choose, not_checked, not_listed| Tally {
        games,
        identified,
        choose,
        not_checked,
        not_listed,
        counted: true,
        ..Default::default()
    };
    assert_eq!(plain_result(&tally(0, 0, 0, 0, 0)), "No games here yet.");
    assert_eq!(
        plain_result(&tally(1, 1, 0, 0, 0)),
        "All 1 game content-verified."
    );
    assert!(plain_result(&tally(7, 0, 0, 7, 0)).contains("Identify these games"));
    // A game in no catalogue is a result; no decision is asked for.
    assert_eq!(
        plain_result(&tally(50, 40, 0, 0, 10)),
        "40 games content-verified, 10 checked, no catalogue match."
    );
    // ScummVM's own detector is said so, never called a content match.
    let scummvm = Tally {
        games: 3,
        by_scummvm: 3,
        counted: true,
        ..Default::default()
    };
    assert_eq!(
        plain_result(&scummvm),
        "All 3 games identified by ScummVM itself."
    );
    let mixed = Tally {
        games: 5,
        identified: 2,
        by_scummvm: 3,
        counted: true,
        ..Default::default()
    };
    assert_eq!(
        plain_result(&mixed),
        "All 5 games: 2 content-verified, 3 identified by ScummVM itself."
    );
}

#[test]
fn a_game_whose_file_is_gone_is_in_no_list() {
    let label = |why| row_label(&GameCheck { why }, false);
    assert_eq!(label(CheckWhy::FileMoved), None);
    let choice = label(CheckWhy::NeedsChoice).unwrap();
    let unlisted = label(CheckWhy::NoMatch).unwrap();
    assert!(choice.0 < unlisted.0, "what needs the person comes first");
}

#[test]
fn only_titles_the_file_name_points_at_are_chosen_together() {
    let titles = [open_title(1, Some("A (Japan)")), open_title(2, None)];
    let ready = suggested(&titles);
    assert_eq!(ready.len(), 1);
    assert_eq!(
        (ready[0].archive_id, ready[0].title.as_str()),
        (1, "A (Japan)")
    );
}

#[test]
fn a_game_in_no_catalogue_is_told_which_catalogue_was_not_used() {
    let mut counts = counts();
    let expected = families_missing(&counts, "NES");
    assert!(!expected.is_empty(), "a system with known catalogues");
    counts
        .families_used
        .insert("NES".into(), expected.iter().copied().collect());
    assert!(families_missing(&counts, "NES").is_empty());
    let help = unlisted_help(&[DatEcosystem::NoIntro], &[DatEcosystem::Tosec]);
    assert!(help.starts_with("Checked with No-Intro. Not used here yet: TOSEC."));
    assert!(unlisted_help(&[], &[]).contains("No other catalogue is known"));
}

#[test]
fn a_title_that_stayed_is_counted_apart_from_the_saved_ones() {
    let title = |archive_id| TitleToSave {
        archive_id,
        source_id: "list".into(),
        title: "A".into(),
    };
    let saved = TitlesSaved {
        done: vec![title(1)],
        stayed: vec![(title(2), "it was changed again".into())],
        undone: true,
    };
    assert_eq!(
        saved.sentence(),
        "1 title taken back. No game file was changed. 1 title stayed as it was."
    );
}

#[test]
fn page_cards_activity_and_wizzy_say_the_same_number() {
    let counts = counts();
    let titles = counts.all.needs_choice;
    assert_eq!(counts.decisions.titles.len(), titles);
    assert!(
        what_is_left(&counts, titles)[0]
            .words
            .starts_with("6 games ")
    );
    let cards: usize = tallies(&counts).values().map(|tally| tally.choose).sum();
    assert_eq!(cards, titles);
    assert!(super::super::auto_identify::counts_text(&counts).contains("6 need your choice"));
    let wizzy = counts.decisions.sentence().unwrap();
    assert!(wizzy.starts_with("6 games need you"), "{wizzy}");
    let page = advice(&[], Some((titles, 1, 2))).unwrap();
    assert!(page.words.starts_with(&wizzy), "{} / {wizzy}", page.words);
}

/// Undo takes back exactly the titles chosen together. One the person changed
/// again meanwhile keeps its newer answer, and is named as the one that stayed.
#[test]
fn undo_takes_back_the_chosen_titles_and_keeps_one_changed_since() {
    use crate::gui_v2::dat_exact_tests;
    use archivefs_core::Database;
    use archivefs_core::dat::library_identity_summary::DatVerificationState;
    let names = [
        "Synthetic Game (USA)".to_string(),
        "Second Game (USA)".into(),
    ];
    let fixture = dat_exact_tests::fixture(&names);
    dat_exact_tests::audit_and_save(&fixture);
    let rows: Vec<_> = {
        let database = Database::open_read_only(&fixture.db).unwrap();
        [1, 2]
            .map(|id| {
                database
                    .library_dat_identities_for_item(id)
                    .unwrap()
                    .remove(0)
            })
            .into()
    };
    rusqlite::Connection::open(&fixture.db)
        .unwrap()
        .execute("DELETE FROM library_dat_identities", [])
        .unwrap();
    let mut together = Vec::new();
    {
        let mut database = Database::open_or_create(&fixture.db).unwrap();
        for (id, mut row) in [1_i64, 2].into_iter().zip(rows) {
            row.verification_state = DatVerificationState::AmbiguousMultipleCandidates {
                algorithm: "SHA-1".into(),
                candidate_count: 2,
            };
            row.hash_evidence.matched_algorithm = Some("SHA-1".into());
            row.hash_evidence.matched_value = Some("ab".repeat(20));
            row.canonical = Default::default();
            let mut other = row.matched_entries[0].clone();
            other.game_name = "Other Title".into();
            row.matched_entries.push(other);
            row.ambiguous_candidates = row
                .matched_entries
                .iter()
                .map(|entry| entry.game_name.clone())
                .collect();
            database.persist_library_dat_identity(id, &row).unwrap();
            together.push(TitleToSave {
                archive_id: id,
                source_id: row.source.source_id.clone(),
                title: row.ambiguous_candidates[0].clone(),
            });
        }
    }
    let chosen = |id: i64| {
        Database::open_read_only(&fixture.db)
            .unwrap()
            .library_dat_identities_for_item(id)
            .unwrap()
            .remove(0)
            .person_choice
            .map(|choice| choice.title)
    };
    let saved = save_titles_at(&fixture.db, together.clone(), false);
    assert_eq!((saved.done.len(), saved.stayed.len()), (2, 0), "{saved:?}");
    assert_eq!(chosen(1), Some(together[0].title.clone()));

    // The person changes the second one to its other title.
    let second = TitleToSave {
        title: "Other Title".into(),
        ..together[1].clone()
    };
    assert_eq!(
        save_titles_at(&fixture.db, vec![together[1].clone()], true)
            .done
            .len(),
        1
    );
    assert_eq!(
        save_titles_at(&fixture.db, vec![second], false).done.len(),
        1
    );

    let undone = save_titles_at(&fixture.db, together.clone(), true);
    assert_eq!(undone.done, vec![together[0].clone()]);
    assert_eq!(undone.stayed.len(), 1);
    assert_eq!(undone.stayed[0].0, together[1]);
    assert!(undone.stayed[0].1.contains("changed again"));
    assert_eq!(chosen(1), None);
    assert_eq!(chosen(2).as_deref(), Some("Other Title"));
}

/// Every opened list is a named level of the breadcrumb, each with its own
/// name (the trail replaces the old second "Back" button).
#[test]
fn every_opened_list_has_its_own_name_in_the_trail() {
    let all = [
        Listed::Titles,
        Listed::Folders,
        Listed::NotConfirmed,
        Listed::InNoCatalogue,
        Listed::SpecialListsOnly,
    ];
    let names: std::collections::BTreeSet<_> = all.iter().map(|listed| listed.crumb()).collect();
    assert_eq!(names.len(), all.len());
    assert!(names.iter().all(|name| !name.trim().is_empty()));
}

/// Games awaiting a first check were told to "Check again". Mr Wizzy says
/// "again" only for games that were checked before, sends games no list covers to DAT Catalogues, and never
/// offers another check for games that were checked without a match.
#[test]
fn wizzy_never_says_check_again_for_games_never_checked_or_without_a_list() {
    let with = |change: fn(&mut Tally)| {
        let mut one = card("Amiga", 0);
        change(&mut one.tally);
        [one]
    };
    let first = advice(&with(|t| t.not_checked = 1_500), Some((0, 0, 0))).unwrap();
    assert!(
        first
            .words
            .starts_with("1,500 games are awaiting their first check."),
        "{}",
        first.words
    );
    assert!(
        !first.words.to_lowercase().contains("again"),
        "{}",
        first.words
    );
    assert!(first.button.starts_with("Identify "), "{}", first.button);

    let again = advice(
        &with(|t| (t.not_checked, t.check_again) = (7, 7)),
        Some((0, 0, 0)),
    )
    .unwrap();
    assert!(
        again.words.starts_with("7 games need checking again:"),
        "{}",
        again.words
    );
    assert!(!again.words.contains("first check"), "{}", again.words);
    assert!(
        again.button.starts_with("Check ") && again.button.ends_with(" again"),
        "{}",
        again.button
    );

    let both = advice(
        &with(|t| (t.not_checked, t.check_again, t.no_catalogue) = (10, 3, 5)),
        Some((0, 0, 0)),
    )
    .unwrap();
    assert!(
        both.words
            .starts_with("7 games are awaiting their first check."),
        "{}",
        both.words
    );
    assert!(
        both.words.contains("Another 3 games need checking again"),
        "{}",
        both.words
    );
    assert!(
        both.words
            .contains("No suitable catalogue is available for another 5 games"),
        "{}",
        both.words
    );

    let no_list = advice(&with(|t| t.no_catalogue = 40), Some((0, 0, 0))).unwrap();
    assert!(
        no_list
            .words
            .starts_with("No suitable catalogue is available for 40 games"),
        "{}",
        no_list.words
    );
    assert!(
        !no_list.words.to_lowercase().contains("again"),
        "{}",
        no_list.words
    );
    assert_eq!(no_list.opens, Some(Opens::Catalogues));

    let no_match = advice(&with(|t| t.not_listed = 12), Some((0, 0, 0))).unwrap();
    assert!(
        no_match
            .words
            .contains("12 games were checked, no catalogue match: checking again will not change"),
        "{}",
        no_match.words
    );
    assert_eq!(no_match.opens, None);
}

/// Arcade sets are never sent through the ordinary check: Mr Wizzy names no
/// arcade system in his button and points to the Arcade card instead.
#[test]
fn wizzy_never_offers_the_ordinary_check_for_arcade_sets() {
    let cards = [card("Arcade", 9), card("Dreamcast", 2)];
    let mixed = advice(&cards, Some((0, 0, 0))).unwrap();
    assert!(
        mixed
            .words
            .starts_with("2 games are awaiting their first check."),
        "{}",
        mixed.words
    );
    assert_eq!(mixed.opens, Some(Opens::System("Dreamcast".into())));
    assert!(
        mixed.words.contains("on the Arcade card"),
        "{}",
        mixed.words
    );

    let only = advice(&[card("Arcade", 9)], Some((0, 0, 0))).unwrap();
    assert_eq!(only.opens, None);
    assert!(only.button.is_empty());
    assert!(
        only.words.contains("Arcade sets are checked as whole sets"),
        "{}",
        only.words
    );
    assert!(
        !only.words.contains("Nothing needs you here"),
        "{}",
        only.words
    );
}

/// Two folders without a system must not hide that games still wait for a
/// check or for a list: the figures follow, and the button stays the folders'.
#[test]
fn a_decision_does_not_hide_the_games_that_wait_for_something_else() {
    let mut psx = card("PSX", 5);
    psx.tally.check_again = 1;
    psx.tally.no_catalogue = 3;
    let cards = [psx, card("Arcade", 9)];
    let asked = advice(&cards, Some((0, 2, 6))).unwrap();
    assert_eq!(asked.opens, Some(Opens::List(Listed::Folders)));
    assert!(
        asked.words.ends_with(
            "Nothing else needs a decision from you. 4 games are awaiting their first check. \
             1 game needs checking again because a file or a list changed. No suitable \
             catalogue is available for 3 games; add a list under DAT Catalogues."
        ),
        "{}",
        asked.words
    );
    let settled = advice(&[card("PSX", 0), card("Arcade", 9)], Some((0, 2, 6))).unwrap();
    assert!(
        settled
            .words
            .ends_with("Nothing else needs a decision from you."),
        "{}",
        settled.words
    );
}

/// The words a check saves reach the figure through their one shared reading.
#[test]
fn files_of_a_kind_no_list_names_are_told_apart_in_a_system() {
    use archivefs_core::dat::collection_counts::plain_unsettled_reason;
    let reason =
        plain_unsettled_reason("Format not represented by this catalogue or unsupported container");
    let part = Buckets {
        current_games: 3,
        checked_unsettled: 3,
        unsettled_reasons: [(reason, 2), ("another".to_string(), 1)].into(),
        ..Default::default()
    };
    let counts = CollectionCounts {
        by_system: [("Amiga".to_string(), part)].into(),
        ..Default::default()
    };
    let tallies = tallies(&counts);
    let tally = tallies.values().next().unwrap();
    assert_eq!((tally.not_confirmed, tally.kind_not_listed), (3, 2));
}

/// The card and Mr Wizzy split the same games the same way: the parts of a
/// card add up to its games, and his figures are the cards' figures. A file
/// out of reach is never said to await its first check.
#[test]
fn the_cards_and_mr_wizzy_give_the_same_figures_in_the_same_words() {
    let part = Buckets {
        current_games: 21,
        verified: 1,
        checked_no_match: 2,
        needs_checking_again: 3,
        ready_to_check: 3,
        // On network storage a game waits for the person, not for its turn.
        waiting: [
            (WaitingFor::Catalogue, 5),
            (WaitingFor::FileAccess, 6),
            (WaitingFor::NetworkStorage, 1),
        ]
        .into(),
        ..Default::default()
    };
    let mut psx = card("PSX", 0);
    psx.tally = Tally::default();
    psx.tally.add(&part, false);
    assert_eq!(
        plain_result(&psx.tally),
        "1 game content-verified, 3 awaiting first check, 3 checked before, to be checked again, \
         1 on network storage, read when you ask, 6 on storage \
         that cannot be reached, 5 without a suitable catalogue, 2 checked, no catalogue match."
    );
    let words = advice(&[psx], Some((0, 0, 0))).unwrap().words;
    for same in [
        "3 games are awaiting their first check.",
        "1 game is on network storage, which is read only when you ask.",
        "Another 3 games need checking again",
        "No suitable catalogue is available for another 5 games",
        "6 games are on storage that cannot be reached now.",
    ] {
        assert!(words.contains(same), "{same}: {words}");
    }
    let mut away = card("PSX", 6);
    away.tally.out_of_reach = 6;
    let only = advice(&[away], Some((0, 0, 0))).unwrap();
    assert_eq!(only.opens, None);
    assert!(!only.words.contains("first check"), "{}", only.words);
}

#[test]
fn games_known_by_title_are_said_beside_the_result_and_never_as_verified() {
    let mut tally = Tally {
        games: 10,
        identified: 4,
        not_listed: 6,
        counted: true,
        ..Default::default()
    };
    let without = plain_result(&tally);
    tally.title_known = 5;
    let with = plain_result(&tally);
    assert!(with.starts_with(&without), "{with}");
    assert!(with.contains("4 games content-verified"), "{with}");
    assert!(
        with.ends_with("Of those not verified, 5 are known by title only."),
        "{with}"
    );
    tally.counted = false;
    assert!(!plain_result(&tally).contains("by title"));
}

/// A game is in one part only: what the count has as verified or as
/// recognised by ScummVM itself (neither is in its list of open games), and a
/// file that has gone, is not counted as known by title.
#[test]
fn only_a_game_still_open_in_the_count_is_known_by_title() {
    let check = |why| GameCheck { why };
    let counts = CollectionCounts {
        by_game: [
            (1, check(CheckWhy::NoMatch)),
            (2, check(CheckWhy::Ready)),
            (3, check(CheckWhy::FileMoved)),
        ]
        .into(),
        ..Default::default()
    };
    let open = |id| still_open(Some(&counts), id);
    assert!(open(1) && open(2));
    assert!(!open(3), "gone from its place");
    assert!(!open(4), "verified, or recognised by ScummVM itself");
    assert!(still_open(None, 4), "before the count");
}

/// DAT Catalogues gets the very number of the card, once per library and count.
#[test]
fn dat_catalogues_gets_the_titles_the_cards_have() {
    use crate::gui_v2::tests::{archive, fixture};
    use archivefs_core::dat::title_without_read::{SAVED_CHECKSUM_UNDATED, TitleWithoutRead};
    let context = egui::Context::default();
    let mut app = fixture(&context);
    let game = |id: i64| archive(id, &format!("Game {id}"), Some("SNES"));
    let mut library = super::super::library::Library::new(vec![game(1), game(2)]);
    let platform = library.games[0].platform.clone();
    for game in &mut library.games {
        game.know_title_without_read(TitleWithoutRead {
            title: "Known Title".into(),
            list: "A list".into(),
            made_for: None,
            source: SAVED_CHECKSUM_UNDATED,
        });
    }
    app.library = std::sync::Arc::new(library);
    // The second one is verified or recognised: not open in the count.
    let why = CheckWhy::NoMatch;
    app.auto_identify.counts = Some(CollectionCounts {
        by_game: [(1, GameCheck { why })].into(),
        ..Default::default()
    });
    let tallies = BTreeMap::from([(platform.clone(), Tally::default())]);
    app.auto_identify.tallies = Some(std::sync::Arc::new(tallies));
    app.titles_for_dat_catalogues();
    let shown = app.auto_identify.tallies.as_ref().unwrap();
    assert_eq!(shown[&platform].title_known, 1);
}

/// "Identify" stands only where a press can check something.
#[test]
fn identify_is_offered_only_where_a_check_can_start() {
    let counted = |not_checked, out_of_reach, no_catalogue| Tally {
        games: 5,
        not_checked,
        out_of_reach,
        no_catalogue,
        counted: true,
        ..Default::default()
    };
    assert!(can_be_checked("SNES", &counted(5, 0, 0)));
    assert!(can_be_checked("SNES", &counted(5, 4, 0)));
    assert!(!can_be_checked("SNES", &counted(5, 5, 0)), "out of reach");
    assert!(!can_be_checked("SNES", &counted(0, 0, 5)), "no catalogue");
    assert!(!can_be_checked("SNES", &counted(0, 0, 0)), "nothing open");
    assert!(!can_be_checked("Arcade", &counted(5, 0, 0)), "whole sets");
    assert!(can_be_checked("SNES", &Tally::default()), "not counted yet");
}

/// A catalogue does not bring back a drive that is away.
#[test]
fn games_out_of_reach_are_not_answered_with_a_catalogue() {
    let away = Tally {
        games: 2,
        not_checked: 2,
        out_of_reach: 2,
        counted: true,
        ..Default::default()
    };
    assert!(!can_be_checked("SNES", &away) && !needs_a_list("SNES", &away));
    assert!(needs_a_list("Arcade", &away), "Arcade as before");
    let no_list = Tally {
        games: 2,
        no_catalogue: 2,
        counted: true,
        ..Default::default()
    };
    assert!(needs_a_list("SNES", &no_list));
}
