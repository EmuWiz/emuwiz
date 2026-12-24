use super::*;
use archivefs_core::launch::game_working_copy::keep_disk_for_row;
use archivefs_core::memory_card_inventory::restore_guard::CardWriteLease;
use archivefs_core::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence,
};

/// The process scan says no emulator runs; the file leases are real.
struct NoEmulator;
impl QuiescenceProvider for NoEmulator {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Unknown
    }
    fn observe_under_card_lease(
        &self,
        _: &DirectorySaveBinding,
        _: &CardWriteLease,
    ) -> EmulatorQuiescence {
        EmulatorQuiescence::Closed
    }
}

struct EmulatorRuns;
impl QuiescenceProvider for EmulatorRuns {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Running
    }
}

fn no_history(_: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(Vec::new())
}

struct Scratch {
    _root: tempfile::TempDir,
    root: PathBuf,
    original: PathBuf,
}

impl Scratch {
    fn disks<'a>(&'a self, observer: &'a dyn QuiescenceProvider) -> Disks<'a> {
        Disks {
            root: &self.root,
            observer,
            history: &no_history,
        }
    }

    fn perform(&self, action: Option<&Action>) -> (Option<String>, Shown) {
        perform(&self.disks(&NoEmulator), &self.original, action)
    }

    /// One played session: the emulator is given the kept disk and the game
    /// saves onto it. Returns the kept disk itself.
    fn play(&self, save: &[u8]) -> PathBuf {
        let kept = keep_disk_for_row(
            &self.root,
            &self.original,
            &self.original,
            "Amiberry",
            &no_history,
        )
        .unwrap();
        std::fs::write(&kept.handed, save).unwrap();
        kept.disk
    }
}

fn scratch() -> Scratch {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().canonicalize().unwrap();
    std::fs::create_dir(base.join("library")).unwrap();
    let original = base.join("library/Game.adf");
    std::fs::write(&original, b"disk").unwrap();
    Scratch {
        root: base.join("data/game-working"),
        original,
        _root: root,
    }
}

fn with_reason(shown: &Shown, reason: Reason) -> Vec<&Earlier> {
    shown
        .earlier
        .iter()
        .filter(|earlier| earlier.record.reason == reason)
        .collect()
}

#[test]
fn the_panel_says_what_the_owner_asked_for() {
    assert_eq!(
        KEPT_SENTENCE,
        "Your saved disk for this game is kept by EmuWiz. The original is never changed."
    );
    assert_eq!(KEEP_LABEL, "Keep my saved disk");
    assert_eq!(START_AGAIN_LABEL, "Start again from the original");
    assert_eq!(RESET_LABEL, "Reset this game's changes");
    assert!(RESET_BODY.contains("kept, not deleted"));
    assert!(RESET_BODY.contains("bring it back from Reset history"));
    assert!(EARLIER_TITLE.contains("Earlier saved disks"));
    assert_eq!(when(0), "1970-01-01 00:00 UTC");
    assert_eq!(
        game_name(Path::new("/games/Lemmings (1991).adf")),
        "Lemmings (1991)"
    );
}

#[test]
fn reset_then_use_again_brings_the_exact_saved_disk_back_and_nothing_is_deleted() {
    let s = scratch();
    // Before the first play: nothing kept, nothing to list.
    let (note, shown) = s.perform(None);
    assert_eq!(note, None);
    assert_eq!(shown.status, RowKeptStatus::NoCopyYet);
    assert!(shown.earlier.is_empty());
    let disk = s.play(b"disk + first save");
    let (_, shown) = s.perform(None);
    assert!(matches!(shown.status, RowKeptStatus::Kept { .. }));
    // Reset: the saved disk moves into the list.
    let (note, shown) = s.perform(Some(&Action::Reset));
    assert!(note.unwrap().contains("moved aside, not deleted"));
    assert_eq!(shown.status, RowKeptStatus::NoCopyYet);
    assert_eq!(shown.earlier.len(), 1);
    assert_eq!(shown.earlier[0].record.reason, Reason::Reset);
    let first = shown.earlier[0].entry.clone();
    // The "Keep" tick.
    let (_, shown) = s.perform(Some(&Action::Tick(first.clone(), true)));
    assert!(shown.earlier[0].record.kept_by_player);
    // Played again from the original, then the first one is brought back.
    assert_eq!(s.play(b"disk + second save"), disk);
    let (note, shown) = s.perform(Some(&Action::UseAgain(first.clone())));
    assert!(note.unwrap().contains("in use again"));
    assert_eq!(std::fs::read(&disk).unwrap(), b"disk + first save");
    assert!(matches!(shown.status, RowKeptStatus::Kept { .. }));
    // The second save is in the list now, intact, and the first is still
    // there, still marked to keep.
    assert_eq!(shown.earlier.len(), 2);
    let replaced = with_reason(&shown, Reason::ReplacedByEarlier);
    assert_eq!(replaced.len(), 1);
    assert_eq!(replaced[0].undo_hold, Some(earlier::UndoHold::Live));
    assert_eq!(
        std::fs::read(replaced[0].copy.join("Game.adf")).unwrap(),
        b"disk + second save"
    );
    let kept = with_reason(&shown, Reason::Reset);
    assert_eq!(kept[0].entry, first);
    assert!(kept[0].record.kept_by_player);
    assert_eq!(
        std::fs::read(kept[0].copy.join("Game.adf")).unwrap(),
        b"disk + first save"
    );
    // The original was never written.
    assert_eq!(std::fs::read(&s.original).unwrap(), b"disk");
}

