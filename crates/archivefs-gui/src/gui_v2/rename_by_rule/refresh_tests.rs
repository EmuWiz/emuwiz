//! The list follows the saved checks: only the rows of games whose checks
//! changed are made again, in place, and nothing the person set is lost.
use super::check_games::{GameOutcome, unchecked_paths};
use super::refresh::settled_outcome;
use super::tests::{Fixture, fixture_with, state_for, wait};
use super::*;
use archivefs_core::dat::bulk_verify::GameVerdict;
use archivefs_core::dat::library_verification::{NO_DEFINITIVE_RESULT, NOT_IN_CATALOGUE_FORMATS};
use archivefs_core::dat::rom_organisation::name_sources::{
    CHECKED_NO_ANSWER, NAME_UNCHANGED, NO_VERIFIED_NAME, SAME_NAME_IN_LIST,
};

fn previewed(files: &[&str], set: impl FnOnce(&mut RuleState)) -> (Fixture, RuleState) {
    let files: Vec<_> = files.iter().map(|file| ("", *file)).collect();
    let (f, games) = fixture_with(&files, &[]);
    let mut state = state_for(&f);
    set(&mut state);
    state.start_preview(games);
    wait(&mut state);
    (f, state)
}

/// What a check on another page leaves behind for one game.
fn checked_elsewhere(f: &Fixture, path: &std::path::Path) {
    let mut db = archivefs_core::Database::open_existing(&f.database).unwrap();
    let id = db.find_archive_id_by_absolute_path(path).unwrap().unwrap();
    let note = (id, path.to_path_buf(), NO_DEFINITIVE_RESULT.to_string());
    db.record_dat_recheck_attempts("a-list", None, &[note])
        .unwrap();
}

