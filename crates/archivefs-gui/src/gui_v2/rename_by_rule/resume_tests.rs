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
    previewed_in(state_for(f), games)
}

fn previewed_in(mut state: RuleState, games: &[RuleGame]) -> RuleState {
    state.kind = RuleKind::FindReplace;
    state.find = "_X".into();
    state.apply_chunk = 2;
    state.start_preview(games.to_vec());
    wait(&mut state);
    assert_eq!(state.ready_count(), games.len());
    state
}

/// Where a test ends the rename, as a crash or a power cut would.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    /// Just before its n-th journal write.
    Write(usize),
    /// Just before its n-th step of any kind: a journal write, one file
    /// moving (forward or back) or one sheet being rewritten.
    Step(usize),
}

/// Runs the rename on this thread and ends it at `cut`. `false` when it
/// finished before.
fn crash_at(f: &Fixture, games: &[RuleGame], cut: Cut) -> bool {
    let state = previewed(f, games);
    crash_previewed(f, &state, cut)
}

fn crash_previewed(f: &Fixture, state: &RuleState, cut: Cut) -> bool {
    let db = archivefs_core::Database::open_existing(&f.database).unwrap();
    crashing(cut, || {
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

fn crashing(cut: Cut, work: impl FnOnce()) -> bool {
    let steps = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = |counts: bool| -> Option<Box<dyn FnMut()>> {
        let steps = steps.clone();
        let (Cut::Write(at) | Cut::Step(at)) = cut;
        counts.then(|| {
            Box::new(move || {
                steps.set(steps.get() + 1);
                if steps.get() == at {
                    // Silent, so a real failure's message is the one seen.
                    std::panic::resume_unwind(Box::new("the crash this test asks for"));
                }
            }) as Box<dyn FnMut()>
        })
    };
    use gate_pause::hooks::{BEFORE_CHECKPOINT, BEFORE_FILE_CHANGE};
    BEFORE_CHECKPOINT.with(|hook| *hook.borrow_mut() = counter(true));
    BEFORE_FILE_CHANGE.with(|hook| *hook.borrow_mut() = counter(matches!(cut, Cut::Step(_))));
    let result = catch_unwind(AssertUnwindSafe(work));
    BEFORE_CHECKPOINT.with(|hook| *hook.borrow_mut() = None);
    BEFORE_FILE_CHANGE.with(|hook| *hook.borrow_mut() = None);
    result.is_err()
}

/// What some pages do when they are opened after a start: every journal that
/// can be undone is settled from the disk on its own.
fn pages_settle_the_journals(f: &Fixture) {
    for mut part in list_journals(&journal(f)).0 {
        let _ = archivefs_core::dat::rename_apply::reconcile_recovery(&mut part, &journal(f));
    }
}

fn take_up(f: &Fixture, id: &str, choice: Choice) -> RuleState {
    for _ in 0..600 {
        let mut state = state_for(f);
        state.apply_chunk = 2;
        state.start_resume(id, choice);
        wait(&mut state);
        if !another_test_runs_retroarch(state.message.as_deref().unwrap_or_default()) {
            return state;
        }
    }
    panic!("RetroArch never closed");
}

/// Tests elsewhere start a program called `retroarch`. While one runs, saves
/// are rightly not moved: that is pressed again later, as a person would.
fn another_test_runs_retroarch(said: &str) -> bool {
    let runs = said.contains("RetroArch is running");
    if runs {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    runs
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
    for _ in 0..600 {
        let (mut journals, _) = list_journals(&journal(f));
        journals.sort_by_key(|t| t.applied_count());
        let id = journals.last().unwrap().transaction_id.clone();
        match archivefs_core::dat::rom_organisation::game_rename::undo_rename_group(
            &journal(f),
            &id,
            &std::sync::atomic::AtomicBool::new(false),
        ) {
            Err(why) if another_test_runs_retroarch(&why) => {}
            done => {
                done.unwrap();
                return;
            }
        }
    }
    panic!("RetroArch never closed");
}

/// Cuts the rename of `library` at every step in turn. Each time Resume
/// finishes it, every save and disc stays with its game, nothing is left on
/// offer, and one Undo restores every name and byte. `opened`: other pages
/// settled the journals before Resume was pressed.
fn cut_everywhere(library: impl Fn() -> (Fixture, Vec<RuleGame>, bool), opened: bool) {
    let mut finished = false;
    let mut cuts = 0;
    for at in 1..400 {
        let (f, games, with_folder) = library();
        let before = tree(&f.root);
        let mut state = state_for(&f);
        state.with_folder = with_folder;
        let state = previewed_in(state, &games);
        let wanted = wanted_tree(&before, &state, &f);
        if !crash_previewed(&f, &state, Cut::Step(at)) {
            assert!(open(&f).is_empty(), "a finished rename offers nothing");
            assert_eq!(tree(&f.root), wanted);
            finished = true;
            break;
        }
        cuts += 1;
        if opened {
            pages_settle_the_journals(&f);
        }
        let offers = open(&f);
        if offers.is_empty() {
            // Only when everything was done but the last word of the record.
            assert_eq!(tree(&f.root), wanted, "cut {at}: nothing on offer");
        } else {
            assert_eq!(offers.len(), 1, "cut {at}: {offers:?}");
            assert_eq!(offers[0].total, games.len(), "cut {at}");
            let state = take_up(&f, &offers[0].id, Choice::Resume);
            assert_eq!(tree(&f.root), wanted, "cut {at}: {:?}", state.message);
            assert_eq!(
                folders(&f.root),
                folders_of(&wanted),
                "cut {at}: no empty folder"
            );
            assert!(open(&f).is_empty(), "cut {at}: nothing left to finish");
        }
        undo_everything(&f);
        assert_eq!(tree(&f.root), before, "cut {at}: one Undo restores all");
        assert!(
            open(&f).is_empty(),
            "cut {at}: an undone rename is not offered"
        );
    }
    assert!(finished && cuts > 8, "cut short {cuts} times");
}

type Tree = std::collections::BTreeMap<PathBuf, Vec<u8>>;

/// The library as the finished rename leaves it, from the approved previews.
fn wanted_tree(before: &Tree, state: &RuleState, f: &Fixture) -> Tree {
    let inside = |path: &std::path::Path| path.strip_prefix(&f.root).unwrap().to_path_buf();
    let mut names = std::collections::BTreeMap::new();
    for row in &state.rows {
        let preview = row.preview.as_ref().unwrap();
        names.insert(inside(&preview.source), inside(&preview.destination));
        for save in &preview.saves {
            names.insert(inside(&save.source), inside(&save.destination));
        }
        for (old, new) in preview.disc_set.iter().flat_map(|set| &set.members) {
            names.insert(inside(old), inside(new));
        }
    }
    before
        .iter()
        .map(|(path, bytes)| {
            let bytes = if path.extension().is_some_and(|e| e == "cue") {
                String::from_utf8_lossy(bytes)
                    .replace("_X", "")
                    .into_bytes()
            } else {
                bytes.clone()
            };
            (names.get(path).unwrap_or(path).clone(), bytes)
        })
        .collect()
}

fn folders_of(tree: &Tree) -> std::collections::BTreeSet<PathBuf> {
    tree.keys()
        .flat_map(|path| path.ancestors().skip(1))
        .filter(|path| !path.as_os_str().is_empty())
        .map(PathBuf::from)
        .collect()
}

fn folders(root: &std::path::Path) -> std::collections::BTreeSet<PathBuf> {
    let mut found = std::collections::BTreeSet::new();
    let mut waiting = vec![root.to_path_buf()];
    while let Some(folder) = waiting.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.insert(path.strip_prefix(root).unwrap().to_path_buf());
                waiting.push(path);
            }
        }
    }
    found
}

fn plain() -> (Fixture, Vec<RuleGame>, bool) {
    let (f, games) = library();
    (f, games, false)
}

const SHEET: &str = "FILE \"Quest_X.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";

fn with_disc_set() -> (Fixture, Vec<RuleGame>, bool) {
    let (f, games) = fixture_with(
        &[("", "Quest_X.cue"), ("", "a_X.nes")],
        &[("Quest_X.cue", SHEET)],
    );
    std::fs::write(f.root.join("nes/Quest_X.bin"), vec![7u8; 2352]).unwrap();
    (f, games, false)
}

fn in_folders() -> (Fixture, Vec<RuleGame>, bool) {
    let (f, games) = fixture_with(
        &[("a_X", "a_X.nes"), ("b_X", "b_X.nes"), ("c_X", "c_X.nes")],
        &[],
    );
    (f, games, true)
}

#[test]
fn games_with_saves_cut_short_at_any_step_are_finished_and_undone_whole() {
    cut_everywhere(plain, false);
}

#[test]
fn games_with_saves_are_finished_whole_after_other_pages_settled_them() {
    cut_everywhere(plain, true);
}

#[test]
fn a_disc_set_cut_short_at_any_step_is_finished_and_undone_whole() {
    cut_everywhere(with_disc_set, false);
}

#[test]
fn a_disc_set_is_finished_whole_after_other_pages_settled_it() {
    cut_everywhere(with_disc_set, true);
}

#[test]
fn games_renamed_with_their_folders_are_finished_and_undone_whole() {
    cut_everywhere(in_folders, false);
}

#[test]
fn games_renamed_with_their_folders_are_finished_after_other_pages_settled_them() {
    cut_everywhere(in_folders, true);
}

/// Resume itself is cut short, before each of its journal writes in turn, and
/// pressed again: the outcome is the same.
#[test]
fn a_resume_cut_short_anywhere_is_finished_by_the_next_one() {
    let mut finished = false;
    let mut cuts = 0;
    for at in 1..400 {
        let (f, games) = library();
        let before = tree(&f.root);
        // The second part stopped between a game and its save.
        assert!(crash_at(&f, &games, Cut::Step(14)));
        let at_stop = tree(&f.root);
        for file in ["nes/d.nes", "nes/d_X.srm"] {
            assert!(
                at_stop.contains_key(std::path::Path::new(file)),
                "{file}: {at_stop:?}"
            );
        }
        let id = open(&f)[0].id.clone();
        let db = archivefs_core::Database::open_existing(&f.database).unwrap();
        let crashed = crashing(Cut::Step(at), || {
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
            finished = true;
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
    assert!(finished, "every step of Resume was cut once");
    assert!(cuts > 3, "Resume was cut short {cuts} times");
}

/// A game that was renamed and finished before the stop is not moved again.
#[test]
fn resume_leaves_the_finished_games_where_they_are() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, Cut::Write(7)));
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
    let state = take_up(&f, &open(&f)[0].id, Choice::Resume);
    // Its one Undo is offered whatever system is open.
    assert!(state.last_rename_systems.is_empty() && state.last_rename_shown());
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
    assert!(crash_at(&f, &games, Cut::Write(6)));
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
    assert!(crash_at(&f, &games, Cut::Write(6)));
    std::fs::write(&games[4].path, b"NES\x1a another file altogether").unwrap();
    let id = open(&f)[0].id.clone();
    let state = take_up(&f, &id, Choice::Resume);
    let (_, problems) = state.resume.asks.clone().unwrap();
    assert!(problems[0].why.contains("changed since"), "{problems:?}");
    take_up(&f, &id, Choice::SkipAndContinue);
    assert!(games[4].path.exists());
}

/// A record that does not say which file was approved proves nothing about the
/// file there now: it keeps its name.
#[test]
fn a_game_without_a_recorded_identity_is_not_renamed() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, Cut::Write(6)));
    let id = open(&f)[0].id.clone();
    let record = bulk_request::request_folder(&journal(&f)).join(format!("{id}.json"));
    let mut request: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    let game = &mut request["games"][4];
    assert!(game["source"].as_str().unwrap().ends_with("e_X.nes"));
    assert!(!game["identity"].is_null());
    game["identity"] = serde_json::Value::Null;
    std::fs::write(&record, request.to_string()).unwrap();

    let state = take_up(&f, &id, Choice::Resume);
    let (_, problems) = state.resume.asks.clone().expect("the card asks");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].why.contains("no record of which"),
        "{problems:?}"
    );
    take_up(&f, &id, Choice::SkipAndContinue);
    assert!(games[4].path.exists());
    assert!(f.root.join("nes/d.nes").exists(), "the others go on");
}

