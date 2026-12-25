//! Closing the window while an Undo of an organisation runs on its worker:
//! the close is held and the person is asked; with nothing running a close
//! goes through untouched. Nothing here touches a file or the journal.
use super::*;

const SIZE: [f32; 2] = [1280.0, 720.0];

fn frame_asking_to_close(context: &egui::Context, app: &mut App) -> egui::FullOutput {
    let mut input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(SIZE[0], SIZE[1]),
        )),
        ..Default::default()
    };
    input
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    context.run(input, |context| app.show(context))
}

fn commands(output: &egui::FullOutput) -> Vec<&egui::ViewportCommand> {
    output
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .map(|viewport| viewport.commands.iter().collect())
        .unwrap_or_default()
}

#[test]
fn closing_during_an_undo_is_held_and_the_person_is_asked() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    frame(&context, &mut app, SIZE);
    app.folder_check.organise.pretend_undo_running();
    let output = frame_asking_to_close(&context, &mut app);
    assert!(
        commands(&output)
            .iter()
            .any(|command| matches!(command, egui::ViewportCommand::CancelClose)),
        "the close is held while an Undo runs"
    );
    let shown = frame(&context, &mut app, SIZE);
    assert!(
        !text_bounds(&shown, "Keep waiting").is_empty()
            && !text_bounds(&shown, "Stop after this move, then close").is_empty(),
        "the person can keep waiting or stop after this move"
    );
}

#[test]
fn closing_with_no_undo_running_is_not_held() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    frame(&context, &mut app, SIZE);
    let output = frame_asking_to_close(&context, &mut app);
    assert!(
        !commands(&output)
            .iter()
            .any(|command| matches!(command, egui::ViewportCommand::CancelClose)),
        "no Undo is running, so nothing holds the close"
    );
}

#[test]
fn stopping_then_closing_closes_once_the_undo_has_ended() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    frame(&context, &mut app, SIZE);
    app.folder_check.organise.pretend_undo_running();
    app.folder_check.organise.close_when_done = true;
    let output = frame(&context, &mut app, SIZE);
    assert!(
        !commands(&output)
            .iter()
            .any(|command| matches!(command, egui::ViewportCommand::Close)),
        "still running: the window stays open"
    );
    app.folder_check.organise.stop_pretending();
    let output = frame(&context, &mut app, SIZE);
    assert!(
        commands(&output)
            .iter()
            .any(|command| matches!(command, egui::ViewportCommand::Close)),
        "the Undo ended: the window closes as asked"
    );
}

#[test]
fn a_running_organise_undo_holds_back_a_scan_a_reload_and_renaming() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    frame(&context, &mut app, SIZE);
    assert!(!app.catalogue_being_changed());
    app.folder_check.organise.pretend_undo_running();
    assert!(
        app.catalogue_being_changed(),
        "a load or scan started now waits (its request is kept); renaming is disabled"
    );
    app.folder_check.organise.stop_pretending();
    assert!(!app.catalogue_being_changed());
}

/// Final acceptance (2026-12-25): the one-game Rename card uses the same
/// "something is changing the library" check as every other starter, and says
/// why it waits in the words of what is running.
#[test]
fn the_one_game_rename_card_waits_for_any_change_and_says_why() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    frame(&context, &mut app, SIZE);
    assert!(!app.catalogue_being_changed());
    assert_eq!(
        app.change_running_notice(),
        super::super::game_rename::CHANGE_RUNNING_NOTICE
    );
    app.folder_check.organise.pretend_undo_running();
    assert!(app.catalogue_being_changed());
    assert_eq!(
        app.change_running_notice(),
        super::super::rename_scope::ORGANISE_RUNNING_NOTICE,
        "Organise Library has its own sentence"
    );
    app.folder_check.organise.stop_pretending();
}

/// A close asked for during an Undo must not wait for a mouse move to be
/// noticed: the window keeps asking for a repaint while a change runs.
#[test]
fn a_running_change_keeps_asking_for_a_repaint() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    frame(&context, &mut app, SIZE);
    app.folder_check.organise.pretend_undo_running();
    let output = frame(&context, &mut app, SIZE);
    let delay = output
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .map(|viewport| viewport.repaint_delay)
        .expect("a root viewport");
    assert!(
        delay <= std::time::Duration::from_millis(600),
        "a repaint is asked for soon, not only on input: {delay:?}"
    );
}

/// Entry points refuse, with a visible reason, while the Organise Library
/// page is moving or undoing games (Rename Games, Game Details' rename).
#[test]
fn renaming_is_refused_with_a_reason_while_organise_undoes_games() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    frame(&context, &mut app, SIZE);
    assert!(app.organisation_may_change(), "nothing running: allowed");
    app.folder_check.organise.pretend_undo_running();
    assert!(!app.organisation_may_change(), "refused while it runs");
    assert!(
        app.organisation
            .busy_notice
            .as_deref()
            .is_some_and(|text| text.contains("Organise Library is moving or undoing")),
        "the reason is shown, not dropped quietly"
    );
}
