//! Mr Wizzy's "Where are my saves?" wording. Pure text over plain values, so
//! it can be tested without a library or a disk. The values come from
//! CHRONOS's `save_library::where_are_saves` (held data, never a disk scan);
//! this module owns only what the person reads.
//!
//! Honest wording: a save is "found" only when its link to the game is
//! confirmed or likely. An unknown link is described as something EmuWiz saw,
//! never as this game's save. Nothing here tells the person to move, rename or
//! reorganise anything.

use crate::save_library::by_game::{Certainty, SavesAnswer};

/// What the person is told, and whether the Saves page is the next step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavesText {
    pub headline: String,
    pub lines: Vec<String>,
    /// Offer a button to the Saves page (nothing has been looked at yet, or
    /// there are saves the person can check or link there).
    pub offer_saves_page: bool,
}

fn how_sure(certainty: Certainty) -> &'static str {
    match certainty {
        Certainty::Confirmed => "confirmed",
        Certainty::Likely => "likely",
        Certainty::Unknown => "not confirmed",
    }
}

/// Plain-English answer from the held look at saves. `None` means no look
/// has finished yet: say so and point at Saves, never "no saves". Which
/// installation Play uses is left out until the shared answer supplies it.
#[must_use]
pub fn saves_text(answer: Option<&SavesAnswer>) -> SavesText {
    let Some(answer) = answer else {
        return SavesText {
            headline: "I have not looked for saves yet.".into(),
            lines: vec!["Open Saves first and I can tell you where this game's are.".into()],
            offer_saves_page: true,
        };
    };
    if !answer.covered {
        return SavesText {
            headline: "I can't look for saves on this system yet.".into(),
            lines: vec!["That is not the same as having none.".into()],
            offer_saves_page: false,
        };
    }
    let mut lines = Vec::new();
    for spot in &answer.spots {
        let what = if spot.certainty == Certainty::Unknown {
            "Seen, but not matched to this game"
        } else {
            "Save"
        };
        lines.push(format!(
            "{what} ({}): {} {}.",
            how_sure(spot.certainty),
            spot.path.display(),
            spot.why
        ));
    }
    if answer
        .spots
        .iter()
        .any(|s| s.certainty == Certainty::Likely)
    {
        lines.push(
            "Likely means linked by you or recorded under an earlier name or location; \
             EmuWiz has not checked it."
                .into(),
        );
    }
    for place in &answer.not_looked {
        lines.push(format!("Not looked in: {place}."));
    }
    if answer.unmatched_saves > 0 {
        lines.push(format!(
            "I also found {} on this system that I couldn't match to a game; one may be \
             this game's. You can check or link them on the Saves page.",
            plural_saves(answer.unmatched_saves)
        ));
    }
    let uncertain = !answer.not_looked.is_empty() || answer.unmatched_saves > 0;
    let headline = if answer.exists {
        "I found where this game's saves are."
    } else if !answer.spots.is_empty() {
        "I can't tell which of these is this game's."
    } else if uncertain {
        "I haven't found a save for this game, but I can't rule one out."
    } else {
        "I haven't found a save for this game."
    };
    SavesText {
        headline: headline.into(),
        lines,
        offer_saves_page: answer.unmatched_saves > 0 || !answer.spots.is_empty(),
    }
}

/// When the installation Play uses cannot say where its saves are, that
/// reason is said instead of a list that might be wrong.
#[must_use]
pub fn saves_text_with_unsure_folders(answer: Option<&SavesAnswer>, reason: &str) -> SavesText {
    let mut text = saves_text(answer);
    text.lines.insert(
        0,
        format!(
            "I can't tell where this game's saves are for the emulator Play uses: {}.",
            reason.trim().trim_end_matches('.')
        ),
    );
    if text.headline.starts_with("I haven't found a save") {
        text.headline = "I can't say for certain whether this game has saves.".into();
    }
    text
}

fn plural_saves(n: usize) -> String {
    if n == 1 {
        "1 save".to_string()
    } else {
        format!("{n} saves")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::save_library::by_game::SaveSpot;
    use std::path::PathBuf;

    fn spot(path: &str, certainty: Certainty) -> SaveSpot {
        SaveSpot {
            path: PathBuf::from(path),
            emulator: "xemu".into(),
            installation: None,
            play_uses: false,
            card_saves: 1,
            save_states: 0,
            newest_unix: None,
            certainty,
            why: "matched by its disc code",
        }
    }

    fn answer(spots: Vec<SaveSpot>) -> SavesAnswer {
        SavesAnswer {
            covered: true,
            exists: spots.iter().any(|s| s.certainty != Certainty::Unknown),
            certainty: spots
                .iter()
                .map(|s| s.certainty)
                .max()
                .unwrap_or(Certainty::Unknown),
            spots,
            not_looked: Vec::new(),
            unmatched_saves: 0,
        }
    }

    #[test]
    fn before_any_look_it_says_open_saves_and_never_no_saves() {
        let text = saves_text(None);
        assert!(text.headline.contains("not looked"));
        assert!(text.offer_saves_page);
        assert!(!text.headline.to_lowercase().contains("no save"));
    }

    #[test]
    fn a_system_not_covered_is_not_reported_as_no_saves() {
        let text = saves_text(Some(&SavesAnswer::not_covered()));
        assert!(text.headline.contains("can't look"));
        assert!(!text.headline.contains("haven't found"));
    }

    #[test]
    fn a_confirmed_save_is_named_with_how_sure() {
        let text = saves_text(Some(&answer(vec![spot("/saves/a", Certainty::Confirmed)])));
        assert!(text.headline.contains("found where"));
        assert!(text.lines[0].contains("confirmed"));
        assert!(text.lines[0].contains("/saves/a"));
    }

    #[test]
    fn a_not_confirmed_match_is_never_called_this_games_save() {
        let text = saves_text(Some(&answer(vec![spot("/saves/a", Certainty::Unknown)])));
        assert!(text.headline.contains("can't tell"));
        assert!(text.lines[0].contains("not matched"));
        assert!(!text.headline.contains("found where"));
    }

    #[test]
    fn likely_mentions_earlier_names_and_locations() {
        let text = saves_text(Some(&answer(vec![spot("/saves/a", Certainty::Likely)])));
        assert!(
            text.lines
                .iter()
                .any(|l| l.contains("earlier name or location"))
        );
    }

    #[test]
    fn unmatched_saves_and_unsearched_places_stop_it_saying_none() {
        let mut a = answer(Vec::new());
        a.unmatched_saves = 2;
        a.not_looked = vec!["RetroArch save states: /x (not read)".into()];
        let text = saves_text(Some(&a));
        assert!(text.headline.contains("can't rule one out"));
        let all = text.lines.join(" ");
        assert!(all.contains("2 saves"));
        assert!(all.contains("Not looked in: RetroArch save states"));
        assert!(text.offer_saves_page);
    }

    #[test]
    fn folders_that_cannot_be_told_say_why_and_never_claim_none() {
        let text = saves_text_with_unsure_folders(
            Some(&answer(Vec::new())),
            "RetroArch is sorting saves into folders by core.",
        );
        assert!(text.headline.contains("can't say for certain"));
        assert!(text.lines[0].contains("sorting saves into folders by core"));
    }

    #[test]
    fn nothing_found_and_nothing_unread_is_said_plainly_without_asking_for_changes() {
        let text = saves_text(Some(&answer(Vec::new())));
        assert_eq!(text.headline, "I haven't found a save for this game.");
        let all = text.lines.join(" ").to_lowercase();
        assert!(!all.contains("rename") && !all.contains("move "));
    }
}