fn settle(state: &mut RuleState) {
    for _ in 0..2400 {
        state.refresh_while_shown();
        state.poll();
        if !state.refresh.pending() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the refresh did not finish");
}

fn why(state: &RuleState, index: usize) -> &str {
    state.rows[index].preview.as_ref().err().map_or("", |w| w)
}

#[test]
fn a_check_on_another_page_changes_only_that_games_row() {
    let (f, mut state) = previewed(&["a.nes", "b.nes", "c.nes"], |state| {
        state.kind = RuleKind::Catalogue;
    });
    let paths: Vec<_> = state.rows.iter().map(|row| row.source.clone()).collect();
    assert!((0..3).all(|index| why(&state, index) == NO_VERIFIED_NAME));
    state.filter = RowFilter::Review;
    state.page = 1;
    state.excluded.insert(paths[2].clone());
    state.typing.insert(paths[0].clone(), "half typed".into());
    // Marked rows: a row that is made again loses the mark.
    for row in &mut state.rows {
        row.current = "as it was".into();
    }
    checked_elsewhere(&f, &paths[1]);
    state.saved_checks_changed();
    state.refresh_while_shown();
    assert!(!state.busy(), "nobody has to wait for it");
    assert_eq!(state.rows.len(), 3, "the list is never emptied");
    settle(&mut state);

    assert!(why(&state, 1).starts_with(CHECKED_NO_ANSWER));
    assert_eq!(state.rows[1].current, "b.nes");
    for index in [0, 2] {
        assert_eq!(state.rows[index].current, "as it was");
        assert_eq!(why(&state, index), NO_VERIFIED_NAME);
    }
    let now: Vec<_> = state.rows.iter().map(|row| row.source.clone()).collect();
    assert_eq!(now, paths, "the same order");
    assert!(state.filter == RowFilter::Review && state.page == 1);
    assert!(state.excluded.contains(&paths[2]));
    assert_eq!(state.typing[&paths[0]], "half typed");
    assert_eq!(state.message, None);
}

#[test]
fn nothing_changes_under_an_open_question() {
    let (f, mut state) = previewed(&["a.nes"], |state| state.kind = RuleKind::Catalogue);
    checked_elsewhere(&f, &state.rows[0].source.clone());
    state.saved_checks_changed();
    state.confirming = true;
    for _ in 0..20 {
        state.refresh_while_shown();
        state.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(why(&state, 0), NO_VERIFIED_NAME);
    state.confirming = false;
    settle(&mut state);
    assert!(why(&state, 0).starts_with(CHECKED_NO_ANSWER));
}

#[test]
fn a_row_made_again_keeps_its_number_and_never_takes_another_games_name() {
    let (_f, mut state) = previewed(&["a.nes", "b.nes", "c.nes"], |state| {
        state.kind = RuleKind::Template;
        state.template = "Part {n}".into();
    });
    let second = state.rows[1].source.clone();
    state.refresh_rows([second]);
    assert!(state.busy(), "the person waits for this one");
    wait(&mut state);
    let name = |state: &RuleState, index: usize| {
        let preview = state.rows[index].preview.as_ref().ok();
        preview.map(|preview| preview.new_file_name.clone())
    };
    assert_eq!(name(&state, 1).unwrap(), "Part 2.nes");

    let (_f, mut state) = previewed(&["a.nes", "b.nes"], |state| {
        state.kind = RuleKind::Template;
        state.template = "Same".into();
    });
    let second = state.rows[1].source.clone();
    state.refresh_rows([second]);
    wait(&mut state);
    assert_eq!(name(&state, 0).unwrap(), "Same.nes");
    assert!(why(&state, 1).starts_with(SAME_NAME_IN_LIST));
}

#[test]
fn a_rename_after_a_refresh_has_its_one_undo() {
    let (f, mut state) = previewed(&["a_X.nes", "b_X.nes"], |state| {
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
    });
    std::fs::write(f.root.join("nes/a_X.srm"), b"a save").unwrap();
    // The page must see the save that arrived after its first preview.
    let first = state.rows[0].source.clone();
    state.refresh_rows([first]);
    wait(&mut state);
    assert_eq!(state.ready_count(), 2);
    state.start_apply();
    wait(&mut state);
    let nes = f.root.join("nes");
    assert!(nes.join("a.nes").exists() && nes.join("b.nes").exists());
    assert_eq!(std::fs::read(nes.join("a.srm")).unwrap(), b"a save");
    state.start_undo();
    wait(&mut state);
    assert!(nes.join("a_X.nes").exists() && nes.join("b_X.nes").exists());
    assert_eq!(std::fs::read(nes.join("a_X.srm")).unwrap(), b"a save");
    assert!(!nes.join("a.nes").exists() && !nes.join("a.srm").exists());
}

#[test]
fn a_game_an_earlier_check_settled_is_not_offered_the_same_check() {
    let (f, mut state) = previewed(&["a.nes", "b.nes"], |state| {
        state.kind = RuleKind::Catalogue;
    });
    let paths: Vec<_> = state.rows.iter().map(|row| row.source.clone()).collect();
    let waiting =
        |state: &RuleState| unchecked_paths(&state.rows, &state.excluded, &state.check_games);
    assert_eq!(waiting(&state), paths);
    state.take_answers(vec![(paths[0].clone(), GameOutcome::NotInCatalogue)]);
    assert_eq!(waiting(&state), paths[1..]);
    // Its saved check changed since: what was said no longer holds.
    checked_elsewhere(&f, &paths[0]);
    state.saved_checks_changed();
    settle(&mut state);
    assert!(state.check_games.outcome_of(&paths[0]).is_none());
    // A whole new preview asks again too.
    state.take_answers(vec![(paths[1].clone(), GameOutcome::NotInCatalogue)]);
    let games = state.last_games.clone();
    state.start_preview(games);
    wait(&mut state);
    assert!(state.check_games.outcome_of(&paths[1]).is_none());
}

#[test]
fn a_catalogue_that_arrives_has_the_games_without_a_name_judged_again() {
    let (_f, mut state) = previewed(&["a.nes", "b.nes"], |state| {
        state.kind = RuleKind::Catalogue;
    });
    let paths: Vec<_> = state.rows.iter().map(|row| row.source.clone()).collect();
    state.take_answers(vec![(paths[0].clone(), GameOutcome::NotInCatalogue)]);
    // One game has its name already: nothing about it is asked again.
    state.rows[1].preview = Err(NAME_UNCHANGED.into());
    state.catalogues_changed();
    assert!(state.away_for_catalogues, "the lists are read again too");
    settle(&mut state);
    assert!(state.check_games.outcome_of(&paths[0]).is_none());
    assert_eq!(why(&state, 0), NO_VERIFIED_NAME);
    assert_eq!(why(&state, 1), NAME_UNCHANGED);
}

#[test]
fn an_answer_that_holds_is_never_called_could_not_be_checked() {
    let settled = |reason: &str| {
        settled_outcome(&GameVerdict::NotChecked {
            reason: reason.into(),
        })
    };
    assert_eq!(
        settled(NOT_IN_CATALOGUE_FORMATS),
        Some(GameOutcome::KindNotListed)
    );
    assert_eq!(
        settled("Not settled by any list"),
        Some(GameOutcome::NotProvenByLists)
    );
    assert_eq!(
        settled_outcome(&GameVerdict::NoMatchInInstalled),
        Some(GameOutcome::NotInCatalogue)
    );
}

/// Every button that starts a check ends in the same refreshed rows: the one
/// above the list, and "Check these games" / "Check again" for chosen games.
#[test]
fn a_check_started_by_either_button_refreshes_the_rows() {
    for chosen in [false, true] {
        let (f, mut state) = previewed(&["a.nes", "b.nes"], |state| {
            state.kind = RuleKind::Catalogue;
        });
        let paths: Vec<_> = state.rows.iter().map(|row| row.source.clone()).collect();
        checked_elsewhere(&f, &paths[1]);
        if chosen {
            state.check_these(paths);
        } else {
            state.start_check_games();
        }
        assert!(state.check_games.busy());
        assert!(state.working_words().starts_with("Checking the games"));
        wait(&mut state);
        assert!(why(&state, 1).starts_with(CHECKED_NO_ANSWER), "{chosen}");
    }
}

/// The first check of a system starts with nothing ready to rename. How far it
/// is and its Stop were shown only once a game was ready.
#[test]
fn a_running_check_shows_its_progress_and_stop_with_nothing_ready() {
    let (_f, mut state) = previewed(&["a.nes", "b.nes"], |state| {
        state.kind = RuleKind::Catalogue;
    });
    assert_eq!(state.ready_count(), 0);
    let ctx = eframe::egui::Context::default();
    let shown = |state: &mut RuleState, text: &str| {
        let (output, _) = super::tests::card_frame(&ctx, state, Vec::new());
        super::tests::all_text_rects(&output, text).len()
    };
    shown(&mut state, "Stop");
    assert_eq!(shown(&mut state, "Stop"), 0);
    let paths: Vec<_> = state.rows.iter().map(|row| row.source.clone()).collect();
    let scope = super::check_games::scope_key(&state.rows);
    let (_running, told) = state.check_games.start_held(paths, scope);
    told.note(&archivefs_core::dat::reaudit::ReauditProgress::SetStarted {
        source_id: "set".into(),
        platform: "NES".into(),
        games: 1,
        done: 0,
        planned: 2,
    });
    assert_eq!(shown(&mut state, "Stop"), 1);
    assert_eq!(shown(&mut state, "Checking N"), 1);
}

/// The names a check has found are shown while it goes on: not only after the
/// last game, and not after the discs are put in order.
#[test]
fn rows_change_while_the_check_still_runs() {
    use archivefs_core::dat::reaudit::ReauditProgress as P;
    let (f, mut state) = previewed(&["a.nes", "b.nes"], |state| {
        state.kind = RuleKind::Catalogue;
    });
    let paths: Vec<_> = state.rows.iter().map(|row| row.source.clone()).collect();
    let scope = super::check_games::scope_key(&state.rows);
    let (_running, told) = state.check_games.start_held(paths.clone(), scope);
    checked_elsewhere(&f, &paths[0]);
    let saved = P::SetSaved {
        verified: 0,
        no_match: 0,
        ambiguous: 0,
        not_checked: 1,
    };
    let started = |done| P::SetStarted {
        source_id: "set".into(),
        platform: "NES".into(),
        games: 1,
        done,
        planned: 2,
    };
    told.note(&started(0));
    told.note(&saved);
    assert!(!state.check_games.finishing(), "one game is still to come");
    state.poll();
    settle(&mut state);
    assert!(why(&state, 0).starts_with(CHECKED_NO_ANSWER));
    assert_eq!(why(&state, 1), NO_VERIFIED_NAME);
    assert!(state.busy() && state.check_games.busy());

    told.note(&started(1));
    told.note(&saved);
    assert!(state.check_games.finishing());
    assert!(state.working_words().contains("discs"));
}

/// An extra copy is not a decision: it is not a review case, and the page
/// counts it apart.
#[test]
fn an_extra_copy_is_not_a_review_case() {
    use archivefs_core::dat::rom_organisation::game_rename::RefusalKind;
    let (_f, mut state) = previewed(&["a.nes", "b.nes"], |state| {
        state.kind = RuleKind::Catalogue;
    });
    let review = |state: &RuleState| super::view::count_for_tests(state, RowFilter::Review);
    // Unchecked games are not review (they wait for identification).
    assert_eq!(review(&state), 0);
    for row in &mut state.rows {
        row.refusal = Some(RefusalKind::Conflict(
            archivefs_core::dat::rom_organisation::model::ConflictKind::DestinationExists,
        ));
    }
    assert_eq!(review(&state), 2);
    state.rows[0].refusal = Some(RefusalKind::ExtraCopy);
    assert_eq!(review(&state), 1);
    assert!(super::is_extra_copy(&state.rows[0]));
    assert!(!super::is_extra_copy(&state.rows[1]));
}