/// A game the person gave its new name by hand is not renamed again, and no
/// sentence says that Undo covers it: Undo leaves it as it is.
#[test]
fn a_game_named_by_hand_is_not_counted_among_those_undo_covers() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, Cut::Write(6)));
    let by_hand = f.root.join("nes/e.nes");
    std::fs::rename(&games[4].path, &by_hand).unwrap();
    let mut offer = open(&f)[0].clone();
    assert!(offer_words(&offer).contains("One Undo still covers them all"));
    offer.named_otherwise = 1;
    let words = offer_words(&offer);
    assert!(!words.contains("covers them all"), "{words}");
    assert!(words.contains("Undo leaves it alone"), "{words}");

    let state = take_up(&f, &offer.id, Choice::Resume);
    let said = state.message.clone().unwrap_or_default();
    assert!(said.contains("Undo leaves it alone"), "{said}");
    assert!(
        state.last_rename_words.starts_with("4 games"),
        "{}",
        state.last_rename_words
    );
    undo_everything(&f);
    assert!(by_hand.exists());
    for name in ["a", "b", "c", "d"] {
        assert!(f.root.join(format!("nes/{name}_X.nes")).exists(), "{name}");
    }
}

/// Undo of an unfinished rename takes it off offer; so does leaving it as it
/// is, which settles the stopped part so its games can be renamed again.
#[test]
fn an_undone_or_left_rename_is_not_offered_again() {
    let (f, games) = library();
    let before = tree(&f.root);
    assert!(crash_at(&f, &games, Cut::Write(6)));
    undo_everything(&f);
    assert_eq!(tree(&f.root), before);
    assert!(open(&f).is_empty());

    let (f, games) = library();
    let before = tree(&f.root);
    assert!(crash_at(&f, &games, Cut::Write(6)));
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
    assert!(crash_at(&f, &games, Cut::Write(4)));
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

/// The card itself, drawn: a stopped rename offers Resume beside Undo, a game
/// in the way adds Skip and Continue, and a left-out game adds Retry Failed.
#[test]
fn the_card_offers_each_button_when_it_applies() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, Cut::Write(6)));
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
    assert!(
        shown.iter().any(|t| t.contains(" finished and ")),
        "{shown:?}"
    );
    assert!(
        !shown
            .iter()
            .any(|t| t.contains("not reached") || t.contains("the new name")),
        "one count, of the whole rename: {shown:?}"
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

fn moved_count(f: &Fixture) -> usize {
    tree(&f.root)
        .keys()
        .filter(|path| !path.to_string_lossy().contains("_X"))
        .count()
}

/// An Undo that puts nothing back (a renamed game was changed since, so it
/// refuses) leaves Resume on offer.
#[test]
fn an_undo_that_puts_nothing_back_keeps_resume() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, Cut::Step(12)));
    let id = open(&f)[0].id.clone();
    let renamed = moved_count(&f);
    for path in tree(&f.root).keys() {
        if !path.to_string_lossy().contains("_X") {
            std::fs::write(f.root.join(path), b"changed by something else").unwrap();
        }
    }
    let (journals, _) = list_journals(&journal(&f));
    let refused = archivefs_core::dat::rom_organisation::game_rename::undo_rename_group(
        &journal(&f),
        &journals[0].transaction_id,
        &std::sync::atomic::AtomicBool::new(false),
    );
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(moved_count(&f), renamed, "nothing went back");
    assert_eq!(open(&f).first().map(|o| o.id.clone()), Some(id));
}

