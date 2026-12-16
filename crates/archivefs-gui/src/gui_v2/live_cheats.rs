//! The switches for a running game's cheats: one block, drawn by whichever
//! page shows that game's cheats while RetroArch runs it. It only shows the
//! state it is given and says what was pressed; the work happens on
//! `launch::cheat_runtime_retroarch::live`'s own thread.
//!
//! Call: `live_cheats::show_running(ui, controls)` with
//! `RetroArchLaunch::live_cheats_for_content(path)`, and give
//! [`Shown::Restart`]'s cheat to `RetroArchLaunch::restart_without`.
//!
//! "Off" is said only when RetroArch confirmed it (owner 2026-12-13). When
//! the switch does not work, or nobody can tell, the way out is a restart
//! without the cheat: by hand for now, see [`RESTART_OFFERED`].

use archivefs_core::launch::cheat_runtime_retroarch::live::{LiveControls, LiveRequest, LiveState};
use eframe::egui;
use std::time::Duration;

use crate::ui::page_kit::{self, Chip};

/// Always shown with the switches.
pub(crate) const NOT_UNDONE: &str =
    "Switching a cheat off stops it. What it already changed in the game stays changed.";
/// Shown until the first cheat is used, when the person's settings ask for
/// hardcore achievements.
const ENDS_HARDCORE: &str = "Switching a cheat on ends hardcore achievements for this session.";
/// Off until a restart is proved to keep a newer in-game save, the place in
/// the game and the other cheats (owner 2026-12-13; Gambatte puts an older
/// battery save back when a state is loaded).
const RESTART_OFFERED: bool = false;
const BY_HAND: &str = "To be rid of it, save in the game, close RetroArch as usual and play again without this cheat.";
const LOST: &str = "EmuWiz lost contact with the game, so it cannot tell whether this is on.";
const RESTART: &str = "Restart without it";
const RESTART_WORDS: &str = "The game closes normally and starts again without this cheat. Save in \
    the game first: anything since your last save is lost. No save state is loaded or changed. A \
    save state you made while the cheat was on can still hold what it changed.";

