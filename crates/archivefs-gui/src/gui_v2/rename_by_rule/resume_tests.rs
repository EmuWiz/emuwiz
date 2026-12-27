//! Finishing a rename that stopped: Resume, Skip and Continue, Retry Failed
//! and the one Undo afterwards, on synthetic games in a scratch folder.
use super::resume::{Choice, offer_words};
use super::tests::{Fixture, fixture_with, state_for, tree, wait};
use super::*;
use archivefs_core::dat::rename_apply::{gate_pause, list_journals};
use archivefs_core::dat::rom_organisation::bulk_request::{self, OpenRequest};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

fn journal(f: &Fixture) -> PathBuf {
    f.temp.path().join("journal")
}

fn open(f: &Fixture) -> Vec<OpenRequest> {
    let (journals, problems) = list_journals(&journal(f));
    assert!(problems.is_empty(), "{problems:?}");
    bulk_request::open_requests(&journal(f), &journals)
}

/// Five games in parts of two: plain ones, two with a save beside them, and a
/// disc set whose sheets name its files.
fn library() -> (Fixture, Vec<RuleGame>) {
    let (f, games) = fixture_with(
        &[
            ("", "a_X.nes"),
            ("", "b_X.nes"),
            ("", "c_X.nes"),
            ("", "d_X.nes"),
            ("", "e_X.nes"),
        ],
        &[],
    );
    for name in ["b", "d"] {
        std::fs::write(
            f.root.join("nes").join(format!("{name}_X.srm")),
            format!("save of {name}"),
        )
        .unwrap();
    }
    (f, games)
}

fn previewed(f: &Fixture, games: &[RuleGame]) -> RuleState {
    let mut state = state_for(f);
    state.kind = RuleKind::FindReplace;
    state.find = "_X".into();
    state.apply_chunk = 2;
    state.start_preview(games.to_vec());
    wait(&mut state);
    assert_eq!(state.ready_count(), games.len());
    state
}

/// Runs the rename on this thread and ends it, as a crash or a power cut
/// would, just before its `at`th journal write. `false` when it finished.
fn crash_at(f: &Fixture, games: &[RuleGame], at: usize) -> bool {
    let state = previewed(f, games);
    let db = archivefs_core::Database::open_existing(&f.database).unwrap();
    crashing(at, || {
        apply_steps(
            &db,
            &state.rows,
            false,
            2,
            &journal(f),
            &Default::default(),
            &PreviewControl::default(),
            &std::sync::OnceLock::new(),
        );
    })
}

fn crashing(at: usize, work: impl FnOnce()) -> bool {
    let mut writes = 0;
    gate_pause::hooks::BEFORE_CHECKPOINT.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            writes += 1;
            assert!(writes != at, "the crash this test asks for");
        }))
    });
    let result = catch_unwind(AssertUnwindSafe(work));
    gate_pause::hooks::BEFORE_CHECKPOINT.with(|hook| *hook.borrow_mut() = None);
    result.is_err()
}

fn take_up(f: &Fixture, id: &str, choice: Choice) -> RuleState {
    let mut state = state_for(f);
    state.apply_chunk = 2;
    state.start_resume(id, choice);
    wait(&mut state);
    state
}

fn assert_all_renamed(
    f: &Fixture,
    before: &std::collections::BTreeMap<PathBuf, Vec<u8>>,
    at: &str,
) {
    let after = tree(&f.root);
    let wanted: std::collections::BTreeMap<PathBuf, Vec<u8>> = before
        .iter()
        .map(|(path, bytes)| {
            (
                PathBuf::from(path.to_string_lossy().replace("_X", "")),
                bytes.clone(),
            )
        })
        .collect();
    assert_eq!(after, wanted, "{at}");
}

