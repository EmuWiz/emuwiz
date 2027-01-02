use super::super::check_games::GameOutcome;
use super::super::frame_memo::{COUNTS_BEHIND, COUNTS_CURRENT};
use super::*;

const CDTV: &str = "Commodore CDTV";
const NES: &str = "NES";

fn row(path: &str) -> RuleRow {
    RuleRow {
        source: PathBuf::from(path),
        title: "Game".into(),
        current: "Game.chd".into(),
        proposed: None,
        agreed: None,
        candidates: Vec::new(),
        preview: Err(NO_VERIFIED_NAME.into()),
        refusal: None,
    }
}

/// Only the system's TOSEC list is there, not its Redump list.
fn tosec_only() -> ReferenceInventory {
    ReferenceInventory {
        platforms: [CDTV.to_lowercase(), NES.to_lowercase()].into(),
        ecosystems: vec![DatEcosystem::Tosec, DatEcosystem::NoIntro],
        platform_ecosystems: [
            (CDTV.to_lowercase(), DatEcosystem::Tosec),
            (NES.to_lowercase(), DatEcosystem::NoIntro),
        ]
        .into(),
        ..ReferenceInventory::default()
    }
}

fn with_redump() -> ReferenceInventory {
    let mut inventory = tosec_only();
    inventory
        .platform_ecosystems
        .insert((CDTV.to_lowercase(), DatEcosystem::Redump));
    inventory.ecosystems.push(DatEcosystem::Redump);
    inventory
}

fn read(state: &RuleState, inventory: &ReferenceInventory) -> Needs {
    needs_from(inventory, &[], state.platforms.values())
}

/// Three CDTV CHD games checked against the installed lists and still not
/// verified (two whose kind of file no list names, one no list lists), one
/// CDTV game never checked, one that fits two entries, one already named,
/// and one NES game no list lists.
fn checked_page() -> RuleState {
    let mut state = RuleState::default();
    for (path, platform) in [
        ("/g/a.chd", CDTV),
        ("/g/b.chd", CDTV),
        ("/g/c.chd", CDTV),
        ("/g/new.chd", CDTV),
        ("/g/two.chd", CDTV),
        ("/g/named.chd", CDTV),
        ("/g/n.nes", NES),
    ] {
        let mut game = row(path);
        if path == "/g/named.chd" {
            // Verified already: it has its catalogue name, nothing to check.
            game.preview =
                Err(archivefs_core::dat::rom_organisation::name_sources::NAME_UNCHANGED.into());
        }
        state.rows.push(game);
        state.platforms.insert(PathBuf::from(path), platform.into());
    }
    let checks = &mut state.check_games;
    let kind = GameOutcome::NeedsCatalogue(KIND_NOT_LISTED.into());
    checks.set_outcome("/g/a.chd".into(), kind.clone());
    checks.set_outcome("/g/b.chd".into(), kind);
    checks.set_outcome("/g/c.chd".into(), GameOutcome::NotInCatalogue);
    checks.set_outcome("/g/two.chd".into(), GameOutcome::FitsSeveral);
    checks.set_outcome("/g/n.nes".into(), GameOutcome::NotInCatalogue);
    let needs = read(&state, &tosec_only());
    state.no_catalogue_for = needs.none_for;
    state.needed_lists = needs.needed;
    state
}

#[test]
fn the_check_states_are_the_shared_ones() {
    let state = checked_page();
    let of = |path: &str| {
        let row = state
            .rows
            .iter()
            .find(|r| r.source.as_path() == std::path::Path::new(path));
        state_of(&state, row.unwrap())
    };
    assert_eq!(of("/g/a.chd"), Some(CheckState::FormatNotSupported));
    assert_eq!(of("/g/c.chd"), Some(CheckState::AbsentFromCatalogues));
    assert_eq!(of("/g/new.chd"), Some(CheckState::NotCheckedYet));
    assert_eq!(of("/g/two.chd"), Some(CheckState::Inconclusive));
    assert_eq!(of("/g/named.chd"), None);
}