#[test]
fn a_replaced_original_offers_both_choices_and_neither_loses_the_saved_disk() {
    let s = scratch();
    let disk = s.play(b"disk + save");
    std::fs::remove_file(&s.original).unwrap();
    std::fs::write(&s.original, b"another disk, longer").unwrap();
    let (_, shown) = s.perform(None);
    assert!(matches!(
        shown.status,
        RowKeptStatus::OriginalChanged { .. }
    ));
    assert_eq!(std::fs::read(&disk).unwrap(), b"disk + save");
    // "Keep my saved disk".
    let (_, shown) = s.perform(Some(&Action::Keep));
    assert!(matches!(shown.status, RowKeptStatus::Kept { .. }));
    assert_eq!(std::fs::read(&disk).unwrap(), b"disk + save");
    // Replaced once more; "Start again from the original" this time.
    std::fs::remove_file(&s.original).unwrap();
    std::fs::write(&s.original, b"a third disk altogether!").unwrap();
    let (note, shown) = s.perform(Some(&Action::StartAgain));
    assert!(note.unwrap().contains("moved aside, not deleted"));
    assert_eq!(shown.status, RowKeptStatus::NoCopyYet);
    assert_eq!(shown.earlier.len(), 1);
    assert_eq!(shown.earlier[0].record.reason, Reason::StartAgain);
    assert_eq!(
        std::fs::read(shown.earlier[0].copy.join("Game.adf")).unwrap(),
        b"disk + save"
    );
    // The next start is a new disk made from the new original.
    let fresh =
        keep_disk_for_row(&s.root, &s.original, &s.original, "Amiberry", &no_history).unwrap();
    assert_eq!(
        std::fs::read(&fresh.handed).unwrap(),
        b"a third disk altogether!"
    );
    // An action that cannot be done says so and deletes nothing.
    let (note, _) = s.perform(Some(&Action::UseAgain(s.original.clone())));
    assert!(note.unwrap().contains("Nothing was deleted"));
    assert_eq!(
        std::fs::read(&s.original).unwrap(),
        b"a third disk altogether!"
    );
}

#[test]
fn reset_is_refused_while_the_emulator_runs_and_the_saved_disk_is_as_it_was() {
    let s = scratch();
    let disk = s.play(b"disk + save");
    let (note, shown) = perform(&s.disks(&EmulatorRuns), &s.original, Some(&Action::Reset));
    let note = note.unwrap();
    assert!(note.contains("emulator is running"), "{note}");
    assert!(note.contains("Nothing was deleted"), "{note}");
    assert!(matches!(shown.status, RowKeptStatus::Kept { .. }));
    assert!(shown.earlier.is_empty());
    assert_eq!(std::fs::read(&disk).unwrap(), b"disk + save");
}

#[test]
fn a_saved_disk_shared_by_library_games_is_named_on_the_page_and_in_the_reset_question() {
    assert_eq!(shared_sentence(&[]), None);
    assert_eq!(shared_reset_line(&[]), None);
    let one = [PathBuf::from("/library/Game (alternate name).adf")];
    let other = game_name(&one[0]);
    assert_eq!(
        shared_sentence(&one).unwrap(),
        format!(
            "This saved disk is shared with: {other}. These library games are the same file, \
             so they have one saved disk. Progress made in one appears in the others. Reset \
             here resets it for all of them."
        )
    );
    assert_eq!(
        shared_reset_line(&one).unwrap(),
        format!("This also resets the saved disk for {other}.")
    );
    // More than three others: three by name, the rest counted.
    let five: Vec<PathBuf> = (1..=5)
        .map(|n| PathBuf::from(format!("/library/Copy {n}.adf")))
        .collect();
    let line = shared_reset_line(&five).unwrap();
    assert!(line.ends_with(", and 2 more."), "{line}");
    assert!(!line.contains(&game_name(&five[3])), "{line}");
}