/// Another file takes a game's new name just before that game moves: the
/// engine refuses it. Skip and Continue goes on without it; nothing is
/// overwritten, and there is no dead end.
#[test]
fn a_name_taken_at_the_last_moment_can_be_skipped() {
    let (f, games) = library();
    let state = previewed(&f, &games);
    let taken = f.root.join("nes/a.nes");
    let mut first = true;
    let path = taken.clone();
    gate_pause::hooks::BEFORE_FILE_CHANGE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            if std::mem::take(&mut first) {
                std::fs::write(&path, b"someone else's file").unwrap();
            }
        }))
    });
    let db = archivefs_core::Database::open_existing(&f.database).unwrap();
    apply_steps(
        &db,
        &state.rows,
        false,
        2,
        &journal(&f),
        &Default::default(),
        &PreviewControl::default(),
        &std::sync::OnceLock::new(),
    );
    gate_pause::hooks::BEFORE_FILE_CHANGE.with(|hook| *hook.borrow_mut() = None);
    drop(db);
    let offers = open(&f);
    assert_eq!(offers.len(), 1, "{offers:?}");
    let asked = take_up(&f, &offers[0].id, Choice::Resume);
    assert!(asked.resume.asks.is_some(), "{:?}", asked.message);
    let state = take_up(&f, &offers[0].id, Choice::SkipAndContinue);
    let nes = f.root.join("nes");
    assert_eq!(std::fs::read(&taken).unwrap(), b"someone else's file");
    assert!(nes.join("a_X.nes").exists());
    for name in ["b", "c", "d", "e"] {
        assert!(
            nes.join(format!("{name}.nes")).exists(),
            "{name}: {:?}",
            state.message
        );
    }
}