#[test]
fn only_games_checked_against_the_installed_lists_are_counted_for_the_redump_list() {
    let state = checked_page();
    assert!(state.no_catalogue_for.is_empty());
    let needed = &state.needed_lists[CDTV];
    assert_eq!(needed.ecosystem, DatEcosystem::Redump);
    assert!(
        needed.automatic,
        "Redump lists come through the libretro mirror"
    );
    assert!(needed.source_link.is_some(), "the official page is given");
    // Not the game never checked, not the one that fits two entries, not the
    // one already named.
    let waiting = waiting_for_list(&state, CDTV);
    assert_eq!(
        waiting,
        ["/g/a.chd", "/g/b.chd", "/g/c.chd"]
            .map(PathBuf::from)
            .to_vec()
    );
    assert!(has_box(&state, CDTV));
    let said = needed_sentence(needed, waiting.len(), false);
    assert!(said.contains("3 games are still not verified"), "{said}");
    assert!(said.contains("match them only in part"), "{said}");
    assert!(
        said.contains("The Redump list for Commodore CDTV lists many more"),
        "{said}"
    );
    assert!(!said.contains(" need "), "{said}");
    let how = by_hand_sentence(needed);
    assert!(how.contains("does not let programs download"), "{how}");
    assert!(how.contains("ZIP"), "{how}");
    // The general line is not said a second time for the same system.
    assert!(super::super::check_games::systems_without_catalogue(&state).is_empty());
}

#[test]
fn nothing_is_offered_again_until_the_list_is_there() {
    let mut state = checked_page();
    let now = read(&state, &tosec_only());
    take_new_needs(&mut state, now);
    assert!(state.lists_arrived.is_empty());
    assert!(has_box(&state, CDTV));
    let now = read(&state, &with_redump());
    take_new_needs(&mut state, now);
    assert!(!state.needed_lists.contains_key(CDTV));
    assert_eq!(
        state.lists_arrived.get(CDTV).map(String::as_str),
        Some("the Redump list for Commodore CDTV")
    );
    assert!(!has_box(&state, CDTV));
}

#[test]
fn the_recheck_forgets_only_that_systems_waiting_games_and_never_a_named_one() {
    let mut state = checked_page();
    let now = read(&state, &with_redump());
    take_new_needs(&mut state, now);
    let named_before = state
        .rows
        .iter()
        .find(|r| r.source.ends_with("named.chd"))
        .cloned();
    // A library that does not exist: the check itself is not this test's.
    let temp = tempfile::tempdir().unwrap();
    state.paths = Some((
        temp.path().join("none.sqlite3"),
        temp.path().join("journal"),
        Default::default(),
    ));
    state.recheck_system(CDTV);
    assert!(state.lists_arrived.is_empty());
    let outcome = |path: &str| {
        state
            .check_games
            .outcome_of(std::path::Path::new(path))
            .cloned()
    };
    // The attempts the arrived list may change are forgotten...
    for path in ["/g/a.chd", "/g/b.chd", "/g/c.chd"] {
        assert_eq!(outcome(path), None, "{path}");
    }
    // ...and nothing else: not the other system's, not a choice between
    // entries, and the named game's row is as it was.
    assert_eq!(outcome("/g/n.nes"), Some(GameOutcome::NotInCatalogue));
    assert_eq!(outcome("/g/two.chd"), Some(GameOutcome::FitsSeveral));
    let named_after = state
        .rows
        .iter()
        .find(|r| r.source.ends_with("named.chd"))
        .cloned();
    assert_eq!(
        named_before.map(|r| r.preview.err()),
        named_after.map(|r| r.preview.err())
    );
}

#[test]
fn a_system_with_no_list_at_all_is_offered_its_list_before_any_check() {
    let mut state = RuleState::default();
    state.rows.push(row("/g/a.chd"));
    state
        .platforms
        .insert(PathBuf::from("/g/a.chd"), CDTV.into());
    let needs = read(&state, &ReferenceInventory::default());
    assert!(needs.none_for.contains(CDTV));
    state.no_catalogue_for = needs.none_for;
    state.needed_lists = needs.needed;
    assert_eq!(waiting_for_list(&state, CDTV).len(), 1);
    let said = needed_sentence(&state.needed_lists[CDTV], 1, true);
    assert!(said.contains("no catalogue for it is installed"), "{said}");
}

