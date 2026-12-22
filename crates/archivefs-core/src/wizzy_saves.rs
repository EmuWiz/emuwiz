//! Mr Wizzy's "Where are my saves?" wording. Pure text over plain values, so
//! it can be tested without a library or a disk. The values come from
//! CHRONOS's `save_library::where_are_saves` (held data, never a disk scan);
//! this module owns only what the person reads.
//!
//! Honest wording: a save is "found" only when its link to the game is
//! confirmed or likely. An unknown link is described as something EmuWiz saw,
//! never as this game's save. Nothing here tells the person to move, rename or
//! reorganise anything.

use crate::save_library::by_game::{Certainty, SaveSpot, SavesAnswer};

/// What is known about the copy of the emulator Play starts for this game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayCopy {
    /// Play's own answer is held and names the copy; the saves answer was
    /// given its folders, so each place says whether Play's copy reads it.
    Known,
    /// Not known yet (still looking, ambiguous, gone, or not shared yet):
    /// nothing may be said about which copy reads these saves, and "none
    /// found" is never certain.
    Unknown,
    /// The copy is known but cannot name its save folders: the reason.
    FoldersUnsure(String),
}

/// What the person reads, with the technical parts kept apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavesText {
    pub headline: String,
    pub lines: Vec<String>,
    /// Paths, reasons and raw settings, shown folded under "Details".
    pub details: Vec<String>,
    /// Offer a button to the Saves page.
    pub offer_saves_page: bool,
}

/// At most this many places are named in front; the rest are counted.
const SHOWN_SPOTS: usize = 3;

fn how_sure(certainty: Certainty) -> &'static str {
    match certainty {
        Certainty::Confirmed => "confirmed",
        Certainty::Likely => "likely",
        Certainty::Unknown => "not confirmed",
    }
}

