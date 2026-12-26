//! Play stops to ask when saves beside the game wait for a choice: a battery
//! save that changed since EmuWiz copied it in (Snes9x started on its own),
//! or Snes9x save states EmuWiz has not imported. Nothing is chosen, copied
//! or overwritten without the person; without such saves Play is unchanged.
//!
//! The check runs off the drawing thread once per press. The question is an
//! `egui::Modal` (the pad shell keeps controller focus inside it) drawn from
//! `poll` on whatever page is open, with the Launch page's own rows and
//! answers ([`launch_readiness_page::snes9x`]): using a save beside the game
//! keeps EmuWiz's first (put back from the Saves page); keeping EmuWiz's or
//! leaving a state out copies nothing. Once every save is answered the
//! waiting Play goes on and the game starts; Cancel drops the Play.

use super::*;
use crate::launch_readiness_page::snes9x::{
    Answered, BesideAnswer, CHOICE_NOT_STARTED, show_beside_items, start_answer, take_answer,
    take_fresh_items,
};
use archivefs_core::launch::snes9x_saves::{BesideItem, Snes9xSaveRoots, beside_game_items};

/// What to show after a save choice finished, decided from its result, the
/// saves the worker read again afterwards (if it could) and the rows shown.
pub(super) struct Verdict {
    pub(super) items: Vec<BesideItem>,
    pub(super) failure: Option<String>,
    /// The waiting Play may start: only after a successful answer with no row left.
    pub(super) play_goes_on: bool,
}

pub(super) fn decide(
    result: &Result<String, String>,
    fresh: Option<Vec<BesideItem>>,
    old: &[BesideItem],
    answered: &BesideItem,
) -> Verdict {
    match result {
        Ok(_) => {
            let items = fresh.unwrap_or_else(|| {
                old.iter()
                    .filter(|other| other.outside != answered.outside)
                    .cloned()
                    .collect()
            });
            Verdict {
                play_goes_on: items.is_empty(),
                items,
                failure: None,
            }
        }
        Err(why) => Verdict {
            // Whatever is waiting now is shown with the reason; an empty list
            // after a failure is not "nothing left": the window stays.
            items: fresh.unwrap_or_else(|| old.to_vec()),
            failure: Some(format!("{why} Nothing was started.")),
            play_goes_on: false,
        },
    }
}

/// A Play waiting for the person's answers.
pub(super) struct SaveChoice {
    game_id: i64,
    asked: std::time::Instant,
    rom: PathBuf,
    key: String,
    items: Vec<BesideItem>,
    focused: bool,
    failure: Option<String>,
    /// The answer being carried out on a worker; nothing starts until it is done.
    answering: Option<(BesideAnswer, u64)>,
}

/// The press whose save check is running or answered.
pub(super) enum SaveCheck {
    Running(
        i64,
        std::time::Instant,
        std::sync::mpsc::Receiver<Vec<BesideItem>>,
    ),
    /// Nothing to ask (or all answered) for this press: Play goes on.
    Clear(i64, std::time::Instant),
}

impl NativeWorkflows {
    /// Whether Play may start `request` now for the press at `asked`. False
    /// while the save check runs or the question is open.
    pub(super) fn save_choice_clear(
        &mut self,
        context: &egui::Context,
        game_id: i64,
        asked: std::time::Instant,
        request: &launch_readiness_page::TypedLaunchRequest,
    ) -> bool {
        let Some((rom, key)) = request.kept_save() else {
            return true;
        };
        if self.save_choice.is_some() {
            return false;
        }
        match &self.save_check {
            Some(SaveCheck::Clear(game, at)) if *game == game_id && *at == asked => return true,
            Some(SaveCheck::Running(game, at, receiver)) if *game == game_id && *at == asked => {
                match receiver.try_recv() {
                    Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                    Ok(items) if !items.is_empty() => {
                        self.save_check = None;
                        self.save_choice = Some(SaveChoice {
                            game_id,
                            asked,
                            rom,
                            key,
                            items,
                            focused: false,
                            answering: None,
                            failure: None,
                        });
                        return false;
                    }
                    // Nothing to ask; a check that stopped asks nothing
                    // either, and the launch itself refuses waiting saves.
                    Ok(_) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.save_check = Some(SaveCheck::Clear(game_id, asked));
                        return true;
                    }
                }
            }
            _ => {}
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        let context = context.clone();
        std::thread::spawn(move || {
            let items = Snes9xSaveRoots::from_environment()
                .map(|roots| beside_game_items(&rom, &key, &roots))
                .unwrap_or_default();
            let _ = sender.send(items);
            context.request_repaint();
        });
        self.save_check = Some(SaveCheck::Running(game_id, asked, receiver));
        false
    }

