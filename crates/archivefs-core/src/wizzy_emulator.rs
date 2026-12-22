//! Mr Wizzy's "Which emulator should I use?" wording for a game.
//!
//! Pure text over the one shared answer, [`PlayInstallation`], which names the
//! exact installation Play starts (PANTHEON owns it). Nothing here chooses an
//! installation, falls back to another copy, or reads the disk: the answer is
//! worked out on a worker, held, and drawn from. Words are plain and technical
//! reasons and paths are kept apart under `details`; the only button the caller
//! adds opens the same page the launch card points to.

use crate::launch::LaunchTarget;
use crate::launch::play_installation::{InstallKind, PlayInstallation};

/// What the candidate Play picks says for certain, before the shared answer
/// names the exact copy: the emulator and, for RetroArch, the core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub emulator: String,
    pub core: Option<String>,
}

/// The route named by the candidate's own target (never guessed). `name`
/// turns an adapter id into the words the person sees.
#[must_use]
pub fn route_of(target: &LaunchTarget, name: impl Fn(&str) -> String) -> Route {
    match target {
        LaunchTarget::Standalone { adapter_id, .. } => Route {
            emulator: name(adapter_id),
            core: None,
        },
        LaunchTarget::RetroArchCore { core_stem, .. } => Route {
            emulator: "RetroArch".into(),
            core: Some(core_stem.trim_end_matches("_libretro").to_string()),
        },
    }
}

/// What is known about the answer for this game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held<'a> {
    /// Not worked out yet (no launch check drawn yet, or the worker is still
    /// running). Never reads as "nothing is installed".
    NotChecked,
    /// Play will ask, because the only tie is between cores or copies of one
    /// kind and nothing is chosen.
    PlayWillAsk,
    /// This kind of game starts some other way than the shared answer covers.
    NotCovered,
    /// Play does not start this game now: the launch card's own words
    /// (nothing installed, all blocked, a chosen emulator gone, a choice to
    /// make, an unreachable source...).
    Card {
        headline: &'a str,
        explanation: &'a str,
        button: Option<Button>,
    },
    /// The worker has not answered for a few seconds.
    Slow,
    /// The shared answer does not name the exact copy for this emulator yet,
    /// but the candidate Play picks names the emulator (and core).
    Route(&'a Route),
    Answer(&'a PlayInstallation),
}

/// Which button helps; the page opens the same page as the launch card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// Nothing usable is set up: open Emulator Setup.
    SetUp,
    /// There is a choice to make or remake.
    Choose,
}

/// The words. `details` holds the technical reasons and paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmulatorText {
    pub headline: String,
    pub lines: Vec<String>,
    pub details: Vec<String>,
    pub button: Option<Button>,
}

fn text(headline: impl Into<String>, lines: Vec<String>, button: Option<Button>) -> EmulatorText {
    EmulatorText {
        headline: headline.into(),
        lines,
        details: Vec::new(),
        button,
    }
}