#[test]
fn an_arcade_machine_system_is_never_one_no_list_is_known_for() {
    let mut state = RuleState::default();
    state.rows.push(row("/g/game.zip"));
    state
        .platforms
        .insert(PathBuf::from("/g/game.zip"), "NeoGeo".into());
    let needs = read(&state, &ReferenceInventory::default());
    assert!(needs.unknown.is_empty());
    assert_eq!(
        needs.needed.get("NeoGeo").map(|n| n.name.as_str()),
        Some("the MAME arcade catalogue")
    );
    let mame = ReferenceInventory {
        ecosystems: vec![DatEcosystem::MAMEArcade],
        platform_ecosystems: [("arcade".to_string(), DatEcosystem::MAMEArcade)].into(),
        ..ReferenceInventory::default()
    };
    let needs = read(&state, &mame);
    assert!(needs.unknown.is_empty() && needs.needed.is_empty());
}

#[test]
fn a_system_no_catalogue_is_known_for_is_never_sent_to_look_for_one() {
    let unknown = "Thomson MO";
    let mut state = RuleState::default();
    state.rows.push(row("/g/m.k7"));
    state
        .platforms
        .insert(PathBuf::from("/g/m.k7"), unknown.into());
    let needs = read(&state, &ReferenceInventory::default());
    assert!(needs.unknown.contains(unknown));
    assert!(!needs.none_for.contains(unknown));
    assert!(!needs.needed.contains_key(unknown));
    state.check_games.set_outcome(
        "/g/m.k7".into(),
        GameOutcome::NeedsCatalogue(NO_CATALOGUE.into()),
    );
    state.no_list_known = needs.unknown;
    assert_eq!(waiting_without_known_list(&state, unknown), 1);
    assert!(super::super::check_games::systems_without_catalogue(&state).is_empty());
    let said = no_list_known_sentence(unknown, 1);
    assert!(said.contains("no list to look for"), "{said}");
    assert!(!said.contains("DAT Catalogues"), "{said}");
}

#[test]
fn an_unusable_list_is_named_with_what_is_wrong() {
    let broken = Unusable {
        platform: CDTV.into(),
        name: "Commodore - CDTV (TOSEC)".into(),
        what: "it is empty or cannot be read",
    };
    let mut state = RuleState::default();
    state.rows.push(row("/g/a.chd"));
    state
        .platforms
        .insert(PathBuf::from("/g/a.chd"), CDTV.into());
    let needs = needs_from(
        &tosec_only(),
        std::slice::from_ref(&broken),
        state.platforms.values(),
    );
    assert_eq!(needs.unusable.get(CDTV), Some(&vec![broken.clone()]));
    let said = unusable_sentence(CDTV, &broken);
    assert!(said.contains("Commodore - CDTV (TOSEC)"), "{said}");
    assert!(said.contains("empty or cannot be read"), "{said}");
    assert!(said.contains("Import it again"), "{said}");
}