/// A game whose new name another file has taken since is named before
/// anything moves. (A name that differs only by its letters' case is one of
/// these on a drive that ignores them: the core's own tests.)
#[test]
fn games_the_engine_would_refuse_are_named_instead_of_stopping_the_part() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, Cut::Write(6)));
    std::fs::write(f.root.join("nes/e.nes"), b"another file").unwrap();
    let id = open(&f)[0].id.clone();
    let state = take_up(&f, &id, Choice::Resume);
    let (_, problems) = state.resume.asks.clone().expect("the card asks");
    assert!(
        problems.iter().any(|p| p.game.ends_with("e_X.nes")),
        "{problems:?}"
    );
    take_up(&f, &id, Choice::SkipAndContinue);
    assert!(f.root.join("nes/d.nes").exists());
    assert!(f.root.join("nes/e_X.nes").exists());
    assert_eq!(
        std::fs::read(f.root.join("nes/e.nes")).unwrap(),
        b"another file"
    );
}

/// A rename of one part from an EmuWiz that wrote no group: finished by
/// Resume, and never offered again once it is undone.
#[test]
fn an_older_rename_of_one_part_is_resumed_and_undone_for_good() {
    use archivefs_core::dat::rom_organisation::game_rename::{
        ApprovalSurface, apply_game_rename_batch, approve_preview,
    };
    for undo_first in [false, true] {
        for at in 1..12 {
            let (f, games) = library();
            let before = tree(&f.root);
            let state = previewed(&f, &games);
            let previews: Vec<_> = state
                .rows
                .iter()
                .map(|row| row.preview.as_ref().unwrap())
                .collect();
            let approval = approve_preview(&previews, ApprovalSurface::RenamePageButton);
            let db = archivefs_core::Database::open_existing(&f.database).unwrap();
            std::fs::create_dir_all(journal(&f)).unwrap();
            assert!(crashing(Cut::Step(at), || {
                let _ = apply_game_rename_batch(
                    &previews,
                    &approval,
                    &db,
                    &journal(&f),
                    &std::sync::atomic::AtomicBool::new(false),
                    &Default::default(),
                );
            }));
            drop(db);
            let offers = open(&f);
            let Some(offer) = offers.first() else {
                assert_eq!(tree(&f.root), before, "cut {at}: nothing had moved");
                continue;
            };
            assert_eq!(offers.len(), 1, "cut {at}: {offers:?}");
            if undo_first {
                // Resume was pressed once and stopped to ask.
                let taken = f.root.join("nes/e.nes");
                let free = !taken.exists();
                if free {
                    std::fs::write(&taken, b"in the way").unwrap();
                }
                take_up(&f, &offer.id, Choice::Resume);
                if free {
                    std::fs::remove_file(&taken).unwrap();
                }
                if moved_count(&f) == 0 {
                    continue;
                }
            } else {
                let state = take_up(&f, &offer.id, Choice::Resume);
                assert_all_renamed(&f, &before, &format!("cut {at}: {:?}", state.message));
            }
            undo_everything(&f);
            assert_eq!(tree(&f.root), before, "cut {at}");
            assert!(open(&f).is_empty(), "cut {at}: undone is undone");
        }
    }
}