/// Undo of the whole rename from its newest journal, as History does it.
fn undo_everything(f: &Fixture) {
    let (mut journals, _) = list_journals(&journal(f));
    journals.sort_by_key(|t| t.applied_count());
    let id = journals.last().unwrap().transaction_id.clone();
    archivefs_core::dat::rom_organisation::game_rename::undo_rename_group(
        &journal(f),
        &id,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
}

/// The rename is cut short before every one of its journal writes in turn.
/// Each time Resume finishes it, every save stays with its game, nothing is
/// left on offer, and one Undo restores every name and byte.
#[test]
fn a_rename_cut_short_anywhere_is_finished_by_resume_and_one_undo_restores_it() {
    let mut cuts = 0;
    for at in 1..200 {
        let (f, games) = library();
        let before = tree(&f.root);
        if !crash_at(&f, &games, at) {
            assert!(open(&f).is_empty(), "a finished rename offers nothing");
            break;
        }
        cuts += 1;
        let offers = open(&f);
        assert_eq!(offers.len(), 1, "cut {at}: {offers:?}");
        assert_eq!(offers[0].total, 5, "cut {at}: the whole request is known");
        let state = take_up(&f, &offers[0].id, Choice::Resume);
        assert_all_renamed(&f, &before, &format!("cut {at}: {:?}", state.message));
        if state.last_rename_words.contains("before it stopped") {
            assert!(
                state.last_rename_words.starts_with("5 games ("),
                "cut {at}: Undo is described with every game it covers: {}",
                state.last_rename_words
            );
        }
        assert!(open(&f).is_empty(), "cut {at}: nothing left to finish");
        undo_everything(&f);
        assert_eq!(tree(&f.root), before, "cut {at}: one Undo restores all");
        assert!(
            open(&f).is_empty(),
            "cut {at}: an undone rename is not offered"
        );
    }
    assert!(cuts > 5, "the rename was cut short {cuts} times");
}

/// Resume itself is cut short, before each of its journal writes in turn, and
/// pressed again: the outcome is the same.
#[test]
fn a_resume_cut_short_anywhere_is_finished_by_the_next_one() {
    let mut cuts = 0;
    for at in 1..200 {
        let (f, games) = library();
        let before = tree(&f.root);
        assert!(crash_at(&f, &games, 6));
        let id = open(&f)[0].id.clone();
        let db = archivefs_core::Database::open_existing(&f.database).unwrap();
        let crashed = crashing(at, || {
            let (found, _keep) = std::sync::mpsc::channel();
            resume::take_up(
                &db,
                &journal(&f),
                &id,
                Choice::Resume,
                2,
                &Default::default(),
                &PreviewControl::default(),
                &std::sync::OnceLock::new(),
                &found,
            );
        });
        drop(db);
        if !crashed {
            assert_all_renamed(&f, &before, "not cut");
            break;
        }
        cuts += 1;
        let offers = open(&f);
        assert_eq!(offers.len(), 1, "cut {at}: {offers:?}");
        assert_eq!(offers[0].id, id, "cut {at}: the same rename");
        take_up(&f, &id, Choice::Resume);
        assert_all_renamed(&f, &before, &format!("cut {at}"));
        undo_everything(&f);
        assert_eq!(tree(&f.root), before, "cut {at}");
    }
    assert!(cuts > 3, "Resume was cut short {cuts} times");
}

/// A game that was renamed and finished before the stop is not moved again.
#[test]
fn resume_leaves_the_finished_games_where_they_are() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, 7));
    let (journals, _) = list_journals(&journal(&f));
    let finished: Vec<(String, Vec<_>)> = journals
        .iter()
        .filter(|t| t.state == archivefs_core::dat::rename_apply::TransactionState::Applied)
        .map(|t| {
            (
                t.transaction_id.clone(),
                t.entries.iter().map(|e| e.applied_at_unix).collect(),
            )
        })
        .collect();
    assert!(!finished.is_empty(), "a part had finished");
    take_up(&f, &open(&f)[0].id, Choice::Resume);
    let (after, _) = list_journals(&journal(&f));
    for (id, times) in finished {
        let part = after.iter().find(|t| t.transaction_id == id).unwrap();
        let now: Vec<_> = part.entries.iter().map(|e| e.applied_at_unix).collect();
        assert_eq!(now, times);
    }
}

