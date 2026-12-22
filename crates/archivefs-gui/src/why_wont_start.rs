//! "Why doesn't this game start?" in plain English, from EmuWiz's own facts.
//!
//! The reasons are not a second list: they are the [`GamerBlocker`] that Play and
//! the game card already show, so the card, Play and Mr Wizzy say the same
//! thing. This turns one blocker into a short answer that names where it came
//! from and points at an existing button. It needs no AI and never acts: the
//! buttons are plain page links the person presses themselves. The optional AI
//! only gets the same sentences as known facts to word (see [`known_facts`]),
//! so it cannot add a cause EmuWiz did not find.
use archivefs_core::facts::{Next, Target};

use crate::launch_readiness_page::{GamerBlocker, GamerBlockerKind};

/// Where a reason came from, shown next to it.
pub(crate) const SOURCE: &str = "EmuWiz's own check of this game";

/// One answer: what is wrong, where that came from, and what the person can press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WhyWontStart {
    pub(crate) heading: String,
    /// One to two plain sentences.
    pub(crate) reason: String,
    pub(crate) source: &'static str,
    /// Existing page buttons only. Empty when the answer is "wait a moment".
    pub(crate) next: Vec<Next>,
}

fn go(label: &str, nav: &str) -> Next {
    Next {
        label: label.to_string(),
        target: Target::Nav(nav.to_string()),
        op: None,
    }
}

/// Plain-English answer for one blocker. The planner's own detail text is kept
/// at the end, so nothing EmuWiz found is lost or reworded into something else.
pub(crate) fn why_wont_start(blocker: &GamerBlocker) -> WhyWontStart {
    let emulator = blocker.emulator.as_deref().unwrap_or("The emulator");
    let (lead, next) = match blocker.kind {
        GamerBlockerKind::CheckingGame => (
            "EmuWiz is still checking this game, so Play is waiting. Try Play again in a moment.".to_string(),
            Vec::new(),
        ),
        GamerBlockerKind::UnknownSystem => (
            "EmuWiz does not know which system this game is for, so it cannot pick an emulator.".to_string(),
            vec![go("Open Detect Systems", "detect-systems")],
        ),
        GamerBlockerKind::ConflictingIdentity => (
            "The evidence about this game points to more than one game, so EmuWiz will not guess.".to_string(),
            vec![go("Open Identify Games", "identify-games")],
        ),
        GamerBlockerKind::ContentNeedsPreparation => (
            "The game's files are not ready to run yet (for example a disc missing a part).".to_string(),
            Vec::new(),
        ),
        GamerBlockerKind::EmulatorNotInstalled => (
            format!("{emulator} is not installed on this computer."),
            vec![go("Open Emulators", "emulators")],
        ),
        GamerBlockerKind::EmulatorSetupIncomplete => (
            format!("{emulator} is installed but still needs something set up (such as a BIOS or keys)."),
            vec![go("Open Emulators", "emulators")],
        ),
        GamerBlockerKind::EmulatorNotChecked => (
            "EmuWiz has not looked at your emulators yet.".to_string(),
            vec![go("Open Emulators", "emulators")],
        ),
        GamerBlockerKind::NoSafeEmulator => (
            "None of your emulators can start this game safely right now.".to_string(),
            vec![go("Open Emulators", "emulators")],
        ),
        GamerBlockerKind::MultipleChoices => (
            "More than one emulator could play this and EmuWiz will not choose for you. Choose one on this game's card.".to_string(),
            Vec::new(),
        ),
        GamerBlockerKind::LaunchPlanInvalid => (
            "EmuWiz could not build a safe way to start this game.".to_string(),
            Vec::new(),
        ),
        GamerBlockerKind::InspectionIncomplete => (
            "The last scan could not finish checking this game's file. A finished rescan clears this.".to_string(),
            vec![go("Open Game Library", "game-library")],
        ),
    };
    let detail = blocker.detail.trim();
    let reason = if detail.is_empty() || lead.contains(detail) {
        lead
    } else {
        format!("{lead} ({detail})")
    };
    WhyWontStart {
        heading: blocker.heading(),
        reason,
        source: SOURCE,
        next,
    }
}