/// While another window finishes the rename, Undo here refuses and changes
/// nothing, and the rename is not offered here either.
#[test]
fn undo_refuses_while_another_window_finishes_the_rename() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, Cut::Write(6)));
    let now = tree(&f.root);
    let id = open(&f)[0].id.clone();
    // The lock as the other window holds it.
    let lock = std::fs::File::create(journal(&f).join(format!("{id}.live"))).unwrap();
    lock.lock().unwrap();
    assert!(open(&f).is_empty(), "it runs elsewhere");
    let (journals, _) = list_journals(&journal(&f));
    let refused = archivefs_core::dat::rom_organisation::game_rename::undo_rename_group(
        &journal(&f),
        &journals[0].transaction_id,
        &std::sync::atomic::AtomicBool::new(false),
    );
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(tree(&f.root), now, "nothing was undone");
    drop(lock);
    assert_eq!(open(&f)[0].id, id);
}

/// A game of another system open on the page, and the card hidden earlier.
fn look_elsewhere(state: &mut RuleState) {
    state.last_rename_hidden = true;
    state.last_rename_systems = ["snes".to_owned()].into();
    let game = PathBuf::from("/games/nes/other.nes");
    state.platforms.insert(game.clone(), "nes".into());
    state.rows = vec![
        archivefs_core::dat::rom_organisation::name_sources::RuleRow {
            source: game,
            title: "other".into(),
            current: "other.nes".into(),
            proposed: None,
            candidates: Vec::new(),
            agreed: None,
            preview: Err("Not renamed.".into()),
            refusal: None,
        },
    ];
}