/// A name that something else took is never overwritten: Resume renames
/// nothing and names the game, Skip and Continue finishes the others, and
/// Retry Failed renames it once the name is free. One Undo covers all of it.
#[test]
fn a_taken_name_is_skipped_and_retried_and_never_overwritten() {
    let (f, games) = library();
    let before = tree(&f.root);
    assert!(crash_at(&f, &games, 6));
    let nes = f.root.join("nes");
    let stranger = nes.join("e.nes");
    std::fs::write(&stranger, b"someone else's file").unwrap();

    let id = open(&f)[0].id.clone();
    let state = take_up(&f, &id, Choice::Resume);
    let (asked, problems) = state.resume.asks.clone().expect("the card asks");
    assert_eq!(asked, id);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].game.ends_with("e_X.nes"), "{problems:?}");
    assert!(nes.join("d_X.nes").exists(), "nothing more was renamed yet");

    take_up(&f, &id, Choice::SkipAndContinue);
    for name in ["a", "b", "c", "d"] {
        assert!(nes.join(format!("{name}.nes")).exists(), "{name}");
    }
    assert!(nes.join("e_X.nes").exists());
    assert_eq!(std::fs::read(&stranger).unwrap(), b"someone else's file");
    let offers = open(&f);
    assert_eq!((offers[0].left, offers[0].left_out.len()), (0, 1));
    assert!(offer_words(&offers[0]).contains("Retry Failed"));

    // Still taken: left out again, nothing lost.
    take_up(&f, &id, Choice::RetryFailed);
    assert!(nes.join("e_X.nes").exists());
    assert_eq!(std::fs::read(&stranger).unwrap(), b"someone else's file");
    assert_eq!(open(&f)[0].left_out.len(), 1);

    std::fs::remove_file(&stranger).unwrap();
    take_up(&f, &id, Choice::RetryFailed);
    assert_all_renamed(&f, &before, "retried");
    assert!(open(&f).is_empty());
    undo_everything(&f);
    assert_eq!(tree(&f.root), before);
}

/// A file that is not the one approved any more keeps its name.
#[test]
fn a_game_changed_since_its_approval_is_not_renamed() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, 6));
    std::fs::write(&games[4].path, b"NES\x1a another file altogether").unwrap();
    let id = open(&f)[0].id.clone();
    let state = take_up(&f, &id, Choice::Resume);
    let (_, problems) = state.resume.asks.clone().unwrap();
    assert!(problems[0].why.contains("changed since"), "{problems:?}");
    take_up(&f, &id, Choice::SkipAndContinue);
    assert!(games[4].path.exists());
}

/// Undo of an unfinished rename takes it off offer; so does leaving it as it
/// is, which settles the stopped part so its games can be renamed again.
#[test]
fn an_undone_or_left_rename_is_not_offered_again() {
    let (f, games) = library();
    let before = tree(&f.root);
    assert!(crash_at(&f, &games, 6));
    undo_everything(&f);
    assert_eq!(tree(&f.root), before);
    assert!(open(&f).is_empty());

    let (f, games) = library();
    let before = tree(&f.root);
    assert!(crash_at(&f, &games, 6));
    let id = open(&f)[0].id.clone();
    take_up(&f, &id, Choice::LeaveAsItIs);
    assert!(open(&f).is_empty());
    let waiting: Vec<RuleGame> = games.into_iter().filter(|g| g.path.exists()).collect();
    assert!(!waiting.is_empty());
    let mut state = previewed(&f, &waiting);
    state.start_apply();
    wait(&mut state);
    assert_all_renamed(&f, &before, "renamed anew");
}

/// A rename left by an EmuWiz that kept no request is finished as far as its
/// journals name its games, and says how many it cannot name.
#[test]
fn a_rename_without_a_request_is_finished_as_far_as_it_is_recorded() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, 4));
    std::fs::remove_dir_all(bulk_request::request_folder(&journal(&f))).unwrap();
    let offers = open(&f);
    assert_eq!(offers.len(), 1, "{offers:?}");
    assert_eq!(offers[0].unknown_games, 3);
    assert!(offer_words(&offers[0]).contains("3 games of it cannot be named"));
    take_up(&f, &offers[0].id, Choice::Resume);
    let nes = f.root.join("nes");
    assert!(nes.join("a.nes").exists() && nes.join("b.srm").exists());
    assert!(
        nes.join("c_X.nes").exists(),
        "never recorded, never touched"
    );
}

