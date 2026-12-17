//! Mr Wizzy's "right now" help: what to do next, worked out from the person's
//! own library as the page already knows it. It states only counts it was
//! given and offers a button to the page that fixes it. It never claims what a
//! page will do beyond opening it, and it changes nothing.
use crate::facts::{CollectionSummary, Fact, FactKind, Next, Target};

/// One piece of next-step advice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// Stable id, for example `situation.unavailable-games`.
    pub id: &'static str,
    /// One or two plain sentences.
    pub text: String,
    /// What the text rests on.
    pub facts: Vec<Fact>,
    /// Buttons: pages only.
    pub next: Vec<Next>,
}

const SOURCE: &str = "your library, as EmuWiz currently sees it";

fn nav(label: &str, id: &str) -> Next {
    Next {
        label: label.to_string(),
        target: Target::Nav(id.to_string()),
        op: None,
    }
}

fn one(id: &'static str, statement: String, text: String, next: Next) -> Suggestion {
    Suggestion {
        id,
        facts: vec![Fact {
            id: id.to_string(),
            statement,
            source: SOURCE.to_string(),
            kind: FactKind::ThisMachine,
            evidence: None,
        }],
        text,
        next: vec![next],
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// The page where each kind of advice matters most, so it comes first there.
fn page_of(id: &str) -> &'static [&'static str] {
    match id {
        "situation.unavailable-games" => &["game-library", "storage", "home"],
        "situation.catalogues-missing" => &["dat-catalogues", "identify-games", "detect-systems"],
        "situation.no-emulators" | "situation.missing-bios" => &["emulators"],
        "situation.unmatched-saves" => &["save-centre", "memory-cards"],
        _ => &[],
    }
}

/// Up to three next steps for this person right now. Advice for the page they
/// are on comes first; then the rest in the order that matters most. An empty
/// list means nothing needs attention.
pub fn suggestions(summary: &CollectionSummary, page_id: &str) -> Vec<Suggestion> {
    let mut out = Vec::new();
    if let Some(n) = summary.unavailable_games.filter(|n| *n > 0) {
        let what = plural(n, "game", "games");
        out.push(one(
            "situation.unavailable-games",
            format!("{what} can't be reached right now."),
            format!(
                "{what} can't be reached right now. Check that the drive or folder they live in is connected."
            ),
            nav("Check my storage", "storage"),
        ));
    }
    if let Some(n) = summary.systems_without_catalogue.filter(|n| *n > 0) {
        let what = plural(n, "system has", "systems have");
        out.push(one(
            "situation.catalogues-missing",
            format!("{what} no catalogue installed yet."),
            format!(
                "{what} no catalogue installed yet, so those games can't be checked against one."
            ),
            nav("Open Catalogues", "dat-catalogues"),
        ));
    }
    if summary.emulators_known && summary.installed_emulators.is_empty() {
        out.push(one(
            "situation.no-emulators",
            "No emulators were found yet.".to_string(),
            "I can't see any emulators yet, so games can't be launched from here.".to_string(),
            nav("Open Emulators", "emulators"),
        ));
    }
    if !summary.missing_bios.is_empty() {
        let list = summary.missing_bios.join(", ");
        out.push(one(
            "situation.missing-bios",
            format!("Missing system files: {list}."),
            format!("Some games need system files I can't find yet: {list}."),
            nav("Open Emulators", "emulators"),
        ));
    }
    if let Some(n) = summary.unmatched_saves.filter(|n| *n > 0) {
        let what = plural(n, "save", "saves");
        out.push(one(
            "situation.unmatched-saves",
            format!("{what} found that aren't linked to a game yet."),
            format!("I found {what} that aren't linked to a game yet."),
            nav("Open Save Centre", "save-centre"),
        ));
    }
    // Stable: the page's own advice first, otherwise the order above.
    out.sort_by_key(|s| !page_of(s.id).contains(&page_id));
    out.truncate(3);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary() -> CollectionSummary {
        CollectionSummary {
            games: Some(40),
            emulators_known: true,
            installed_emulators: vec!["RetroArch".into()],
            ..Default::default()
        }
    }

    #[test]
    fn a_healthy_library_needs_no_advice() {
        assert!(suggestions(&summary(), "home").is_empty());
        // A count of zero is not a problem either.
        let zero = CollectionSummary {
            unavailable_games: Some(0),
            systems_without_catalogue: Some(0),
            unmatched_saves: Some(0),
            ..summary()
        };
        assert!(suggestions(&zero, "home").is_empty());
    }

    #[test]
    fn unavailable_games_get_their_count_and_a_storage_button_and_nothing_more() {
        let s = CollectionSummary {
            unavailable_games: Some(1),
            ..summary()
        };
        let all = suggestions(&s, "home");
        assert_eq!(all.len(), 1);
        assert!(all[0].text.starts_with("1 game can't be reached"));
        assert_eq!(all[0].next[0].target, Target::Nav("storage".into()));
        // Nothing here promises what happens to saves or entries.
        let t = all[0].text.to_lowercase();
        assert!(!t.contains("safe") && !t.contains("removed") && !t.contains("kept"));
    }

    #[test]
    fn an_unread_emulator_list_is_never_reported_as_no_emulators() {
        let unread = CollectionSummary {
            unavailable_games: Some(1),
            ..Default::default()
        };
        assert!(
            suggestions(&unread, "emulators")
                .iter()
                .all(|s| s.id != "situation.no-emulators")
        );
        assert!(crate::facts::about_collection(&CollectionSummary::default()).is_empty());
    }

    #[test]
    fn the_page_you_are_on_comes_first() {
        let s = CollectionSummary {
            unavailable_games: Some(12),
            systems_without_catalogue: Some(3),
            unmatched_saves: Some(5),
            ..summary()
        };
        assert_eq!(suggestions(&s, "home")[0].id, "situation.unavailable-games");
        assert_eq!(
            suggestions(&s, "dat-catalogues")[0].id,
            "situation.catalogues-missing"
        );
        assert_eq!(
            suggestions(&s, "save-centre")[0].id,
            "situation.unmatched-saves"
        );
    }

    #[test]
    fn at_most_three_and_every_button_opens_a_real_page() {
        let s = CollectionSummary {
            unavailable_games: Some(2),
            systems_without_catalogue: Some(2),
            emulators_known: true,
            installed_emulators: vec![],
            missing_bios: vec!["PS2 BIOS".into()],
            unmatched_saves: Some(2),
            ..Default::default()
        };
        let all = suggestions(&s, "emulators");
        assert_eq!(all.len(), 3);
        for sg in &all {
            assert!(!sg.facts.is_empty() && sg.facts[0].kind == FactKind::ThisMachine);
            for n in &sg.next {
                let Target::Nav(id) = &n.target else {
                    panic!("only pages")
                };
                assert!(
                    ["storage", "dat-catalogues", "emulators", "save-centre"]
                        .contains(&id.as_str()),
                    "{id}"
                );
            }
        }
    }

    #[test]
    fn wizzy_is_always_called_mr_wizzy() {
        let s = CollectionSummary {
            unavailable_games: Some(2),
            ..Default::default()
        };
        for sg in suggestions(&s, "home") {
            assert!(!sg.text.contains("Wizzy") || sg.text.contains("Mr Wizzy"));
        }
    }
}