/// An Undo that could not finish keeps its Undo button on the page, whatever
/// was hidden before and whichever system is open; once it has finished the
/// card goes. A restart in between offers the recovery again.
#[test]
fn a_failed_undo_stays_on_the_page_after_hide_this() {
    let (f, games) = library();
    let before = tree(&f.root);
    let mut state = previewed(&f, &games);
    state.start_apply();
    wait(&mut state);
    look_elsewhere(&mut state);
    assert!(
        !state.last_rename_shown(),
        "a finished rename may be hidden"
    );

    let in_the_way = f.root.join("nes/a_X.nes");
    std::fs::write(&in_the_way, b"someone else's file").unwrap();
    undo_until_retroarch_closed(&mut state);
    assert!(state.undo_unfinished, "{:?}", state.message);
    look_elsewhere(&mut state);
    assert!(state.last_rename_shown());

    // EmuWiz closed and started again.
    let (journals, _) = list_journals(&journal(&f));
    let offered = super::super::organise::interrupted_renames(&journal(&f), &journals);
    assert_eq!(offered.len(), 1, "{offered:?}");
    let words = super::super::rename_by_rule::interrupted_choice_words(&offered[0]);
    assert!(words.contains("a.nes") || words.contains("more"), "{words}");
    assert!(offered[0].open.is_none(), "an Undo is not resumed");

    // Beside the page's own box the card is not shown twice.
    let context = egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    std::mem::swap(&mut app.rename_rule, &mut state);
    app.interrupted_renames_read(offered.clone());
    assert!(app.interrupted_renames.is_empty());
    std::mem::swap(&mut app.rename_rule, &mut state);
    app.interrupted_renames_read(offered.clone());
    assert_eq!(app.interrupted_renames.len(), 1);

    // Left as it is: not offered again, until Undo is pressed again.
    for id in &offered[0].batches {
        bulk_request::leave_undo(&journal(&f), id).unwrap();
    }
    let offer = || {
        let (journals, _) = list_journals(&journal(&f));
        super::super::organise::interrupted_renames(&journal(&f), &journals).len()
    };
    assert_eq!(offer(), 0);
    // Pressed again, it is offered again, also when that Undo was refused
    // before it wrote anything.
    let id = &offered[0].batches[0];
    let lock = std::fs::File::create(journal(&f).join(format!("{id}.live"))).unwrap();
    lock.lock().unwrap();
    undo_until_retroarch_closed(&mut state);
    drop(lock);
    assert_eq!(offer(), 1);
    undo_until_retroarch_closed(&mut state);
    assert!(state.undo_unfinished);
    assert_eq!(offer(), 1);

    std::fs::remove_file(&in_the_way).unwrap();
    undo_until_retroarch_closed(&mut state);
    assert!(!state.undo_unfinished && !state.last_rename_shown());
    assert_eq!(offer(), 0);
    assert_eq!(tree(&f.root), before);
}

/// The same for "Undo it" on the card of an interrupted rename.
#[test]
fn a_failed_undo_of_an_interrupted_rename_stays_after_hide_this() {
    let (f, games) = library();
    assert!(crash_at(&f, &games, Cut::Write(6)));
    let context = egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    let (journals, _) = list_journals(&journal(&f));
    app.interrupted_renames = super::super::organise::interrupted_renames(&journal(&f), &journals);
    let id = app.interrupted_renames[0].transaction_id.clone();
    app.rename_rule = state_for(&f);
    look_elsewhere(&mut app.rename_rule);
    std::fs::write(f.root.join("nes/a_X.nes"), b"someone else's file").unwrap();
    app.undo_interrupted_rename(&id);
    wait(&mut app.rename_rule);
    assert!(app.rename_rule.undo_unfinished);
    assert!(app.rename_rule.last_rename_shown());
}

fn undo_until_retroarch_closed(state: &mut RuleState) {
    for _ in 0..600 {
        state.start_undo();
        wait(state);
        if !another_test_runs_retroarch(state.message.as_deref().unwrap_or_default()) {
            return;
        }
    }
    panic!("RetroArch never closed");
}

/// The Undo that stays in History finishes one that was stopped, with no
/// library folder set, for a rename of several parts and of one.
#[test]
fn history_finishes_a_stopped_undo_without_a_library_folder() {
    for chunk in [2, 50] {
        let (f, games) = library();
        let before = tree(&f.root);
        let mut state = previewed(&f, &games);
        state.apply_chunk = chunk;
        state.start_apply();
        wait(&mut state);
        let in_the_way = f.root.join("nes/a_X.nes");
        std::fs::write(&in_the_way, b"someone else's file").unwrap();
        undo_until_retroarch_closed(&mut state);
        assert!(state.undo_unfinished, "{:?}", state.message);
        std::fs::remove_file(&in_the_way).unwrap();

        let (journals, _) = list_journals(&journal(&f));
        let stopped = journals
            .iter()
            .find(|t| {
                t.state == archivefs_core::dat::rename_apply::TransactionState::RollbackFailed
            })
            .unwrap();
        for _ in 0..600 {
            let mut page = crate::rom_organisation_page::RomOrganisationPageState::default();
            page.configure_for_test(f.root.clone(), journal(&f));
            page.clear_root_for_test();
            page.select_history_transaction(stopped);
            page.rollback();
            if !another_test_runs_retroarch(page.error().unwrap_or_default()) {
                assert_eq!(page.error(), None, "parts of {chunk}");
                break;
            }
        }
        assert_eq!(tree(&f.root), before, "parts of {chunk}");
    }
}

/// Every game of the library: where it is and what it is called.
fn in_the_library(f: &Fixture) -> std::collections::BTreeSet<(PathBuf, String)> {
    archivefs_core::Database::open_read_only(&f.database)
        .unwrap()
        .load_archives()
        .unwrap()
        .into_iter()
        .map(|game| (game.absolute_path, game.display_name))
        .collect()
}