/// The copy's name without a path in front: a portable copy is named
/// "PCSX2, portable (/some/folder)"; the folder belongs under Details.
#[must_use]
pub fn short_name(facts: &crate::launch::play_installation::PlayInstallationFacts) -> String {
    match (&facts.kind, facts.display_name.rfind(" (")) {
        (InstallKind::Portable, Some(at)) => facts.display_name[..at].to_string(),
        _ => facts.display_name.clone(),
    }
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
pub fn emulator_text(held: &Held<'_>, name: impl Fn(&str) -> String) -> EmulatorText {
    match held {
        Held::NotChecked => text(
            "I have not checked yet which emulator Play will use.",
            vec!["It is worked out when this game's launch check finishes.".into()],
            None,
        ),
        Held::Slow => text(
            "This is taking longer than usual, probably because a drive isn't answering.",
            vec!["The answer appears here when it arrives.".into()],
            None,
        ),
        Held::Card {
            headline,
            explanation,
            button,
        } => text(
            format!(
                "Play will not start this game yet: {}",
                headline.trim_end_matches('.')
            ),
            vec![explanation.trim().to_string()],
            *button,
        ),
        Held::Route(route) => {
            let name = match &route.core {
                Some(core) => format!("{} with the {core} core", route.emulator),
                None => route.emulator.clone(),
            };
            text(
                format!("Play uses {name} for this game."),
                vec![format!(
                    "I cannot tell yet which {} copy, if you have more than one.",
                    route.emulator
                )],
                Some(Button::SetUp),
            )
        }
        Held::NotCovered => text(
            "I cannot tell yet which emulator Play will use for this game.",
            vec!["The game's launch check shows what it will start.".into()],
            None,
        ),
        Held::PlayWillAsk => text(
            "Play will ask which emulator to use for this game.",
            vec!["More than one could start it and none is chosen yet.".into()],
            Some(Button::Choose),
        ),
        Held::Answer(PlayInstallation::Exact(facts)) => {
            let mut out = text(
                format!("Play starts {} for this game.", short_name(facts)),
                vec![format!("It is {}.", kind_word(&facts.kind))],
                Some(Button::SetUp),
            );
            out.details = vec![
                format!("Program: {}", facts.program.display()),
                format!("Settings: {}", facts.settings_folder.display()),
            ];
            if let Some(core) = &facts.core {
                out.details.push(format!("RetroArch core: {core}"));
            }
            out
        }
        Held::Answer(PlayInstallation::Ambiguous { emulator, reason }) => {
            let mut out = text(
                format!(
                    "More than one {} is set up and none is chosen for Play.",
                    name(emulator)
                ),
                vec!["Choose the one Play uses in Emulator Setup. I will not guess.".into()],
                Some(Button::Choose),
            );
            out.details = vec![reason.trim().to_string()];
            out
        }
        Held::Answer(PlayInstallation::Gone { emulator, what }) => {
            let mut out = text(
                format!("The {} Play would start cannot be used.", name(emulator)),
                vec![
                    "Play will not start another copy instead. Choose again in Emulator Setup."
                        .into(),
                ],
                Some(Button::Choose),
            );
            out.details = vec![what.trim().to_string()];
            out
        }
        Held::Answer(PlayInstallation::NotYetShared { emulator }) => text(
            format!("I cannot tell yet which {} Play will use.", name(emulator)),
            vec!["Emulator Setup shows what is set up for it.".into()],
            Some(Button::SetUp),
        ),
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
        let text = emulator_text(&Held::NotChecked, str::to_string);
        assert!(text.headline.contains("not checked yet"));
        assert!(!all_text(&text).contains("installed"));
        assert!(text.button.is_none());
    }

    #[test]
    fn a_retroarch_route_names_the_core_and_not_a_copy() {
        let route = route_of(
            &LaunchTarget::RetroArchCore {
                profile: crate::emulator_environment::retroarch::ProfileRef {
                    profile_kind: crate::emulator_environment::retroarch::ProfileKind::Native,
                    scope: crate::emulator_environment::retroarch::ProfileScope::User,
                },
                core_stem: "mesen_libretro".into(),
                platform_id: "nes",
            },
            str::to_string,
        );
        assert_eq!(route.core.as_deref(), Some("mesen"));
        let text = emulator_text(&Held::Route(&route), str::to_string);
        assert_eq!(
            text.headline,
            "Play uses RetroArch with the mesen core for this game."
        );
        assert!(text.lines[0].contains("which RetroArch copy"));
    }

    #[test]
    fn a_standalone_route_uses_the_given_human_name() {
        let route = Route {
            emulator: "Dolphin".into(),
            core: None,
        };
        assert_eq!(
            emulator_text(&Held::Route(&route), str::to_string).headline,
            "Play uses Dolphin for this game."
        );
    }

    #[test]
    fn the_cards_own_refusal_is_repeated_never_an_emulator_name() {
        let held = Held::Card {
            headline: "No emulator is ready for this game.",
            explanation: "Nothing that can start it is installed.",
            button: Some(Button::SetUp),
        };
        let out = emulator_text(&held, str::to_string);
        assert!(out.headline.contains("will not start this game yet"));
        assert!(out.headline.contains("No emulator is ready for this game"));
        assert!(!out.headline.contains("Play uses") && !out.headline.contains("Play starts"));
        assert_eq!(out.button, Some(Button::SetUp));
    }

    #[test]
    fn a_slow_answer_says_so_instead_of_not_checked_forever() {
        let out = emulator_text(&Held::Slow, str::to_string);
        assert!(out.headline.contains("taking longer"));
        assert!(out.button.is_none());
    }

    #[test]
    fn a_kind_of_game_the_shared_answer_does_not_cover_is_not_guessed() {
        let out = emulator_text(&Held::NotCovered, str::to_string);
        assert!(out.headline.contains("cannot tell yet"));
        assert!(out.button.is_none());
    }

    #[test]
    fn play_will_ask_names_no_copy_and_points_to_choosing() {
        let out = emulator_text(&Held::PlayWillAsk, str::to_string);
        assert!(out.headline.contains("will ask"));
        assert_eq!(out.button, Some(Button::Choose));
    }

    #[test]
    fn several_copies_and_no_choice_say_choose_and_never_name_one() {
        let answer = PlayInstallation::Ambiguous {
            emulator: "PCSX2".into(),
            reason: "Two copies are set up.".into(),
        };
        let out = emulator_text(&Held::Answer(&answer), str::to_string);
        let all = all_text(&out);
        assert!(all.contains("choose the one play uses in emulator setup"));
        assert!(all.contains("will not guess"));
        assert!(!all.contains("flatpak"));
        assert_eq!(out.button, Some(Button::Choose));
        assert_eq!(out.details, vec!["Two copies are set up.".to_string()]);
    }

    #[test]
    fn a_gone_copy_says_no_other_copy_is_used_and_keeps_the_reason_under_details() {
        let answer = PlayInstallation::Gone {
            emulator: "PCSX2".into(),
            what: "The program you chose is missing.".into(),
        };
        let out = emulator_text(&Held::Answer(&answer), str::to_string);
        assert!(all_text(&out).contains("will not start another copy"));
        assert!(!all_text(&out).contains("program you chose"));
        assert_eq!(out.details.len(), 1);
    }

    #[test]
    fn an_emulator_the_shared_answer_does_not_cover_yet_is_not_guessed() {
        let answer = PlayInstallation::NotYetShared {
            emulator: "dolphin".into(),
        };
        let out = emulator_text(&Held::Answer(&answer), str::to_string);
        assert!(out.headline.contains("cannot tell yet"));
    }

    #[test]
    fn ambiguous_and_gone_use_the_given_human_name() {
        let ambiguous = PlayInstallation::Ambiguous {
            emulator: "pcsx2".into(),
            reason: "x".into(),
        };
        let out = emulator_text(&Held::Answer(&ambiguous), |id| id.to_uppercase());
        assert!(out.headline.contains("More than one PCSX2"));
        let gone = PlayInstallation::Gone {
            emulator: "pcsx2".into(),
            what: "x".into(),
        };
        let out = emulator_text(&Held::Answer(&gone), |id| id.to_uppercase());
        assert!(out.headline.contains("The PCSX2 Play"));
    }
}
