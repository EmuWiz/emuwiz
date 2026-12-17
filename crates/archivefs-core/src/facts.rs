//! Mr Wizzy's grounded knowledge: a small index of plain-English facts, each
//! with the place it came from. Answers are built only from these facts and
//! from a summary of the person's own collection, never invented. When no fact
//! applies the answer is [`Confidence::Unknown`], so the page can say "I don't
//! know that yet" and offer a next step.
//!
//! Pure and cheap: the index is parsed once from text compiled into the
//! program, nothing is read from disk, and nothing here changes games, saves or
//! settings. The data file is `data/wizzy_facts.jsonl`, one JSON object per
//! line with `id`, `topic`, `text`, `source`, `status` (`verified`,
//! `unverified` or `unknown`) and `updated`; `scope` (a system or emulator
//! name) and `next` (buttons) are optional.
use std::sync::OnceLock;

use serde::Deserialize;

const INDEX: &str = include_str!("../data/wizzy_facts.jsonl");

/// How sure Mr Wizzy is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    Known,
    Partial,
    Unknown,
}

/// Where a suggested button goes: a page, or a safe advice-only step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Nav(String),
    Action(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Next {
    pub label: String,
    pub target: Target,
}

/// One claim and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub statement: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// One to three plain sentences.
    pub text: String,
    pub facts: Vec<Fact>,
    pub confidence: Confidence,
    pub next: Vec<Next>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct GameRef<'a> {
    pub title: &'a str,
}

/// What the page already knows, filled in by the caller.
#[derive(Debug, Clone, Copy, Default)]
pub struct PageContext<'a> {
    pub page_id: &'a str,
    pub game: Option<GameRef<'a>>,
    pub system: Option<&'a str>,
    pub emulator: Option<&'a str>,
}

/// The person's collection in numbers, built by the caller from state it
/// already holds.
#[derive(Debug, Clone, Default)]
pub struct CollectionSummary {
    pub games: Option<usize>,
    pub verified_games: Option<usize>,
    pub installed_emulators: Vec<String>,
    pub missing_bios: Vec<String>,
}

#[derive(Deserialize)]
struct NextRow {
    label: String,
    nav: Option<String>,
    action: Option<String>,
}

#[derive(Deserialize)]
struct Row {
    id: String,
    topic: String,
    #[serde(default)]
    scope: Option<String>,
    text: String,
    source: String,
    status: String,
    #[allow(dead_code)]
    updated: String,
    #[serde(default)]
    next: Vec<NextRow>,
}

fn rows() -> &'static [Row] {
    static ROWS: OnceLock<Vec<Row>> = OnceLock::new();
    ROWS.get_or_init(|| {
        INDEX
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<Row>(l).ok())
            .collect()
    })
}

fn applies(row: &Row, ctx: &PageContext<'_>) -> bool {
    match row.scope.as_deref() {
        None => true,
        Some(scope) => [ctx.system, ctx.emulator]
            .into_iter()
            .flatten()
            .any(|s| s.eq_ignore_ascii_case(scope)),
    }
}

/// Answer one topic for the current page, using only indexed facts.
pub fn answer(topic: &str, ctx: &PageContext<'_>) -> Answer {
    let found: Vec<&Row> = rows()
        .iter()
        .filter(|r| r.topic == topic && applies(r, ctx))
        .collect();
    let solid: Vec<&Row> = found
        .iter()
        .copied()
        .filter(|r| r.status != "unknown")
        .collect();
    if solid.is_empty() {
        let hint = found.first();
        return Answer {
            text: hint.map_or_else(
                || "I don't know that yet.".to_string(),
                |r| format!("I don't know that yet. {}", r.text),
            ),
            facts: Vec::new(),
            confidence: Confidence::Unknown,
            next: hint.map(|r| next_of(r)).unwrap_or_default(),
        };
    }
    let all_verified = solid.iter().all(|r| r.status == "verified");
    Answer {
        text: solid
            .iter()
            .take(3)
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        facts: solid
            .iter()
            .map(|r| Fact {
                statement: r.text.clone(),
                source: r.source.clone(),
            })
            .collect(),
        confidence: if all_verified {
            Confidence::Known
        } else {
            Confidence::Partial
        },
        next: solid.iter().flat_map(|r| next_of(r)).collect(),
    }
}

fn next_of(row: &Row) -> Vec<Next> {
    row.next
        .iter()
        .filter_map(|n| {
            let target = match (&n.nav, &n.action) {
                (Some(nav), None) => Target::Nav(nav.clone()),
                (None, Some(action)) => Target::Action(action.clone()),
                _ => return None,
            };
            Some(Next {
                label: n.label.clone(),
                target,
            })
        })
        .collect()
}