/// The library renamed whole, in one part.
fn renamed_in_one_part(f: &Fixture, games: &[RuleGame], with_folder: bool) {
    let mut state = state_for(f);
    state.with_folder = with_folder;
    let state = previewed_in(state, games);
    let db = archivefs_core::Database::open_existing(&f.database).unwrap();
    let done = apply_steps(
        &db,
        &state.rows,
        false,
        500,
        &journal(f),
        &Default::default(),
        &PreviewControl::default(),
        &std::sync::OnceLock::new(),
    );
    assert!(done.iter().all(|(_, result)| result.is_ok()));
    assert_eq!(list_journals(&journal(f)).0.len(), 1);
}

/// One Undo of the one part on this thread, whatever it answers; `prepare`
/// sets the hooks again before each try.
fn undo_once(f: &Fixture, mut prepare: impl FnMut()) -> Result<String, String> {
    let id = list_journals(&journal(f)).0[0].transaction_id.clone();
    for _ in 0..600 {
        prepare();
        let said = archivefs_core::dat::rom_organisation::game_rename::undo_rename_group(
            &journal(f),
            &id,
            &std::sync::atomic::AtomicBool::new(false),
        );
        match said {
            Err(why) if another_test_runs_retroarch(&why) => {}
            said => return said,
        }
    }
    panic!("RetroArch never closed");
}

/// [`undo_once`] under `cut`: `None` when it was cut off.
fn undo_cut(f: &Fixture, cut: Cut) -> Option<Result<String, String>> {
    let id = list_journals(&journal(f)).0[0].transaction_id.clone();
    for _ in 0..600 {
        let mut said = None;
        let crashed = crashing(cut, || {
            said = Some(
                archivefs_core::dat::rom_organisation::game_rename::undo_rename_group(
                    &journal(f),
                    &id,
                    &std::sync::atomic::AtomicBool::new(false),
                ),
            );
        });
        match said {
            Some(Err(why)) if another_test_runs_retroarch(&why) => {}
            said => {
                assert_eq!(crashed, said.is_none());
                return said;
            }
        }
    }
    panic!("RetroArch never closed");
}

/// Undo writes its record once for many files, so a cut can find several
/// whole games back that the record still calls in flight. At every step in
/// turn: the next Undo restores every name, byte and library entry.
fn undo_cut_everywhere(library: fn() -> (Fixture, Vec<RuleGame>, bool)) {
    let mut cuts = 0;
    for at in 1..400 {
        let (f, games, with_folder) = library();
        let (before, listed) = (tree(&f.root), in_the_library(&f));
        renamed_in_one_part(&f, &games, with_folder);
        let said = undo_cut(&f, Cut::Step(at));
        let crashed = said.is_none();
        if crashed {
            cuts += 1;
            undo_everything(&f);
        } else {
            said.unwrap().unwrap();
        }
        assert_eq!(tree(&f.root), before, "cut {at}");
        assert_eq!(in_the_library(&f), listed, "cut {at}");
        if !crashed {
            assert!(cuts > 5, "cut short {cuts} times");
            return;
        }
    }
    panic!("Undo never finished");
}

#[test]
fn an_undo_of_games_with_saves_cut_short_at_any_step_is_finished_whole() {
    undo_cut_everywhere(plain);
}

#[test]
fn an_undo_of_a_disc_set_cut_short_at_any_step_is_finished_whole() {
    undo_cut_everywhere(with_disc_set);
}

/// The library after an Undo that had to leave game b where it is, because
/// `stranger` has its old name.
fn all_back_but_b(before: &Tree, stranger: &[u8]) -> Tree {
    let mut wanted = before.clone();
    for (old, new) in [("nes/b_X.nes", "nes/b.nes"), ("nes/b_X.srm", "nes/b.srm")] {
        let bytes = wanted.remove(std::path::Path::new(old)).unwrap();
        wanted.insert(new.into(), bytes);
    }
    wanted.insert("nes/b_X.nes".into(), stranger.to_vec());
    wanted
}

fn nothing_in_flight(f: &Fixture, at: &str) {
    use archivefs_core::dat::rename_apply::EntryState;
    for entry in &list_journals(&journal(f)).0[0].entries {
        assert!(
            !matches!(entry.state, EntryState::RollingBack | EntryState::Applying),
            "{at}: {} is {:?}",
            entry.original_basename,
            entry.state
        );
    }
}