/// A disc set cut short anywhere is finished whole: its discs, its sheets'
/// names and their text.
#[test]
fn a_disc_set_cut_short_anywhere_is_finished_whole() {
    let sheet = "FILE \"Quest_X.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
    let set = || {
        let (f, games) = fixture_with(
            &[("", "Quest_X.cue"), ("", "a_X.nes")],
            &[("Quest_X.cue", sheet)],
        );
        std::fs::write(f.root.join("nes/Quest_X.bin"), vec![7u8; 2352]).unwrap();
        (f, games)
    };
    let mut cuts = 0;
    for at in 1..200 {
        let (f, games) = set();
        let before = tree(&f.root);
        if !crash_at(&f, &games, at) {
            break;
        }
        cuts += 1;
        let offers = open(&f);
        assert_eq!(offers.len(), 1, "cut {at}");
        let state = take_up(&f, &offers[0].id, Choice::Resume);
        let nes = f.root.join("nes");
        assert_eq!(
            std::fs::read_to_string(nes.join("Quest.cue"))
                .unwrap_or_else(|e| panic!("cut {at}: {e}: {:?}", state.message)),
            sheet.replace("_X", ""),
            "cut {at}"
        );
        assert!(nes.join("Quest.bin").exists() && nes.join("a.nes").exists());
        undo_everything(&f);
        assert_eq!(tree(&f.root), before, "cut {at}");
    }
    assert!(cuts > 2, "cut short {cuts} times");
}

/// The card itself, drawn: a stopped rename offers Resume beside Undo, a game
/// in the way adds Skip and Continue, and a left-out game adds Retry Failed.
#[test]
fn the_card_offers_each_button_when_it_applies() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, 6));
    let nes = f.root.join("nes");
    std::fs::write(nes.join("e.nes"), b"someone else's file").unwrap();
    let context = egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    let read = |app: &mut super::super::App| {
        let (journals, _) = list_journals(&journal(&f));
        app.interrupted_renames =
            super::super::organise::interrupted_renames(&journal(&f), &journals);
    };
    let texts = |app: &mut super::super::App| {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 900.0),
            )),
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                app.interrupted_rename_card(ui, false);
            });
        });
        let mut found = Vec::new();
        fn walk(shape: &egui::Shape, found: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(text) => found.push(text.galley.text().to_string()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, found)),
                _ => {}
            }
        }
        output
            .shapes
            .iter()
            .for_each(|s| walk(&s.shape, &mut found));
        found
    };
    let has = |texts: &[String], label: &str| texts.iter().any(|t| t == label);

    read(&mut app);
    let shown = texts(&mut app);
    assert!(has(&shown, "Resume") && has(&shown, "Undo it"), "{shown:?}");
    assert!(!has(&shown, "Skip and Continue") && !has(&shown, "Retry Failed"));
    assert!(
        !shown.iter().any(|t| t.contains("until you press Undo")),
        "Undo is not called the only way: {shown:?}"
    );

    let id = app.interrupted_renames[0].open.as_ref().unwrap().id.clone();
    app.rename_rule = take_up(&f, &id, Choice::Resume);
    read(&mut app);
    let shown = texts(&mut app);
    assert!(has(&shown, "Skip and Continue"), "{shown:?}");
    assert!(shown.iter().any(|t| t.contains("e_X.nes: ")), "{shown:?}");

    app.rename_rule = take_up(&f, &id, Choice::SkipAndContinue);
    read(&mut app);
    let shown = texts(&mut app);
    assert!(
        has(&shown, "Retry Failed") && has(&shown, "Undo it"),
        "{shown:?}"
    );
    assert!(!has(&shown, "Resume"), "{shown:?}");
}
