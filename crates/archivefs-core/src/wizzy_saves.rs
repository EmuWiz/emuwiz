//! Mr Wizzy's "Where are my saves?" wording. Pure text over plain values, so
//! it can be tested without a library or a disk. The values come from
//! CHRONOS's `save_library::where_are_saves` (held data, never a disk scan);
//! this module owns only what the person reads.
//!
//! Honest wording: a save is "found" only when its link to the game is
//! confirmed or likely. An unknown link is described as something EmuWiz saw,
//! never as this game's save. Nothing here tells the person to move, rename or
//! reorganise anything.

/// How sure EmuWiz is that a file belongs to this game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sureness {
    Confirmed,
    Likely,
    Unknown,
}

/// One place a save was seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spot {
    pub path: String,
    /// The installation's display name, such as "xemu-kvm".
    pub installation: String,
    /// True when this is the installation Play starts.
    pub play_uses: bool,
    pub sureness: Sureness,
}

/// What the person is told, with the facts it was built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavesText {
    pub headline: String,
    pub lines: Vec<String>,
}

/// Plain-English answer. `not_covered` is the reason discovery does not read
/// this system yet; it is said instead of "no saves".
#[must_use]
pub fn saves_text(spots: &[Spot], not_covered: Option<&str>) -> SavesText {
    let solid: Vec<&Spot> = spots
        .iter()
        .filter(|s| s.sureness != Sureness::Unknown)
        .collect();
    let unsure: Vec<&Spot> = spots
        .iter()
        .filter(|s| s.sureness == Sureness::Unknown)
        .collect();
    let mut lines = Vec::new();
    for spot in &solid {
        let how = if spot.sureness == Sureness::Confirmed {
            "confirmed"
        } else {
            "likely"
        };
        let used = if spot.play_uses {
            "the installation Play starts"
        } else {
            "a different installation from the one Play starts"
        };
        lines.push(format!(
            "{} ({how}): {}, {used}.",
            spot.path, spot.installation
        ));
    }
    for spot in &unsure {
        lines.push(format!(
            "Seen but not matched to this game: {} ({}).",
            spot.path, spot.installation
        ));
    }
    let headline = if !solid.is_empty() {
        "EmuWiz found where this game's saves are."
    } else if let Some(reason) = not_covered {
        lines.push(reason.to_string());
        "EmuWiz cannot say yet."
    } else if !unsure.is_empty() {
        "EmuWiz cannot tell which of these is this game's."
    } else {
        "EmuWiz has not found a save for this game."
    };
    SavesText {
        headline: headline.to_string(),
        lines,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot(path: &str, play_uses: bool, sureness: Sureness) -> Spot {
        Spot {
            path: path.to_string(),
            installation: "xemu-kvm".to_string(),
            play_uses,
            sureness,
        }
    }

    #[test]
    fn a_confirmed_save_is_named_with_its_installation() {
        let text = saves_text(&[spot("/saves/a", true, Sureness::Confirmed)], None);
        assert!(text.headline.contains("found"));
        assert!(text.lines[0].contains("confirmed"));
        assert!(text.lines[0].contains("the installation Play starts"));
    }

    #[test]
    fn a_save_in_another_installation_says_so() {
        let text = saves_text(&[spot("/saves/a", false, Sureness::Likely)], None);
        assert!(text.lines[0].contains("likely"));
        assert!(text.lines[0].contains("different installation"));
    }

    #[test]
    fn an_unknown_match_is_never_called_this_games_save() {
        let text = saves_text(&[spot("/saves/a", true, Sureness::Unknown)], None);
        assert!(text.headline.contains("cannot tell"));
        assert!(text.lines[0].contains("not matched"));
        assert!(!text.headline.contains("found where"));
    }

    #[test]
    fn an_unread_system_is_not_reported_as_no_saves() {
        let reason = "EmuWiz cannot look for Switch saves yet.";
        let text = saves_text(&[], Some(reason));
        assert_eq!(text.headline, "EmuWiz cannot say yet.");
        assert_eq!(text.lines, vec![reason.to_string()]);
    }

    #[test]
    fn nothing_found_is_said_plainly_and_never_asks_for_changes() {
        let text = saves_text(&[], None);
        assert!(text.headline.contains("not found a save"));
        let all = text.lines.join(" ").to_lowercase();
        assert!(!all.contains("rename") && !all.contains("move "));
    }
}