/// The same answer as one known fact for the optional AI prompt (see
/// [`ask_ai::redacted_prompt_with_facts`]). The model may word it; it is told to
/// answer only from it.
pub(crate) fn known_facts(answer: &WhyWontStart) -> Vec<String> {
    vec![format!(
        "{}: {} (source: {})",
        answer.heading, answer.reason, answer.source
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blocker(kind: GamerBlockerKind, emulator: Option<&str>, detail: &str) -> GamerBlocker {
        GamerBlocker {
            kind,
            emulator: emulator.map(str::to_string),
            detail: detail.to_string(),
        }
    }

    #[test]
    fn every_kind_gets_a_plain_answer_with_a_named_source() {
        use GamerBlockerKind::*;
        for kind in [
            CheckingGame,
            UnknownSystem,
            ConflictingIdentity,
            ContentNeedsPreparation,
            EmulatorNotInstalled,
            EmulatorSetupIncomplete,
            EmulatorNotChecked,
            NoSafeEmulator,
            MultipleChoices,
            LaunchPlanInvalid,
            InspectionIncomplete,
        ] {
            let a = why_wont_start(&blocker(kind, Some("DuckStation"), "planner detail"));
            assert!(!a.reason.is_empty() && !a.heading.is_empty(), "{kind:?}");
            assert_eq!(a.source, SOURCE);
            assert!(
                a.reason.contains("planner detail"),
                "the planner's own text is kept: {kind:?}"
            );
        }
    }

    #[test]
    fn an_emulator_problem_names_the_emulator_and_points_at_emulators() {
        let a = why_wont_start(&blocker(
            GamerBlockerKind::EmulatorNotInstalled,
            Some("PCSX2"),
            "",
        ));
        assert!(a.reason.starts_with("PCSX2 is not installed"));
        assert_eq!(a.next.len(), 1);
        assert_eq!(a.next[0].target, Target::Nav("emulators".into()));
        assert_eq!(
            a.next[0].op, None,
            "a link only: it never runs a step by itself"
        );
    }

    #[test]
    fn a_button_goes_where_it_says_and_a_problem_with_no_such_place_has_none() {
        let go_for = |kind| why_wont_start(&blocker(kind, None, "")).next;
        let target = |kind| go_for(kind).first().map(|next| next.target.clone());
        // The place where the system is set, and where identity is reviewed.
        assert_eq!(
            target(GamerBlockerKind::UnknownSystem),
            Some(Target::Nav("detect-systems".into()))
        );
        assert_eq!(
            target(GamerBlockerKind::ConflictingIdentity),
            Some(Target::Nav("identify-games".into()))
        );
        // On the game's own page there is no other place to prepare a disc or
        // to choose the emulator: the card's own button does that.
        assert!(go_for(GamerBlockerKind::ContentNeedsPreparation).is_empty());
        assert!(go_for(GamerBlockerKind::MultipleChoices).is_empty());
        // With no button, the sentence itself says where the choice is made.
        let sentence = why_wont_start(&blocker(GamerBlockerKind::MultipleChoices, None, "")).reason;
        assert!(sentence.contains("on this game's card"), "{sentence}");
    }

    #[test]
    fn checking_never_promises_that_play_starts_by_itself() {
        let a = why_wont_start(&blocker(GamerBlockerKind::CheckingGame, None, ""));
        assert!(!a.reason.contains("by itself"));
        assert!(a.reason.contains("Try Play again"));
    }

    #[test]
    fn waiting_has_no_button_and_the_detail_is_not_repeated() {
        let a = why_wont_start(&blocker(GamerBlockerKind::CheckingGame, None, ""));
        assert!(a.next.is_empty());
        assert!(!a.reason.contains('('));
    }

    #[test]
    fn the_ai_gets_the_same_sentence_as_a_known_fact() {
        let a = why_wont_start(&blocker(GamerBlockerKind::UnknownSystem, None, "no header"));
        let facts = known_facts(&a);
        assert_eq!(facts.len(), 1);
        assert!(facts[0].contains(&a.reason) && facts[0].contains(SOURCE));
    }
}
