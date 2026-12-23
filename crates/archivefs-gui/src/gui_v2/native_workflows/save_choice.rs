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
use crate::launch_readiness_page::snes9x::{BesideAnswer, answer_beside, show_beside_items};
use archivefs_core::launch::snes9x_saves::{BesideItem, Snes9xSaveRoots, beside_game_items};

/// A Play waiting for the person's answers.
pub(super) struct SaveChoice {
    game_id: i64,
    asked: std::time::Instant,
    rom: PathBuf,
    key: String,
    items: Vec<BesideItem>,
    focused: bool,
    failure: Option<String>,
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
        let mut answer = None;
        let mut cancel = false;
        egui::Modal::new(egui::Id::new("blue_save_choice")).show(context, |ui| {
            ui.set_max_width(600.0);
            ui.heading("Saves beside this game");
            ui.label(
                "Snes9x saves next to the game file are waiting for a choice. EmuWiz will not choose for you. A save EmuWiz replaces is kept first; you can put it back from the Saves page.",
            );
            egui::ScrollArea::vertical()
                .max_height(420.0)
                .show(ui, |ui| {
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
            cancel = ui.button("Cancel (don't start the game)").clicked();
        });
        if cancel {
            self.save_choice = None;
            self.save_check = None;
            self.pending_play = None;
            self.pending_on_card = false;
            self.play_asked = None;
            self.play_shown_firmware = None;
            return;
        }
        let Some(answer) = answer else { return };
        match answer_beside(&choice.rom, &choice.key, &answer) {
            Ok(_) => {
                let (BesideAnswer::Use(outside) | BesideAnswer::Keep(outside)) = &answer;
                choice.items.retain(|item| &item.outside != outside);
                choice.failure = None;
                choice.focused = false;
                if choice.items.is_empty() {
                    // Every save answered: the waiting Play goes on and starts.
                    let (game, asked) = (choice.game_id, choice.asked);
                    self.save_choice = None;
                    self.save_check = Some(SaveCheck::Clear(game, asked));
                }
                context.request_repaint();
            }
            Err(failure) => {
                choice.failure = Some(format!("{failure} Nothing was started."));
            }
        }
    }
}