#[test]
fn a_removal_that_was_cut_off_is_listed_for_its_game_and_finished_when_asked() {
    let s = scratch();
    let disk = s.play(b"level 3");
    let key = disk.parent().unwrap().to_path_buf();
    let (_, shown) = s.perform(Some(&Action::Reset));
    let entry = shown.earlier[0].entry.clone();
    assert!(shown.removals.is_empty());
    // As a removal leaves it that was stopped before anything was deleted.
    let left = entry.with_file_name(format!(
        ".{}.removing",
        entry.file_name().unwrap().to_string_lossy()
    ));
    std::fs::rename(&entry, &left).unwrap();
    // A folder EmuWiz never makes there is left alone.
    let foreign = entry.with_file_name(".notes.removing");
    std::fs::create_dir(&foreign).unwrap();

    // Found by its record: the game has no saved disk now.
    assert!(!key.exists());
    let (_, shown) = s.perform(None);
    assert!(shown.earlier.is_empty());
    assert_eq!(shown.removals.len(), 1);
    assert_eq!(shown.removals[0].0, left);
    // Another game is not told about it.
    let other = s.original.with_file_name("Other.adf");
    std::fs::write(&other, b"other").unwrap();
    let (_, elsewhere) = perform(&s.disks(&NoEmulator), &other, None);
    assert!(elsewhere.removals.is_empty());

    let (note, _) = s.perform(Some(&Action::FinishRemoval(foreign.clone())));
    assert!(note.unwrap().contains("Nothing was deleted"));
    assert!(foreign.exists());
    let (note, shown) = s.perform(Some(&Action::FinishRemoval(left.clone())));
    assert!(note.unwrap().starts_with("Removed."));
    assert!(shown.removals.is_empty());
    assert!(!left.exists());
}

#[test]
fn a_partly_done_removal_never_says_that_nothing_was_deleted() {
    let said = not_done(&format!("{} (x)", dosbox_overlay::PARTLY_REMOVED));
    assert!(!said.contains("Nothing was deleted"), "{said}");
    assert!(not_done("it is open.").ends_with("it is open. Nothing was deleted."));
}

// --- actions that go on while another game is shown ---------------------------

/// Every text the panel for `row` shows in one frame.
fn panel_texts(ctx: &egui::Context, state: &mut StandaloneLaunchState, row: &Path) -> String {
    fn collect(shape: &egui::Shape, into: &mut String) {
        match shape {
            egui::Shape::Text(text) => {
                into.push_str(text.galley.text());
                into.push('\n');
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, into)),
            _ => {}
        }
    }
    let output = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| show(ui, state, row, None));
    });
    let mut texts = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut texts);
    }
    texts
}