    /// Whether the last Play answer was "waiting for the save check or the
    /// question".
    pub(super) fn play_waits_for_save(&self) -> bool {
        self.pending_play.is_some()
            && (self.save_choice.is_some()
                || matches!(self.save_check, Some(SaveCheck::Running(..))))
    }

    /// Draws the question while one is open, on any page.
    pub(super) fn show_save_choice(&mut self, context: &egui::Context) {
        let Some(choice) = &mut self.save_choice else {
            return;
        };
        let asked_for = choice.game_id;
        // An answer given earlier is carried out off the window thread (it
        // makes a snapshot first, which can wait on storage). Nothing starts
        // until it is done; the question below says so meanwhile.
        if let Some((answer, job)) = choice.answering.clone() {
            let finished = match take_answer(context, &choice.rom, job) {
                Answered::Working => None,
                Answered::Done(result) => Some(result),
                Answered::Lost => Some(Err("That choice could not be carried out.".to_string())),
            };
            if let Some(result) = finished {
                choice.answering = None;
                choice.focused = false;
                // After every answer, done, refused or lost, the saves waiting
                // are read again by the worker: the rows shown are the current
                // ones. Only a successful answer with none left lets Play go on.
                let (BesideAnswer::Use(item) | BesideAnswer::Keep(item)) = &answer;
                let verdict = decide(
                    &result,
                    take_fresh_items(context, &choice.rom),
                    &choice.items,
                    item,
                );
                choice.items = verdict.items;
                choice.failure = verdict.failure;
                if verdict.play_goes_on {
                    let (game, asked) = (choice.game_id, choice.asked);
                    self.save_choice = None;
                    self.save_check = Some(SaveCheck::Clear(game, asked));
                    context.request_repaint();
                    return;
                }
            }
        }
        let working = choice.answering.is_some();
        let mut answer = None;
        let mut cancel = false;
        egui::Modal::new(egui::Id::new("blue_save_choice")).show(context, |ui| {
            ui.set_max_width(600.0);
            ui.heading("Which save should this game use?");
            ui.label(
                "Snes9x saves for this game are waiting for your choice, next to the game file or in your own Snes9x folder. EmuWiz will not choose for you. A save EmuWiz replaces is kept first; you can put it back from the Saves page.",
            );
            egui::ScrollArea::vertical()
                .max_height(420.0).min_scrolled_height(420.0)
                .show(ui, |ui| {
                    if working {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(if choice.items.len() <= 1 {
                                "Saving your choice… the earlier save is kept first. The game starts when this is done."
                            } else {
                                "Saving your choice… the earlier save is kept first. The next save needs your answer after this."
                            });
                        });
                        return;
                    }
                    let (clicked, first) = show_beside_items(ui, &choice.items);
                    if !choice.focused
                        && let Some(first) = first
                    {
                        first.request_focus();
                        choice.focused = true;
                    }
                    answer = clicked;
                });
            if let Some(failure) = &choice.failure {
                ui.colored_label(ui.visuals().warn_fg_color, failure);
            }
            ui.add_space(8.0);
            cancel = !working && ui.button("Cancel (don't start the game)").clicked();
        });
        if cancel {
            self.choice_cancelled = Some((asked_for, std::time::Instant::now()));
            self.save_choice = None;
            self.save_check = None;
            self.pending_play = None;
            self.pending_on_card = false;
            self.play_asked = None;
            self.play_shown_firmware = None;
            return;
        }
        if let Some(answer) = answer {
            match start_answer(context, &choice.rom, &choice.key, answer.clone()) {
                Some(job) => choice.answering = Some((answer, job)),
                None => choice.failure = Some(CHOICE_NOT_STARTED.to_string()),
            }
        }
        if choice.answering.is_some() {
            context.request_repaint_after(std::time::Duration::from_millis(200));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::launch::snes9x_saves::BesideKind;
    use std::path::PathBuf;

    fn row(name: &str, sha: &str) -> BesideItem {
        BesideItem {
            name: name.into(),
            kind: BesideKind::BatterySave,
            outside: PathBuf::from(format!("/saves/{name}")),
            inside: PathBuf::from("/emuwiz/Game.srm"),
            replaces: true,
            incompatible: None,
            outside_modified_unix: None,
            inside_modified_unix: None,
            inside_progress_unix: None,
            inside_is_copy: false,
            outside_sha: sha.into(),
            inside_sha: Some("inside".into()),
            outside_clock: None,
            inside_clock: None,
        }
    }

    fn ok() -> Result<String, String> {
        Ok("copied in".into())
    }

    fn refused() -> Result<String, String> {
        Err("This save changed since you were asked.".into())
    }

    #[test]
    fn success_with_a_row_left_shows_the_fresh_row_and_play_waits() {
        let (a, b) = (row("a.srm", "1"), row("b.srm", "2"));
        let fresh_b = row("b.srm", "2-new");
        let v = decide(&ok(), Some(vec![fresh_b.clone()]), &[a.clone(), b], &a);
        assert_eq!(v.items, vec![fresh_b]);
        assert!(!v.play_goes_on && v.failure.is_none());
    }

    #[test]
    fn success_with_none_left_lets_play_go_on() {
        let a = row("a.srm", "1");
        let v = decide(&ok(), Some(vec![]), std::slice::from_ref(&a), &a);
        assert!(v.items.is_empty() && v.play_goes_on);
    }

    #[test]
    fn a_refusal_with_a_fresh_row_shows_the_row_and_the_reason_and_play_waits() {
        let (a, b) = (row("a.srm", "1"), row("b.srm", "2"));
        let fresh = row("a.srm", "1-new");
        let v = decide(
            &refused(),
            Some(vec![fresh.clone(), b.clone()]),
            &[a.clone(), b],
            &a,
        );
        assert_eq!(v.items.len(), 2);
        assert_eq!(v.items[0], fresh);
        assert!(v.failure.unwrap().contains("changed since you were asked"));
        assert!(!v.play_goes_on);
    }

    #[test]
    fn a_failed_or_lost_answer_with_an_empty_list_never_lets_play_go_on() {
        // A drive dropped out: "Use yours" failed and the re-read found nothing.
        let a = row("a.srm", "1");
        for result in [
            Err("Could not read the save.".to_string()),
            Err("That choice could not be carried out.".to_string()),
        ] {
            let v = decide(&result, Some(vec![]), std::slice::from_ref(&a), &a);
            assert!(
                !v.play_goes_on,
                "the game must not start with an older save"
            );
            assert!(v.items.is_empty(), "only Don't start the game remains");
            assert!(v.failure.unwrap().ends_with("Nothing was started."));
        }
    }

    #[test]
    fn without_a_fresh_list_only_a_success_removes_the_answered_row() {
        let (a, b) = (row("a.srm", "1"), row("b.srm", "2"));
        let after_success = decide(&ok(), None, &[a.clone(), b.clone()], &a);
        assert_eq!(after_success.items, vec![b.clone()]);
        assert!(!after_success.play_goes_on);
        let after_failure = decide(&refused(), None, &[a.clone(), b.clone()], &a);
        assert_eq!(after_failure.items, vec![a, b]);
        assert!(!after_failure.play_goes_on);
    }
}