/// `1970-01-01` style date from Unix seconds (UTC), without a calendar crate.
fn day_of(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

fn spot_line(spot: &SaveSpot) -> String {
    let mut counts = Vec::new();
    if spot.card_saves > 0 {
        counts.push(plural(spot.card_saves, "save", "saves"));
    }
    if spot.save_states > 0 {
        counts.push(plural(spot.save_states, "save state", "save states"));
    }
    let counts = if counts.is_empty() {
        "saves".to_string()
    } else {
        counts.join(" and ")
    };
    let whose = match &spot.installation {
        Some(name) => name.clone(),
        None => spot.emulator.clone(),
    };
    let newest = spot
        .newest_unix
        .map(|t| format!(", newest {}", day_of(t)))
        .unwrap_or_default();
    // Only a place inside the save folders of the copy Play starts is said to
    // be read by it; for any other place nothing is claimed.
    let reads = if spot.play_uses {
        " (the copy Play starts)"
    } else {
        ""
    };
    let what = if spot.certainty == Certainty::Unknown {
        "Seen, not matched to this game"
    } else {
        "Found"
    };
    let unsure = if spot.play_uses {
        ""
    } else {
        " I can't tell whether the copy Play uses reads this."
    };
    format!(
        "{what}: {counts} for {whose}{reads}{newest} ({}).{unsure}",
        how_sure(spot.certainty)
    )
}

/// Plain-English answer from the held look at saves. `None` means no look
/// has finished yet: say so and point at Saves, never "no saves".
#[must_use]
pub fn saves_text(answer: Option<&SavesAnswer>, copy: &PlayCopy) -> SavesText {
    let Some(answer) = answer else {
        return SavesText {
            headline: "I have not looked for saves yet.".into(),
            lines: vec!["Open Saves first and I can tell you where this game's are.".into()],
            details: Vec::new(),
            offer_saves_page: true,
        };
    };
    if !answer.covered {
        return SavesText {
            headline: "I can't look for saves on this system yet.".into(),
            lines: vec!["That is not the same as having none.".into()],
            details: Vec::new(),
            offer_saves_page: false,
        };
    }
    let mut lines = Vec::new();
    let mut details = Vec::new();
    if let PlayCopy::FoldersUnsure(reason) = copy {
        lines.push(
            "I can't tell where this game's saves are for the emulator Play uses.".to_string(),
        );
        details.push(reason.trim().to_string());
    }
    for spot in answer.spots.iter().take(SHOWN_SPOTS) {
        lines.push(spot_line(spot));
    }
    if answer.spots.len() > SHOWN_SPOTS {
        lines.push(format!(
            "And {} more places (see Details).",
            answer.spots.len() - SHOWN_SPOTS
        ));
    }
    for spot in &answer.spots {
        details.push(format!(
            "{}: {}",
            spot.path.display(),
            spot.why.trim_end_matches('.')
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
    if !answer.not_looked.is_empty() {
        lines.push(format!(
            "There {} I did not look in (see Details).",
            if answer.not_looked.len() == 1 {
                "is 1 place".to_string()
            } else {
                format!("are {} places", answer.not_looked.len())
            }
        ));
        details.extend(
            answer
                .not_looked
                .iter()
                .map(|p| format!("Not looked in: {p}")),
        );
    }
    if answer.unmatched_saves > 0 {
        lines.push(format!(
            "I also found {} on this system that I couldn't match to a game; one may be \
             this game's. You can check or link them on the Saves page.",
            plural(answer.unmatched_saves, "save", "saves")
        ));
    }
    let uncertain =
        !answer.not_looked.is_empty() || answer.unmatched_saves > 0 || *copy != PlayCopy::Known;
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
        details,
        offer_saves_page: answer.unmatched_saves > 0
            || !answer.spots.is_empty()
            || !answer.not_looked.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn spot(path: &str, certainty: Certainty) -> SaveSpot {
        SaveSpot {
            path: PathBuf::from(path),
            emulator: "xemu".into(),
            installation: None,
            play_uses: false,
            card_saves: 2,
            save_states: 0,
            newest_unix: Some(1_766_448_000),
            certainty,
            why: "matched by its disc code.",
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

    fn front(text: &SavesText) -> String {
        format!("{} {}", text.headline, text.lines.join(" "))
    }

    #[test]
    fn the_date_helper_matches_known_days() {
        assert_eq!(day_of(0), "1970-01-01");
        assert_eq!(day_of(1_766_448_000), "2025-12-23");
        // A leap day, checked against an independent tool (`date -u -d @...`).
        assert_eq!(day_of(1_709_164_800), "2024-02-29");
    }

    #[test]
    fn before_any_look_it_says_open_saves_and_never_no_saves() {
        let text = saves_text(None, &PlayCopy::Known);
        assert!(text.headline.contains("not looked"));
        assert!(text.offer_saves_page);
    }

    #[test]
    fn a_system_not_covered_is_not_reported_as_no_saves() {
        let text = saves_text(Some(&SavesAnswer::not_covered()), &PlayCopy::Known);
        assert!(text.headline.contains("can't look"));
    }

    #[test]
    fn the_front_has_emulator_count_and_date_and_paths_only_under_details() {
        let text = saves_text(
            Some(&answer(vec![spot("/saves/a", Certainty::Confirmed)])),
            &PlayCopy::Known,
        );
        let all = front(&text);
        assert!(all.contains("2 saves for xemu") && all.contains("newest 2025-12-23"));
        assert!(all.contains("confirmed"));
        assert!(!all.contains("/saves/a") && !all.contains("disc code"));
        assert!(text.details.iter().any(|d| d.contains("/saves/a")));
        assert!(!text.lines.iter().any(|l| l.contains("..")));
    }

    #[test]
    fn a_place_outside_play_s_folders_claims_nothing_about_play_s_copy() {
        let mut mine = spot("/a", Certainty::Confirmed);
        mine.installation = Some("PCSX2, Flatpak".into());
        mine.play_uses = true;
        // Play starts the Flatpak copy; this card lives in the native copy.
        let mut native = spot("/b", Certainty::Confirmed);
        native.installation = None;
        let text = saves_text(Some(&answer(vec![mine, native])), &PlayCopy::Known);
        assert!(text.lines[0].contains("(the copy Play starts)"));
        assert!(!text.lines[0].contains("can't tell whether"));
        assert!(text.lines[1].contains("I can't tell whether the copy Play uses reads this"));
        assert!(!text.lines[1].contains("the copy Play starts)"));
    }

    #[test]
    fn with_no_copy_known_every_place_says_it_cannot_tell_and_none_is_never_certain() {
        let with = saves_text(
            Some(&answer(vec![spot("/a", Certainty::Confirmed)])),
            &PlayCopy::Unknown,
        );
        assert!(front(&with).contains("I can't tell whether the copy Play uses reads this"));
        let none = saves_text(Some(&answer(Vec::new())), &PlayCopy::Unknown);
        assert!(none.headline.contains("can't rule one out"));
    }

    #[test]
    fn a_not_confirmed_match_is_never_called_this_games_save() {
        let text = saves_text(
            Some(&answer(vec![spot("/saves/a", Certainty::Unknown)])),
            &PlayCopy::Known,
        );
        assert!(text.headline.contains("can't tell"));
        assert!(text.lines[0].contains("not matched"));
    }

    #[test]
    fn likely_mentions_earlier_names_and_locations() {
        let text = saves_text(
            Some(&answer(vec![spot("/a", Certainty::Likely)])),
            &PlayCopy::Known,
        );
        assert!(
            text.lines
                .iter()
                .any(|l| l.contains("earlier name or location"))
        );
    }

    #[test]
    fn a_long_list_is_grouped_in_front() {
        let spots = (0..6)
            .map(|i| spot(&format!("/saves/{i}"), Certainty::Confirmed))
            .collect();
        let text = saves_text(Some(&answer(spots)), &PlayCopy::Known);
        assert!(text.lines.iter().any(|l| l.starts_with("And 3 more")));
        assert_eq!(text.details.len(), 6);
    }

    #[test]
    fn unsearched_places_offer_saves_keep_their_raw_text_folded_and_stop_it_saying_none() {
        let mut a = answer(Vec::new());
        a.not_looked = vec!["RetroArch save states: /x (not read)".into()];
        let text = saves_text(Some(&a), &PlayCopy::Known);
        assert!(text.headline.contains("can't rule one out"));
        assert!(text.offer_saves_page);
        assert!(!front(&text).contains("/x"));
        assert!(text.details[0].starts_with("Not looked in: RetroArch"));
    }

    #[test]
    fn unmatched_saves_are_counted_and_unsure_folders_say_why_under_details() {
        let mut a = answer(Vec::new());
        a.unmatched_saves = 2;
        let text = saves_text(
            Some(&a),
            &PlayCopy::FoldersUnsure("RetroArch is sorting saves by core.".into()),
        );
        assert!(front(&text).contains("2 saves"));
        assert!(front(&text).contains("can't tell where this game's saves are"));
        assert!(text.details[0].contains("sorting saves by core"));
        assert!(text.headline.contains("can't rule one out"));
    }

    #[test]
    fn nothing_found_with_a_known_copy_is_plain_and_asks_for_no_changes() {
        let text = saves_text(Some(&answer(Vec::new())), &PlayCopy::Known);
        assert_eq!(text.headline, "I haven't found a save for this game.");
        let all = front(&text).to_lowercase();
        assert!(!all.contains("rename") && !all.contains("move "));
    }
}
