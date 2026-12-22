//! Mr Wizzy's "Which emulator should I use?" wording for a game.
//!
//! Pure text over the one shared answer, [`PlayInstallation`], which names the
//! exact installation Play starts (PANTHEON owns it). Nothing here chooses an
//! installation, falls back to another copy, or reads the disk: the answer is
//! worked out on a worker, held, and drawn from. Words are plain; the only
//! button the caller adds is the one that opens Emulator Setup.

use crate::launch::play_installation::{InstallKind, PlayInstallation};

/// What is known about the answer for this game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held<'a> {
    /// Not worked out yet (no environment snapshot, or the worker is still
    /// running). Never reads as "nothing is installed".
    NotChecked,
    /// Play has no single launch choice for this game and will ask.
    PlayWillAsk,
    /// This kind of game starts some other way than the shared answer covers.
    NotCovered,
    Answer(&'a PlayInstallation),
}

/// The words, with a flag saying whether the Emulator Setup button helps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmulatorText {
    pub headline: String,
    pub lines: Vec<String>,
    pub offer_setup: bool,
}

fn kind_word(kind: &InstallKind) -> &'static str {
    match kind {
        InstallKind::Native => "installed on this computer",
        InstallKind::AppImage => "an AppImage",
        InstallKind::Portable => "a portable copy",
        InstallKind::Flatpak { .. } => "a Flatpak",
    }
}

#[must_use]
pub fn emulator_text(held: &Held<'_>) -> EmulatorText {
    match held {
        Held::NotChecked => EmulatorText {
            headline: "I have not checked yet which emulator Play will use.".into(),
            lines: vec!["It is worked out when this game's launch check finishes.".into()],
            offer_setup: false,
        },
        Held::NotCovered => EmulatorText {
            headline: "I cannot tell yet which emulator Play will use for this game.".into(),
            lines: vec!["The game's launch check shows what it will start.".into()],
            offer_setup: false,
        },
        Held::PlayWillAsk => EmulatorText {
            headline: "Play will ask which emulator to use for this game.".into(),
            lines: vec!["More than one could start it and none is chosen yet.".into()],
            offer_setup: true,
        },
        Held::Answer(PlayInstallation::Exact(facts)) => {
            let mut lines = vec![
                format!("It is {}.", kind_word(&facts.kind)),
                format!("Program: {}", facts.program.display()),
                format!("Settings: {}", facts.settings_folder.display()),
            ];
            if let Some(core) = &facts.core {
                lines.push(format!("RetroArch core: {core}"));
            }
            EmulatorText {
                headline: format!("Play starts {} for this game.", facts.display_name),
                lines,
                offer_setup: true,
            }
        }
        Held::Answer(PlayInstallation::Ambiguous { emulator, reason }) => EmulatorText {
            headline: format!("More than one {emulator} is set up and none is chosen for Play."),
            lines: vec![
                reason.trim().to_string(),
                "Choose the one Play uses in Emulator Setup. I will not guess.".into(),
            ],
            offer_setup: true,
        },
        Held::Answer(PlayInstallation::Gone { emulator, what }) => EmulatorText {
            headline: format!("The {emulator} Play would start cannot be used."),
            lines: vec![
                what.trim().to_string(),
                "Play will not start another copy instead. Choose again in Emulator Setup.".into(),
            ],
            offer_setup: true,
        },
        Held::Answer(PlayInstallation::NotYetShared { emulator }) => EmulatorText {
            headline: format!("I cannot tell yet which {emulator} Play will use."),
            lines: vec!["Emulator Setup shows what is set up for it.".into()],
            offer_setup: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_text(text: &EmulatorText) -> String {
        format!("{} {}", text.headline, text.lines.join(" ")).to_lowercase()
    }

    #[test]
    fn not_checked_never_says_nothing_is_installed() {
        let text = emulator_text(&Held::NotChecked);
        assert!(text.headline.contains("not checked yet"));
        assert!(!all_text(&text).contains("installed"));
        assert!(!text.offer_setup);
    }

    #[test]
    fn a_kind_of_game_the_shared_answer_does_not_cover_is_not_guessed() {
        let text = emulator_text(&Held::NotCovered);
        assert!(text.headline.contains("cannot tell yet"));
        assert!(!text.offer_setup);
    }

    #[test]
    fn play_will_ask_names_no_copy() {
        let text = emulator_text(&Held::PlayWillAsk);
        assert!(text.headline.contains("will ask"));
        assert!(text.offer_setup);
    }

    #[test]
    fn several_copies_and_no_choice_say_choose_and_never_name_one() {
        let answer = PlayInstallation::Ambiguous {
            emulator: "PCSX2".into(),
            reason: "Two copies are set up.".into(),
        };
        let text = emulator_text(&Held::Answer(&answer));
        let all = all_text(&text);
        assert!(all.contains("choose the one play uses in emulator setup"));
        assert!(all.contains("will not guess"));
        assert!(!all.contains("flatpak"));
    }

    #[test]
    fn a_gone_copy_says_no_other_copy_is_used() {
        let answer = PlayInstallation::Gone {
            emulator: "PCSX2".into(),
            what: "The program you chose is missing.".into(),
        };
        let text = emulator_text(&Held::Answer(&answer));
        assert!(all_text(&text).contains("will not start another copy"));
    }

    #[test]
    fn an_emulator_the_shared_answer_does_not_cover_yet_is_not_guessed() {
        let answer = PlayInstallation::NotYetShared {
            emulator: "dolphin".into(),
        };
        let text = emulator_text(&Held::Answer(&answer));
        assert!(text.headline.contains("cannot tell yet"));
    }
}