/// Seen in the window: the check reads a CHD and compares it with the
/// installed lists of its system; a list that does not hold its kind of file
/// comes back as "format not represented". That game was checked, so it is
/// offered the system's Redump list and is not asked to be checked again.
#[test]
fn a_disc_the_installed_lists_do_not_list_in_its_form_is_offered_its_list() {
    use archivefs_core::dat::bulk_verify::GameVerdict;
    use archivefs_core::dat::library_verification::NOT_IN_CATALOGUE_FORMATS;
    let outcome = super::super::check_games::outcome_for(Some(&GameVerdict::NotChecked {
        reason: NOT_IN_CATALOGUE_FORMATS.into(),
    }));
    assert_eq!(outcome, Some(GameOutcome::KindNotListed));
    let mut state = RuleState::default();
    for path in ["/g/x.chd", "/g/y.chd"] {
        state.rows.push(row(path));
        state.platforms.insert(PathBuf::from(path), CDTV.into());
        state
            .check_games
            .set_outcome(path.into(), outcome.clone().unwrap());
    }
    let needs = read(&state, &tosec_only());
    state.no_catalogue_for = needs.none_for;
    state.needed_lists = needs.needed;
    let x = &state.rows[0];
    assert_eq!(state_of(&state, x), Some(CheckState::FormatNotSupported));
    assert!(has_box(&state, CDTV));
    assert_eq!(waiting_for_list(&state, CDTV).len(), 2);
    // Checked already: Mr Wizzy does not ask for a check that cannot help.
    assert!(
        super::super::check_games::unchecked_paths(
            &state.rows,
            &state.excluded,
            &state.check_games
        )
        .is_empty()
    );
    // Any other reason the engine gives stays "could not be checked".
    assert!(matches!(
        super::super::check_games::outcome_for(Some(&GameVerdict::NotChecked {
            reason: "the drive is away".into(),
        })),
        Some(GameOutcome::Waiting(_))
    ));
}

/// Seen in the window: nothing was installed for the system, the person
/// imported a list and came back. Its recheck is offered; no "still not
/// verified" box is shown for games that were never checked against it.
#[test]
fn after_a_list_arrives_only_its_recheck_is_offered() {
    let mut state = RuleState::default();
    for path in ["/g/a.chd", "/g/b.chd"] {
        state.rows.push(row(path));
        state.platforms.insert(PathBuf::from(path), CDTV.into());
    }
    let needs = read(&state, &ReferenceInventory::default());
    state.no_catalogue_for = needs.none_for;
    state.needed_lists = needs.needed;
    assert!(has_box(&state, CDTV));
    // A list of the system is there now, its publisher not yet proven.
    let imported = ReferenceInventory {
        platforms: [CDTV.to_lowercase()].into(),
        has_unattributed: true,
        ..ReferenceInventory::default()
    };
    let now = read(&state, &imported);
    take_new_needs(&mut state, now);
    assert!(state.lists_arrived.contains_key(CDTV));
    assert!(!has_box(&state, CDTV), "only the recheck is offered");
    assert_eq!(
        waiting_for_list(&state, CDTV).len(),
        2,
        "both are rechecked"
    );
}

/// Seen in the window: a disc read and compared with the system's TOSEC list,
/// which neither names it nor rules it out, comes back "no definitive content
/// identity". It was checked, and the system's Redump list is offered.
#[test]
fn a_disc_no_installed_list_names_with_certainty_is_offered_its_list() {
    use archivefs_core::dat::bulk_verify::GameVerdict;
    use archivefs_core::dat::library_verification::NO_DEFINITIVE_RESULT;
    let outcome = super::super::check_games::outcome_for(Some(&GameVerdict::NotChecked {
        reason: NO_DEFINITIVE_RESULT.into(),
    }))
    .unwrap();
    assert_eq!(outcome, GameOutcome::NotProvenByLists);
    let mut state = RuleState::default();
    state.rows.push(row("/g/b.chd"));
    state
        .platforms
        .insert(PathBuf::from("/g/b.chd"), CDTV.into());
    state.check_games.set_outcome("/g/b.chd".into(), outcome);
    let needs = read(&state, &tosec_only());
    state.no_catalogue_for = needs.none_for;
    state.needed_lists = needs.needed;
    assert_eq!(
        state_of(&state, &state.rows[0]),
        Some(CheckState::AbsentFromCatalogues)
    );
    assert!(has_box(&state, CDTV));
    assert!(
        super::super::check_games::unchecked_paths(
            &state.rows,
            &state.excluded,
            &state.check_games
        )
        .is_empty()
    );
}

/// A long list of three systems, every game checked and in no installed list.
fn long_page() -> RuleState {
    let mut state = RuleState::default();
    for n in 0..super::super::frame_memo::LONG_LIST + 100 {
        let path = PathBuf::from(format!("/g/{n}.bin"));
        state.rows.push(row(&path.to_string_lossy()));
        let system = [CDTV, NES, "Amiga"][n % 3];
        state.platforms.insert(path.clone(), system.into());
        state
            .check_games
            .set_outcome(path, GameOutcome::NotInCatalogue);
    }
    state
}