/// Something has the old name of game b before Undo starts, in the middle of
/// the files one write covers. Cut off at any step, the next Undo puts the
/// others back, b stays whole with its save, and the other file is untouched.
/// With the name free again, Undo finishes.
#[test]
fn a_game_held_back_among_the_others_stays_whole_wherever_undo_is_cut() {
    let mut cuts = 0;
    for at in 1..400 {
        let (f, games) = library();
        let (before, listed) = (tree(&f.root), in_the_library(&f));
        renamed_in_one_part(&f, &games, false);
        let taken = f.root.join("nes/b_X.nes");
        std::fs::write(&taken, b"someone else's file").unwrap();
        let crashed = undo_cut(&f, Cut::Step(at)).is_none();
        if crashed {
            cuts += 1;
            let _ = undo_once(&f, || {});
        }
        let step = format!("cut {at}");
        assert_eq!(
            tree(&f.root),
            all_back_but_b(&before, b"someone else's file"),
            "{step}"
        );
        nothing_in_flight(&f, &step);
        std::fs::remove_file(&taken).unwrap();
        undo_everything(&f);
        assert_eq!(tree(&f.root), before, "{step}");
        assert_eq!(in_the_library(&f), listed, "{step}");
        if !crashed {
            assert!(cuts > 5, "cut short {cuts} times");
            return;
        }
    }
    panic!("Undo never finished");
}

/// The old name of game b is taken while Undo runs, after b was recorded with
/// the others as in flight: it is refused, its save goes to it again, nothing
/// is overwritten and no entry stays in flight.
#[test]
fn a_name_taken_while_undo_runs_is_refused_and_the_game_stays_whole() {
    use gate_pause::hooks::BEFORE_FILE_CHANGE;
    let (f, games) = library();
    let (before, listed) = (tree(&f.root), in_the_library(&f));
    renamed_in_one_part(&f, &games, false);
    let taken = f.root.join("nes/b_X.nes");
    let _ = undo_once(&f, || {
        let taken = taken.clone();
        BEFORE_FILE_CHANGE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                std::fs::write(&taken, b"just arrived").unwrap();
            }));
        });
    });
    BEFORE_FILE_CHANGE.with(|hook| *hook.borrow_mut() = None);
    assert_eq!(tree(&f.root), all_back_but_b(&before, b"just arrived"));
    nothing_in_flight(&f, "refused");
    std::fs::remove_file(&taken).unwrap();
    undo_everything(&f);
    assert_eq!(tree(&f.root), before);
    assert_eq!(in_the_library(&f), listed);
}

/// The drive goes away after two files are back: nothing more moves, and with
/// the drive there again the next Undo finishes.
#[test]
fn a_drive_lost_while_undo_runs_moves_nothing_more() {
    use gate_pause::hooks::BEFORE_FILE_CHANGE;
    let (f, games) = library();
    let (before, listed) = (tree(&f.root), in_the_library(&f));
    renamed_in_one_part(&f, &games, false);
    let (folder, away) = (f.root.join("nes"), f.temp.path().join("away"));
    let seen: std::rc::Rc<std::cell::RefCell<Option<Tree>>> = std::rc::Rc::default();
    let _ = undo_once(&f, || {
        let (folder, away, seen) = (folder.clone(), away.clone(), seen.clone());
        let mut files = 0;
        BEFORE_FILE_CHANGE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                files += 1;
                if files == 3 {
                    *seen.borrow_mut() = Some(tree(&folder));
                    std::fs::rename(&folder, &away).unwrap();
                }
            }));
        });
    });
    BEFORE_FILE_CHANGE.with(|hook| *hook.borrow_mut() = None);
    assert!(!folder.exists(), "nothing was made where the drive was");
    assert_eq!(Some(tree(&away)), seen.borrow().clone());
    std::fs::rename(&away, &folder).unwrap();
    undo_everything(&f);
    assert_eq!(tree(&f.root), before);
    assert_eq!(in_the_library(&f), listed);
}

/// Sixty games with a save each, 120 files: the whole record used to be
/// written more than once for every file, which took minutes for hundreds.
#[test]
fn undo_of_games_with_saves_does_not_rewrite_the_record_for_every_file() {
    use gate_pause::hooks::BEFORE_CHECKPOINT;
    let names: Vec<String> = (0..60).map(|n| format!("game{n:02}_X.nes")).collect();
    let files: Vec<(&str, &str)> = names.iter().map(|name| ("", name.as_str())).collect();
    let (f, games) = fixture_with(&files, &[]);
    for name in &names {
        let save = f.root.join("nes").join(name.replace(".nes", ".srm"));
        std::fs::write(save, format!("save of {name}")).unwrap();
    }
    let before = tree(&f.root);
    renamed_in_one_part(&f, &games, false);
    let writes = std::rc::Rc::new(std::cell::Cell::new(0));
    let said = undo_once(&f, || {
        writes.set(0);
        let count = writes.clone();
        BEFORE_CHECKPOINT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || count.set(count.get() + 1)));
        });
    });
    BEFORE_CHECKPOINT.with(|hook| *hook.borrow_mut() = None);
    said.unwrap();
    assert_eq!(tree(&f.root), before);
    // Four windows of 32 files and a few writes for each; per file it was 120.
    assert!(writes.get() < 30, "{} writes for 120 files", writes.get());
}