/// Draws the panel for `row` until the action under way has ended.
fn draw_until_done(ctx: &egui::Context, state: &mut StandaloneLaunchState, row: &Path) -> String {
    let mut texts = String::new();
    for _ in 0..2000 {
        texts = panel_texts(ctx, state, row);
        if state.kept_disk.acting.is_none() {
            return texts;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("the work did not end: {texts}");
}

/// Two made-up games; neither exists, so nothing real is looked at.
fn two_games(s: &Scratch) -> (PathBuf, PathBuf) {
    (
        s.original.with_file_name("First game.adf"),
        s.original.with_file_name("Second game.adf"),
    )
}

/// While a removal runs its folder looks like one that was cut off. Going to
/// another game and back must not turn it into "did not finish".
#[test]
fn a_removal_still_running_is_never_shown_as_unfinished_after_switching_games() {
    let s = scratch();
    let (first, second) = two_games(&s);
    let ctx = egui::Context::default();
    let mut state = StandaloneLaunchState::default();
    let half = Shown {
        removals: vec![(s.root.join("left"), 7)],
        ..Shown::unavailable("made up")
    };
    let done = Shown::unavailable("made up");
    // What a look at the disk in the middle of the removal would find.
    state.kept_disk.row = Some(first.clone());
    state.kept_disk.shown = Some(half);
    let (release, wait) = mpsc::channel::<()>();
    state
        .kept_disk
        .begin(&ctx, first.clone(), "Removing…", move || {
            let _ = wait.recv();
            (Some("Removed. 7 bytes was freed.".into()), done)
        });
    let running = |texts: &str| {
        assert!(!texts.contains("did not finish"), "{texts}");
        assert!(!texts.contains("Finish removing"), "{texts}");
    };
    let texts = panel_texts(&ctx, &mut state, &first);
    assert!(texts.contains("Removing…"), "{texts}");
    running(&texts);

    // Another game, which may share the disk: it is told what is going on,
    // and nothing is looked at meanwhile.
    let texts = panel_texts(&ctx, &mut state, &second);
    assert!(
        texts.contains("still working on the saved disk of First game"),
        "{texts}"
    );
    running(&texts);
    assert!(state.kept_disk.job.is_none() && state.kept_disk.look);

    // Back again: still being removed, by the same worker.
    let texts = panel_texts(&ctx, &mut state, &first);
    assert!(texts.contains("Removing…"), "{texts}");
    running(&texts);
    assert!(state.kept_disk.job.is_none());

    release.send(()).unwrap();
    let texts = draw_until_done(&ctx, &mut state, &first);
    assert!(texts.contains("Removed. 7 bytes was freed."), "{texts}");
    running(&texts);
}

#[test]
fn what_an_action_did_is_told_when_its_game_is_shown_again() {
    let s = scratch();
    let (first, second) = two_games(&s);
    let ctx = egui::Context::default();
    let mut state = StandaloneLaunchState::default();
    state.kept_disk.row = Some(first.clone());
    state.kept_disk.begin(&ctx, first.clone(), "Moving…", || {
        (Some(MOVED_ASIDE.into()), Shown::unavailable("made up"))
    });
    let texts = draw_until_done(&ctx, &mut state, &second);
    assert!(!texts.contains(MOVED_ASIDE), "{texts}");
    // The other game was looked at anew: the first one's answer is not its.
    assert!(!texts.contains("made up"), "{texts}");
    let texts = panel_texts(&ctx, &mut state, &first);
    assert!(texts.contains("Your saved disk was moved aside"), "{texts}");
}

#[test]
fn an_action_that_breaks_off_says_so_and_does_not_hold_play_for_good() {
    let s = scratch();
    let (first, _) = two_games(&s);
    let ctx = egui::Context::default();
    let mut state = StandaloneLaunchState::default();
    state.kept_disk.row = Some(first.clone());
    state.kept_disk.begin(&ctx, first.clone(), "Moving…", || {
        panic!("the worker breaks off (this is the test)")
    });
    let texts = draw_until_done(&ctx, &mut state, &first);
    assert!(texts.contains("stopped unexpectedly"), "{texts}");
    assert!(!state.kept_disk.is_acting());
}

/// RetroArch plays the same kept disks: while it starts or runs, nothing here
/// can be pressed, and the page says why.
#[test]
fn the_choices_wait_while_retroarch_is_starting_or_running() {
    let s = scratch();
    let (first, _) = two_games(&s);
    let ctx = egui::Context::default();
    let mut state = StandaloneLaunchState::default();
    state.kept_disk.row = Some(first.clone());
    state.kept_disk.shown = Some(Shown {
        removals: vec![(s.root.join("left"), 7)],
        ..Shown::unavailable("made up")
    });
    // Pressing where the button is does something only when it may.
    let press = |state: &mut StandaloneLaunchState| {
        let mut at = None;
        for clicked in [false, true] {
            let mut input = egui::RawInput::default();
            if clicked {
                let pos: egui::Pos2 = at.expect("the button is shown");
                input.events = vec![egui::Event::PointerMoved(pos)];
                for pressed in [true, false] {
                    input.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    });
                }
            }
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| show(ui, state, &first, None));
            });
            at = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.text() == "Finish removing…" => {
                        Some(text.visual_bounding_rect().center())
                    }
                    _ => None,
                });
        }
        state.kept_disk.confirm_finish.take().is_some()
    };
    state.retroarch_busy = true;
    assert!(!press(&mut state));
    state.retroarch_busy = false;
    assert!(press(&mut state));

    state.retroarch_busy = true;
    let texts = panel_texts(
        &ctx,
        &mut state,
        &s.original.with_file_name("First game.adf"),
    );
    assert!(texts.contains(RETROARCH_HOLDS), "{texts}");
}
