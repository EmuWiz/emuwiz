//! Shared presentation for the Advanced Cheat Assistant: the three modes, the
//! step chips, the temporary-test banner and the support chip. These pieces
//! carry no cheat logic; the walk-through screens call them and EXCALIBUR's
//! Finder facade supplies the data. Features that are not built yet are
//! marked "coming" and are never offered as working.
#![allow(dead_code)]

use eframe::egui;

use super::routes::{Route, Section};
use crate::ui::page_kit::{self, Chip};

/// How much the person wants to see.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mode {
    /// Pick a goal; Mr Wizzy asks one question at a time. No addresses.
    Beginner,
    /// The same walk-through, plus the ranked short list.
    #[default]
    Guided,
    /// Search types, widths and snapshots behind Advanced.
    Advanced,
}

impl Mode {
    pub(super) const ALL: [Mode; 3] = [Mode::Beginner, Mode::Guided, Mode::Advanced];

    pub(super) fn label(self) -> &'static str {
        match self {
            Mode::Beginner => "Beginner",
            Mode::Guided => "Guided",
            Mode::Advanced => "Advanced",
        }
    }

    pub(super) fn blurb(self) -> &'static str {
        match self {
            Mode::Beginner => "Pick what you want; Mr Wizzy asks one question at a time.",
            Mode::Guided => "The same steps, with the best candidates shown.",
            Mode::Advanced => "Choose the search type and value size yourself.",
        }
    }

    /// Whether raw addresses and values may be shown.
    pub(super) fn shows_addresses(self) -> bool {
        self == Mode::Advanced
    }
}

/// Where the search stands, as one chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Searching,
    Candidates(usize),
    TestingTemporarily,
    Saved,
}

pub(super) fn stage_chip(stage: &Stage) -> (String, Chip) {
    match stage {
        Stage::Searching => ("Searching".into(), Chip::Neutral),
        Stage::Candidates(1) => ("1 candidate".into(), Chip::Attention),
        Stage::Candidates(n) => (format!("{n} candidates"), Chip::Attention),
        Stage::TestingTemporarily => ("Testing (temporary)".into(), Chip::Attention),
        Stage::Saved => ("Saved".into(), Chip::Good),
    }
}

/// "Step 3 of about 6".
pub(super) fn step_line(step: usize, of: usize) -> String {
    format!("Step {step} of about {of}")
}

/// How the chosen emulator treats cheats here. Anything without a record is
/// "not known yet", never a guess.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Works {
    Yes,
    NotKnown,
    No,
}

pub(super) fn support_chip(works: Works) -> (&'static str, Chip) {
    match works {
        Works::Yes => ("Works here", Chip::Good),
        Works::NotKnown => ("Not known yet", Chip::Neutral),
        Works::No => ("Not supported", Chip::Problem),
    }
}

pub(super) const TEMPORARY_BANNER: &str =
    "This is a temporary test. Nothing is saved. Press Restore to put the game back.";

pub(super) const CONFIRM_WRITE: &str = "EmuWiz will change a value in the running game (offline games only). You can restore it. Continue?";

/// The one reason shown when a step button cannot be used yet.
pub(super) const START_FIRST: &str = "Start the game in a supported emulator first.";

/// Features that are planned but not built; shown as "coming", never working.
pub(super) fn coming(feature: &str) -> String {
    format!("{feature}: coming")
}

/// The banner with an always-enabled Restore; returns whether Restore was
/// pressed.
pub(super) fn temporary_banner(ui: &mut egui::Ui) -> bool {
    let mut restore = false;
    ui.group(|ui| {
        ui.label(TEMPORARY_BANNER);
        if page_kit::primary_button(ui, "Restore").clicked() {
            restore = true;
        }
    });
    restore
}

/// The mode selector. Returns the new mode when changed.
pub(super) fn mode_selector(ui: &mut egui::Ui, current: Mode) -> Option<Mode> {
    let mut chosen = None;
    ui.horizontal(|ui| {
        for mode in Mode::ALL {
            if ui
                .selectable_label(current == mode, mode.label())
                .on_hover_text(mode.blurb())
                .clicked()
                && mode != current
            {
                chosen = Some(mode);
            }
        }
    });
    chosen
}

/// The route an assistant action id opens, from the facts layer. `None` for
/// an id this app does not support, so nothing is guessed.
pub(super) fn action_route(id: &str, game: Option<i64>) -> Option<Route> {
    match id {
        // Guided starts the walk-through on the selected game; with none
        // selected, the Cheats Centre explains what to pick.
        "start-guided-cheat-search" | "open-cheat-finder" => Some(match game {
            Some(game) => Route::CheatFinder(game),
            None => Route::Section(Section::CheatsMods),
        }),
        "check-emulator-updates" => Some(Route::Section(Section::EmulatorsFamily)),
        "open-ask-ai-setup" => Some(Route::Section(Section::Settings)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_default_to_guided_and_only_advanced_shows_addresses() {
        assert_eq!(Mode::default(), Mode::Guided);
        assert!(Mode::Advanced.shows_addresses());
        assert!(!Mode::Beginner.shows_addresses());
        assert!(!Mode::Guided.shows_addresses());
    }

    #[test]
    fn chips_never_claim_support_without_a_record() {
        assert_eq!(support_chip(Works::NotKnown).0, "Not known yet");
        assert_eq!(support_chip(Works::Yes).1, Chip::Good);
        assert_eq!(stage_chip(&Stage::Candidates(1)).0, "1 candidate");
        assert_eq!(stage_chip(&Stage::Candidates(7)).0, "7 candidates");
        assert_eq!(step_line(3, 6), "Step 3 of about 6");
        assert_eq!(coming("Pointer scanning"), "Pointer scanning: coming");
    }

    #[test]
    fn action_ids_open_real_pages_and_unknown_ids_open_nothing() {
        assert_eq!(
            action_route("start-guided-cheat-search", Some(7)),
            Some(Route::CheatFinder(7))
        );
        assert_eq!(
            action_route("open-cheat-finder", None),
            Some(Route::Section(Section::CheatsMods))
        );
        assert_eq!(
            action_route("check-emulator-updates", None),
            Some(Route::Section(Section::EmulatorsFamily))
        );
        assert_eq!(action_route("delete-everything", None), None);
    }
}