/// What [`show_running`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    /// No game is running with cheats that can be switched; nothing drawn.
    Nothing,
    Switches,
    /// The person confirmed a restart without this cheat (a library id).
    Restart(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Pressed {
    Switch(LiveRequest),
    Restart(String),
}

/// Draws the switches and passes on what was pressed.
pub(crate) fn show_running(ui: &mut egui::Ui, controls: Option<&LiveControls>) -> Shown {
    let Some(controls) = controls else {
        return Shown::Nothing;
    };
    let states = controls.states();
    if states.is_empty() {
        return Shown::Nothing;
    }
    ui.strong("Cheats in the game you are playing");
    ui.add_space(4.0);
    if controls.ends_hardcore() {
        ui.label(egui::RichText::new(ENDS_HARDCORE).size(page_kit::SMALL));
    }
    let pressed = show(ui, &states);
    let waiting = pressed.is_some() || states.iter().any(|s| s.changing);
    // The answer comes from the game, not from a click or a key press.
    ui.ctx()
        .request_repaint_after(Duration::from_millis(if waiting { 100 } else { 1000 }));
    match pressed {
        Some(Pressed::Restart(id)) => return Shown::Restart(id),
        Some(Pressed::Switch(request)) => controls.request(request),
        None => {}
    }
    Shown::Switches
}

/// What a cheat's chip says. "On" only when the running game confirmed it.
fn chip(state: &LiveState) -> (&'static str, Chip) {
    if state.unknown {
        ("Not known", Chip::Attention)
    } else if state.changing {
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

/// True for a code that changes how a game looks or how fast it runs
/// (widescreen, resolution, frame rate, textures) rather than how it plays.
/// Judged from the name alone, so it is shown as a hint, never as a promise.
pub(crate) fn looks_or_speed(name: &str) -> bool {
    let name = name.to_lowercase();
    [
        "widescreen",
        "16:9",
        "21:9",
        "aspect",
        "resolution",
        "60fps",
        "60 fps",
        "30fps",
        "fps",
        "frame rate",
        "framerate",
        "anti-alias",
        "antialias",
        "texture",
        "hd ",
        "no blur",
        "no fog",
        "draw distance",
        "fov",
    ]
    .iter()
    .any(|word| name.contains(word))
}

/// The small chip that says so, next to a code's name.
pub(crate) fn looks_or_speed_chip(ui: &mut egui::Ui, name: &str) {
    if looks_or_speed(name) {
        page_kit::status_chip(ui, "Looks & speed", Chip::Neutral);
    }
}

/// A restart is offered where the switch cannot do it: the cheat may be on
/// and would not go off, or nobody can tell.
fn needs_restart(state: &LiveState) -> bool {
    state.unknown || (state.on && state.problem.is_some() && !state.changing)
}

/// One row per cheat; returns the button pressed, if any.
pub(crate) fn show(ui: &mut egui::Ui, states: &[LiveState]) -> Option<Pressed> {
    let mut pressed = None;
    for (index, state) in states.iter().enumerate() {
        page_kit::card_frame(ui, |ui| {
            let asked = ui.id().with(("restart without", &state.id));
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(&state.name)
                        .size(page_kit::BODY)
                        .strong(),
                );
                looks_or_speed_chip(ui, &state.name);
                let (words, kind) = chip(state);
                // A one-time cheat is never "off": it is there to be used.
                if !state.once || state.changing || state.unknown || state.problem.is_some() {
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
                if !state.unknown {
                    ui.add_enabled_ui(!state.changing, |ui| {
                        if page_kit::secondary_button(ui, label).clicked() {
                            pressed = Some(Pressed::Switch(request));
                        }
                    });
                }
                if RESTART_OFFERED
                    && needs_restart(state)
                    && page_kit::secondary_button(ui, RESTART).clicked()
                {
                    ui.data_mut(|d| d.insert_temp(asked, true));
                }
            });
            let note = match &state.problem {
                _ if state.unknown => Some(LOST),
                Some(why) => Some(why.as_str()),
                None if state.changing => {
                    Some("Waiting for the game. If it is paused, go back to it.")
                }
                None => None,
            };
            if let Some(note) = note {
                ui.label(egui::RichText::new(note).size(page_kit::SMALL));
            }
            if needs_restart(state) && !RESTART_OFFERED {
                ui.label(egui::RichText::new(BY_HAND).size(page_kit::SMALL));
            }
            if RESTART_OFFERED
                && needs_restart(state)
                && ui.data(|d| d.get_temp(asked)).unwrap_or(false)
            {
                ui.label(egui::RichText::new(RESTART_WORDS).size(page_kit::SMALL));
                ui.horizontal_wrapped(|ui| {
                    if page_kit::secondary_button(ui, "Close and restart now").clicked() {
                        pressed = Some(Pressed::Restart(state.id.clone()));
                        ui.data_mut(|d| d.insert_temp(asked, false));
                    }
                    if page_kit::secondary_button(ui, "Keep playing").clicked() {
                        ui.data_mut(|d| d.insert_temp(asked, false));
                    }
                });
            }
        });
        ui.add_space(8.0);
    }
    if !states.is_empty() {
        ui.label(egui::RichText::new(NOT_UNDONE).size(page_kit::SMALL));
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
    fn a_cheat_nobody_can_vouch_for_is_never_called_off() {
        let mut lost = state("Nine lives");
        lost.unknown = true;
        let all = words(&[lost.clone()]);
        assert!(all.iter().any(|w| w == "Not known"), "{all:?}");
        assert!(
            all.iter()
                .any(|w| w == if RESTART_OFFERED { RESTART } else { BY_HAND })
        );
        for never in ["On", "Off", "Switch on", "Switch off"] {
            assert!(!all.iter().any(|w| w == never), "{never}: {all:?}");
        }
        // A switch that works offers no restart; one that failed does.
        let mut on = state("Nine bombs");
        on.on = true;
        assert!(!needs_restart(&on));
        assert!(words(&[on.clone()]).iter().any(|w| w == NOT_UNDONE));
        on.problem = Some("no".into());
        assert!(needs_restart(&on));
        // Not on, and the game did not keep it: there is nothing to remove.
        on.on = false;
        assert!(!needs_restart(&on));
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
                // The panel itself fills its room, so compare, not zero.
                let before = ui.cursor();
                assert_eq!(show_running(ui, None), Shown::Nothing);
                assert_eq!(ui.cursor(), before);
            });
        });
    }
}

#[cfg(test)]
mod looks_or_speed_tests {
    use super::looks_or_speed;

    #[test]
    fn widescreen_and_speed_codes_are_told_apart_from_gameplay_codes() {
        for name in [
            "16:9 Widescreen",
            "60 FPS Patch",
            "Internal Resolution 2x",
            "HD Textures",
            "Wider FOV",
        ] {
            assert!(looks_or_speed(name), "{name}");
        }
        for name in [
            "Infinite Lives",
            "Max Money",
            "Have All Weapons",
            "Unlock All Levels",
            "Moon Jump",
        ] {
            assert!(!looks_or_speed(name), "{name}");
        }
    }
}