/// The page asks for every system, several times a frame: a look through all
/// games for each made every redraw of a large library take over a second.
#[test]
fn a_long_list_is_looked_through_once_for_all_its_systems() {
    let state = long_page();
    let before = state.worked_out();
    for _ in 0..20 {
        for system in [CDTV, NES, "Amiga", "No such system"] {
            let counted = waiting(&state, system);
            assert_eq!(counted.for_list, waiting_for_list(&state, system).len());
            assert_eq!(counted.unnamed > 0, system != "No such system");
        }
    }
    assert_eq!(state.worked_out(), before + 1, "one look for every system");
}

/// The same number of outcomes as before a check, but another one: the counts
/// follow.
#[test]
fn a_check_done_again_is_seen_although_the_number_of_outcomes_is_the_same() {
    let mut state = long_page();
    let before = waiting(&state, CDTV);
    let game = PathBuf::from("/g/0.bin");
    state.check_games.forget(std::slice::from_ref(&game));
    state
        .check_games
        .set_outcome(game, GameOutcome::KindNotListed);
    state.settles(before.without_known_list + 1, |state| {
        waiting(state, CDTV).without_known_list
    });
}

/// A finished list whose counts take long to work out: the page kept drawing
/// for ever, because the first count was old again before the last was done.
#[test]
fn a_finished_long_list_is_not_drawn_again_and_again() {
    use std::time::Duration;
    let mut state = long_page();
    let before = waiting(&state, CDTV);
    let secs = Duration::from_secs;
    state.answers_cost(secs(15), secs(40), secs(20));
    let looks = state.worked_out();
    assert_eq!(waiting(&state, CDTV), before);
    assert_eq!(state.worked_out(), looks);
    assert_eq!(state.drawn_again_in(), None, "nothing changed");

    // Something did change: drawn again when its turn comes, not ten times a
    // second until then.
    state.rows.push(row("/g/more.bin"));
    assert_eq!(waiting(&state, CDTV), before, "not its turn yet");
    let wait = state.drawn_again_in().expect("its turn will come");
    assert!(wait > secs(15) && wait <= secs(20), "{wait:?}");
}

/// While a preview adds rows, and when rows are made again, the counts of a
/// moment ago stand for a moment and then follow; how many games a rename
/// covers is never old.
#[test]
fn counts_wait_their_turn_and_what_a_rename_covers_does_not() {
    let mut state = long_page();
    let before = waiting(&state, CDTV);
    assert_eq!(state.ready_count(), 0);
    let context = eframe::egui::Context::default();
    state.draw_again_for_old_answers(&context);
    assert_eq!(state.counts_line(), Some(COUNTS_CURRENT));
    state.hold_old_answers(true);
    let (path, more) = (PathBuf::from("/g/more.bin"), row("/g/more.bin"));
    state.rows.push(more);
    state.platforms.insert(path, CDTV.into());
    let looks = state.worked_out();
    assert_eq!(waiting(&state, CDTV), before, "not its turn yet");
    assert_eq!(state.worked_out(), looks);
    state.draw_again_for_old_answers(&context);
    assert_eq!(state.counts_line(), Some(COUNTS_BEHIND), "the page says so");
    state.ready_count();
    assert_eq!(state.worked_out(), looks + 1, "counted at once");
    state.hold_old_answers(false);
    state.settles(before.unnamed + 1, |state| waiting(state, CDTV).unnamed);
    state.draw_again_for_old_answers(&context);
    waiting(&state, CDTV);
    state.draw_again_for_old_answers(&context);
    assert_eq!(state.counts_line(), Some(COUNTS_CURRENT));
    // Another list: nothing of the old one is shown for a moment.
    state.rows.pop();
    state.hold_old_answers(true);
    state.another_list();
    assert_eq!(waiting(&state, CDTV), before);
}