/// Facts about the person's own collection, each sourced to what EmuWiz
/// itself counted.
pub fn about_collection(summary: &CollectionSummary) -> Vec<Fact> {
    let src = "your library, as EmuWiz currently sees it";
    let mut out = Vec::new();
    let mut add = |statement: String| {
        out.push(Fact {
            statement,
            source: src.to_string(),
        })
    };
    if let Some(n) = summary.games {
        add(format!("You have {n} games in your collection."));
    }
    if let Some(n) = summary.verified_games {
        add(format!("{n} of them are confirmed against a catalogue."));
    }
    if summary.installed_emulators.is_empty() {
        add("No emulators were found yet.".to_string());
    } else {
        add(format!(
            "Emulators found: {}.",
            summary.installed_emulators.join(", ")
        ));
    }
    if !summary.missing_bios.is_empty() {
        add(format!(
            "Missing system files: {}.",
            summary.missing_bios.join(", ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx<'a>(system: Option<&'a str>) -> PageContext<'a> {
        PageContext {
            page_id: "game",
            system,
            ..Default::default()
        }
    }

    #[test]
    fn every_line_of_the_index_parses_and_ids_are_unique() {
        let lines = INDEX.lines().filter(|l| !l.trim().is_empty()).count();
        assert_eq!(
            rows().len(),
            lines,
            "a line of wizzy_facts.jsonl does not parse"
        );
        let mut ids: Vec<&str> = rows().iter().map(|r| r.id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), lines, "duplicate fact id");
    }

    #[test]
    fn every_fact_has_a_valid_status_and_a_source() {
        for r in rows() {
            assert!(
                ["verified", "unverified", "unknown"].contains(&r.status.as_str()),
                "{}",
                r.id
            );
            assert!(
                !r.source.trim().is_empty() && !r.text.trim().is_empty(),
                "{}",
                r.id
            );
        }
    }

    /// The sidebar entry ids the GUI can open; an unknown id falls back to Home.
    const NAV_IDS: &[&str] = &[
        "home",
        "whats-new",
        "recently-played",
        "game-library",
        "identify-games",
        "detect-systems",
        "rename-games",
        "organise-library",
        "duplicates",
        "collections",
        "artwork",
        "emulators",
        "cheats",
        "save-centre",
        "memory-cards",
        "mods",
        "rosetta-museum",
        "research-centre",
        "graphics",
        "dat-catalogues",
        "storage",
        "import-export",
        "repair",
        "history",
        "settings",
        "all-tools",
    ];
    /// Action ids the Ask page can run today.
    const ACTION_IDS: &[&str] = &["open-ask-ai-setup", "check-emulator-updates"];

    #[test]
    fn every_button_goes_to_a_real_page_or_action() {
        for r in rows() {
            for n in &r.next {
                match (&n.nav, &n.action) {
                    (Some(nav), None) => {
                        assert!(NAV_IDS.contains(&nav.as_str()), "{}: {nav}", r.id)
                    }
                    (None, Some(a)) => assert!(ACTION_IDS.contains(&a.as_str()), "{}: {a}", r.id),
                    _ => panic!("{}: a button needs exactly one of nav or action", r.id),
                }
            }
        }
    }

    #[test]
    fn wizzy_is_always_called_mr_wizzy() {
        for r in rows() {
            for (at, _) in r.text.match_indices("Wizzy") {
                assert!(r.text[..at].ends_with("Mr "), "{}: say Mr Wizzy", r.id);
            }
        }
    }

    #[test]
    fn a_verified_fact_gives_a_known_answer_with_its_source() {
        let a = answer("nes-core", &ctx(Some("nes")));
        assert_eq!(a.confidence, Confidence::Known);
        assert!(a.facts.iter().all(|f| !f.source.is_empty()));
        assert!(a.text.contains("Mesen"));
        assert_eq!(a.next[0].target, Target::Nav("emulators".into()));
    }

    #[test]
    fn a_fact_for_another_system_is_not_used() {
        assert_eq!(
            answer("nes-core", &ctx(Some("snes"))).confidence,
            Confidence::Unknown
        );
    }

    #[test]
    fn an_unverified_fact_is_only_partial() {
        assert_eq!(
            answer("emulator-setup", &ctx(None)).confidence,
            Confidence::Partial
        );
    }

    #[test]
    fn nothing_known_is_unknown_and_never_guessed() {
        let a = answer("no-such-topic", &ctx(None));
        assert_eq!(a.confidence, Confidence::Unknown);
        assert!(a.facts.is_empty());
        assert_eq!(a.text, "I don't know that yet.");
    }

    #[test]
    fn an_unknown_entry_keeps_its_next_step_and_gives_no_facts() {
        let a = answer("best-emulator", &ctx(None));
        assert_eq!(a.confidence, Confidence::Unknown);
        assert!(a.facts.is_empty());
        assert!(a.text.starts_with("I don't know that yet."));
        assert!(!a.next.is_empty());
    }

    #[test]
    fn the_collection_summary_states_only_what_it_was_given() {
        let none = about_collection(&CollectionSummary::default());
        assert_eq!(none.len(), 1);
        let some = about_collection(&CollectionSummary {
            games: Some(12),
            verified_games: Some(5),
            installed_emulators: vec!["RetroArch".into()],
            missing_bios: vec!["PS2 BIOS".into()],
        });
        assert_eq!(some.len(), 4);
        assert!(some[0].statement.contains("12"));
    }
}
