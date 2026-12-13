//! The switches for a running game's cheats: one block, drawn by whichever
//! page shows that game's cheats while RetroArch runs it. It only shows the
//! state it is given and says what was pressed; the work happens on
//! `launch::cheat_runtime_retroarch::live`'s own thread.
//!
//! Call: `live_cheats::show_running(ui, controls)` with
//! `RetroArchLaunch::live_cheats_for(request)`.

use archivefs_core::launch::cheat_runtime_retroarch::live::{LiveControls, LiveRequest, LiveState};
use eframe::egui;
use std::time::Duration;

use crate::ui::page_kit::{self, Chip};

/// Draws the switches and passes on what was pressed. `false`: there are
/// none (no session, or it has ended) and nothing was drawn.
pub(crate) fn show_running(ui: &mut egui::Ui, controls: Option<&LiveControls>) -> bool {
    let Some(states) = controls.and_then(LiveControls::states) else {
        return false;
    };
    if states.is_empty() {
        return false;
    }
    let pressed = show(ui, &states);
    if let (Some(request), Some(controls)) = (pressed, controls) {
        controls.request(request);
    }
    // The answer comes from the game, not from a click or a key press.
    let waiting = pressed.is_some() || states.iter().any(|s| s.changing);
    ui.ctx()
        .request_repaint_after(Duration::from_millis(if waiting { 100 } else { 1000 }));
    true
}

/// What a cheat's chip says. "On" only when the running game confirmed it.
fn chip(state: &LiveState) -> (&'static str, Chip) {
    if state.changing {
        ("Changing\u{2026}", Chip::Neutral)
    } else if state.problem.is_some() {
        (
            if state.on { "Still on" } else { "Not on" },
            Chip::Attention,
        )
    } else if state.on {
        ("On", Chip::Good)
    } else {
        ("Off", Chip::Neutral)
    }
}

/// The button of one cheat, and what it asks for.
fn action(index: usize, state: &LiveState) -> (&'static str, LiveRequest) {
    if state.once && !state.on {
        ("Use once", LiveRequest::Once(index))
    } else if state.on {
        ("Switch off", LiveRequest::Off(index))
    } else {
        ("Switch on", LiveRequest::On(index))
    }
}

/// One row per cheat; returns the button pressed, if any.
pub(crate) fn show(ui: &mut egui::Ui, states: &[LiveState]) -> Option<LiveRequest> {
    let mut pressed = None;
    for (index, state) in states.iter().enumerate() {
        page_kit::card_frame(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(&state.name)
                        .size(page_kit::BODY)
                        .strong(),
                );
                let (words, kind) = chip(state);
                // A one-time cheat is never "off": it is there to be used.
                if !state.once || state.changing || state.problem.is_some() {
                    page_kit::status_chip(ui, words, kind);
                }
                if state.used > 0 && !state.changing {
                    let times = match state.used {
                        1 => "Used once".to_string(),
                        n => format!("Used {n} times"),
                    };
                    page_kit::status_chip(ui, &times, Chip::Good);
                }
                let (label, request) = action(index, state);
                ui.add_enabled_ui(!state.changing, |ui| {
                    if page_kit::secondary_button(ui, label).clicked() {
                        pressed = Some(request);
                    }
                });
            });
            let note = match &state.problem {
                Some(why) => Some(why.as_str()),
                None if state.changing => {
                    Some("Waiting for the game. If it is paused, go back to it.")
                }
                None => None,
            };
            if let Some(note) = note {
                ui.label(egui::RichText::new(note).size(page_kit::SMALL));
            }
        });
        ui.add_space(8.0);
    }
    pressed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(name: &str) -> LiveState {
        LiveState {
            name: name.into(),
            ..LiveState::default()
        }
    }

    /// Every word drawn in one frame, at 150% in a narrow window.
    fn words(states: &[LiveState]) -> Vec<String> {
        fn collect(shape: &egui::epaint::Shape, out: &mut Vec<String>) {
            match shape {
                egui::epaint::Shape::Text(t) => out.push(t.galley.text().to_string()),
                egui::epaint::Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        let context = egui::Context::default();
        context.set_zoom_factor(1.5);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(420.0, 800.0),
            )),
            ..egui::RawInput::default()
        };
        let output = context.run(input, |context| {
            egui::CentralPanel::default().show(context, |ui| {
                assert_eq!(show(ui, states), None, "nothing was pressed");
                assert!(ui.min_rect().right() <= ui.max_rect().right() + 1.0);
            });
        });
        let mut out = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut out);
        }
        out
    }

    #[test]
    fn each_state_says_what_the_running_game_confirmed() {
        let mut on = state("Nine lives");
        on.on = true;
        let off = state("Nine bombs");
        let mut changing = state("Big score");
        changing.changing = true;
        let mut stuck = state("Full health");
        stuck.on = true;
        stuck.problem = Some("Close the menu and try again.".into());
        let all = words(&[on, off, changing, stuck]);
        for want in [
            "Nine lives",
            "On",
            "Switch off",
            "Off",
            "Switch on",
            "Changing\u{2026}",
            "Still on",
            "Close the menu and try again.",
        ] {
            assert!(all.iter().any(|w| w == want), "{want}: {all:?}");
        }
        assert_eq!(all.iter().filter(|w| *w == "On").count(), 1);
    }

    #[test]
    fn a_one_time_cheat_has_a_button_not_a_switch() {
        let mut once = state("All weapons");
        once.once = true;
        assert_eq!(action(3, &once), ("Use once", LiveRequest::Once(3)));
        assert!(!words(&[once.clone()]).iter().any(|w| w == "Off"));
        once.used = 2;
        assert!(words(&[once]).iter().any(|w| w == "Used 2 times"));
    }

    #[test]
    fn nothing_is_drawn_without_a_running_session() {
        let context = egui::Context::default();
        let _ = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                assert!(!show_running(ui, None));
                assert_eq!(ui.min_rect().height(), 0.0);
            });
        });
    }
}
