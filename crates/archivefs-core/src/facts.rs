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
/// Facts confirmed for one particular game, each naming that game and system.
const GAMES: &str = include_str!("../data/wizzy_game_facts.jsonl");
/// Ways to try again when the first search finds nothing (content from BigBrain).
const FALLBACKS: &str = include_str!("../data/wizzy_search_fallback.jsonl");
/// Step-by-step cheat-finding scripts (content from BigBrain, reviewed here).
const GOALS: &str = include_str!("../data/wizzy_goal_scripts.jsonl");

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
    /// A Cheat Finder step to run, in the text form EXCALIBUR's Finder session
    /// accepts (for example `narrow decreased-by 1`). Only set on a button
    /// that runs a step; the page hands it to the Finder session, which asks
    /// for confirmation and can restore. `None` for a plain page button.
    pub op: Option<String>,
}

/// The text forms of a Finder step that Mr Wizzy may offer (agreed with
/// EXCALIBUR). Anything else is not offered, so no button promises a search
/// the Finder cannot run.
pub fn is_finder_op(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    match words.as_slice() {
        ["start", "unknown"] => true,
        ["start", "exact", v] => !v.is_empty(),
        ["narrow", "changed" | "same" | "increased" | "decreased"] => true,
        ["narrow", "increased-by" | "decreased-by", n] => n.parse::<i64>().is_ok(),
        ["type", "u8" | "i8" | "u16" | "i16" | "u32" | "i32" | "f32"] => true,
        _ => false,
    }
}

/// What kind of claim a fact is, so answers can say how far to trust it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FactKind {
    /// True of the emulator or game anywhere ("in general...").
    Universal,
    /// How EmuWiz itself behaves ("EmuWiz will...").
    App,
    /// Confirmed for one particular game by a real test ("for this game...").
    ThisGame,
    /// Seen on this computer and able to change when emulators or settings
    /// change ("on this computer...").
    ThisMachine,
}

impl FactKind {
    /// A short phrase for the page to put in front of the claim.
    pub const fn lead_in(self) -> &'static str {
        match self {
            Self::Universal => "In general",
            Self::App => "EmuWiz will",
            Self::ThisGame => "For this game",
            Self::ThisMachine => "On this computer",
        }
    }
}

/// One claim and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    /// Stable id, so an answer can cite exactly which fact it used.
    pub id: String,
    pub statement: String,
    pub source: String,
    pub kind: FactKind,
    /// How it was confirmed, in the finder's own words, when that is recorded
    /// (for example "CONFIRMED by a write test"). Shown so a candidate is never
    /// presented as a proven discovery.
    pub evidence: Option<String>,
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
    /// Whether the emulator list below was actually read. When false, nothing
    /// is said about emulators: an unread list is not an empty one.
    pub emulators_known: bool,
    pub installed_emulators: Vec<String>,
    pub missing_bios: Vec<String>,
    /// Games whose files cannot be reached right now.
    pub unavailable_games: Option<usize>,
    /// Systems in the library that have no catalogue installed yet.
    pub systems_without_catalogue: Option<usize>,
    /// Saves found that are not linked to a game.
    pub unmatched_saves: Option<usize>,
}

#[derive(Deserialize)]
struct NextRow {
    label: String,
    nav: Option<String>,
    action: Option<String>,
}

#[derive(Deserialize)]
struct OpRow {
    label: String,
    op: String,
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
    /// `universal` (the default), `app` or `machine`.
    #[serde(default)]
    kind: Option<String>,
    /// How a game-specific fact was confirmed (kept as BigBrain wrote it).
    #[serde(default)]
    evidence: Option<String>,
    /// Game-specific facts only: the game this was confirmed for.
    #[serde(default)]
    game: Option<String>,
    /// Goal scripts only: the plain-English reason for the step.
    #[serde(default)]
    why: Option<String>,
    /// Buttons that run a Cheat Finder step (see [`Next::op`]).
    #[serde(default)]
    ops: Vec<OpRow>,
    /// Goal scripts only: what to do in the Cheat Finder.
    #[serde(default)]
    finder: Option<String>,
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
            .chain(GOALS.lines())
            .chain(GAMES.lines())
            .chain(FALLBACKS.lines())
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<Row>(l).ok())
            .collect()
    })
}

/// A title without its region or version brackets, lower case.
fn plain_title(title: &str) -> String {
    title
        .split('(')
        .next()
        .unwrap_or(title)
        .trim()
        .to_lowercase()
}

fn applies(row: &Row, ctx: &PageContext<'_>) -> bool {
    let system_ok = match row.scope.as_deref() {
        None => true,
        Some(scope) => [ctx.system, ctx.emulator]
            .into_iter()
            .flatten()
            .any(|s| s.eq_ignore_ascii_case(scope)),
    };
    // A fact confirmed for one game is only used for exactly that game, so
    // "Super Mario Bros." never matches "Super Mario Bros. 3".
    let game_ok = row.game.as_deref().is_none_or(|g| {
        ctx.game
            .is_some_and(|c| plain_title(c.title) == g.to_lowercase())
    });
    system_ok && game_ok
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
                || {
                    if topic == "cheat-assistant.verified" {
                        "That has not been tested with this game yet.".to_string()
                    } else {
                        "I don't know that yet.".to_string()
                    }
                },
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
                id: r.id.clone(),
                statement: r.text.clone(),
                source: r.source.clone(),
                kind: kind_of(r),
                evidence: r.evidence.clone(),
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

/// One step of a cheat-finding walk-through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// What to do in the game or the Cheat Finder, in plain English.
    pub text: String,
    /// Why this step helps.
    pub why: Option<String>,
    /// The Cheat Finder action it matches, for people who want the exact name.
    pub finder: Option<String>,
    /// True for a step that needs something EmuWiz cannot do yet: show it as
    /// "coming", never promise it.
    pub coming: bool,
    /// True once the step has been checked against a real game.
    pub verified: bool,
}

/// The ordered steps for a cheat goal such as `lives`, `health` or `moon_jump`.
/// Empty when there is no script, so the page says it doesn't know yet.
pub fn goal_steps(goal: &str) -> Vec<Step> {
    let topic = format!("cheat-assistant.goal.{goal}");
    rows()
        .iter()
        .filter(|r| r.topic == topic)
        .map(|r| Step {
            text: r.text.clone(),
            why: r.why.clone(),
            finder: r.finder.clone(),
            coming: r.status == "unknown",
            verified: r.status == "verified",
        })
        .collect()
}

fn kind_of(row: &Row) -> FactKind {
    match row.kind.as_deref() {
        Some("app") => FactKind::App,
        Some("game-specific") => FactKind::ThisGame,
        Some("machine") => FactKind::ThisMachine,
        _ => FactKind::Universal,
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
                op: None,
            })
        })
        .chain(
            row.ops
                .iter()
                .filter(|o| is_finder_op(&o.op))
                .map(|o| Next {
                    label: o.label.clone(),
                    target: Target::Action("run-finder-op".to_string()),
                    op: Some(o.op.clone()),
                }),
        )
        .collect()
}

/// Facts about the person's own collection, each sourced to what EmuWiz
/// itself counted.
/// Words too common to say what a question is about.
const FILLER: [&str; 24] = [
    "the", "and", "that", "this", "with", "what", "when", "where", "which", "why", "how", "does",
    "can", "for", "from", "have", "are", "you", "your", "not", "wont", "will", "game", "about",
];

fn keywords(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| w.len() > 2 && !FILLER.contains(&w.as_str()))
        // "catalogue" and "catalogues" are the same word to a person.
        .map(|w| match w.strip_suffix('s') {
            Some(base) if base.len() > 3 && !base.ends_with('s') => base.to_string(),
            _ => w,
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The VERIFIED facts that best fit a question, as plain `text (source)`
/// lines for a language model to answer from. Unverified and unknown facts are
/// never returned, a fact for one game only appears for exactly that game, and
/// a question that matches nothing returns nothing (the model then has to say
/// it does not know). Pure and offline; counts about the person's collection
/// are deliberately not included.
pub fn grounding(ctx: &PageContext<'_>, question: &str, max: usize) -> Vec<String> {
    let wanted = keywords(question);
    if wanted.is_empty() || max == 0 {
        return Vec::new();
    }
    let mut scored: Vec<(usize, &Row)> = rows()
        .iter()
        .filter(|r| r.status == "verified" && applies(r, ctx))
        .filter_map(|r| {
            let have = keywords(&format!("{} {}", r.topic, r.text));
            let hits = wanted.iter().filter(|w| have.contains(w)).count();
            // One shared word is not a match: two are needed, or no fact is
            // given at all.
            // A fact about exactly this game is already narrow, so one shared
            // word is enough for it; every other fact needs two.
            let needed = if r.kind.as_deref() == Some("game-specific") {
                1
            } else {
                MIN_SHARED_WORDS
            };
            (hits >= needed).then_some((hits, r))
        })
        .collect();
    // Most matching words first; the id keeps equal scores in a fixed order.
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    scored
        .into_iter()
        .take(max)
        .map(|(_, r)| format!("{} ({GROUNDED_SOURCE})", r.text))
        .collect()
}

/// How many question words a fact must share before it is offered to the model.
const MIN_SHARED_WORDS: usize = 2;
/// The only source the model and the person see for a grounded fact: internal
/// file and folder names never leave the program.
const GROUNDED_SOURCE: &str = "Mr Wizzy's checked notes";

pub fn about_collection(summary: &CollectionSummary) -> Vec<Fact> {
    let src = "your library, as EmuWiz currently sees it";
    let mut out = Vec::new();
    let mut add = |id: &str, statement: String| {
        out.push(Fact {
            id: format!("collection.{id}"),
            statement,
            source: src.to_string(),
            kind: FactKind::ThisMachine,
            evidence: None,
        })
    };
    if let Some(n) = summary.games {
        add("games", format!("You have {n} games in your collection."));
    }
    if let Some(n) = summary.verified_games {
        add(
            "verified",
            format!("{n} of them are confirmed against a catalogue."),
        );
    }
    if !summary.emulators_known {
    } else if summary.installed_emulators.is_empty() {
        add("emulators", "No emulators were found yet.".to_string());
    } else {
        add(
            "emulators",
            format!(
                "Emulators found: {}.",
                summary.installed_emulators.join(", ")
            ),
        );
    }
    if !summary.missing_bios.is_empty() {
        add(
            "missing-bios",
            format!("Missing system files: {}.", summary.missing_bios.join(", ")),
        );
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
        let lines = INDEX
            .lines()
            .chain(GOALS.lines())
            .chain(GAMES.lines())
            .chain(FALLBACKS.lines())
            .filter(|l| !l.trim().is_empty())
            .count();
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
    const ACTION_IDS: &[&str] = &[
        "open-ask-ai-setup",
        "check-emulator-updates",
        // MORPHEUS adds these two with the cheat assistant page.
        "start-guided-cheat-search",
        "open-cheat-finder",
    ];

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
    fn every_kind_is_a_known_word() {
        for r in rows() {
            let ok = matches!(
                r.kind.as_deref(),
                None | Some("universal" | "app" | "machine" | "game-specific")
            );
            assert!(ok, "{}: unknown kind {:?}", r.id, r.kind);
        }
    }

    #[test]
    fn what_was_seen_on_this_computer_is_marked_so() {
        let a = answer("nes-core", &ctx(Some("nes")));
        assert!(a.facts.iter().any(|f| f.kind == FactKind::ThisMachine));
        assert!(a.facts.iter().any(|f| f.kind == FactKind::Universal));
        let given = CollectionSummary {
            games: Some(3),
            ..Default::default()
        };
        assert!(
            about_collection(&given)
                .iter()
                .all(|f| f.kind == FactKind::ThisMachine)
        );
    }

    #[test]
    fn a_goal_script_is_in_order_and_marks_what_is_not_possible_yet() {
        let steps = goal_steps("lives");
        assert!(steps.len() >= 3);
        assert!(steps[0].text.contains("lives"));
        assert!(steps.iter().all(|s| s.why.is_some()));
        assert!(goal_steps("moon_jump").iter().any(|s| s.coming));
        assert!(goal_steps("no_such_goal").is_empty());
    }

    #[test]
    fn a_goal_script_never_gives_a_known_answer_it_has_not_checked() {
        for r in rows()
            .iter()
            .filter(|r| r.topic.starts_with("cheat-assistant.goal."))
        {
            assert_ne!(r.kind.as_deref(), Some("machine"), "{}", r.id);
        }
        let a = answer("cheat-assistant.goal.lives", &ctx(None));
        assert_ne!(a.confidence, Confidence::Known);
    }

    fn game<'a>(title: &'a str) -> PageContext<'a> {
        PageContext {
            page_id: "cheat-finder",
            game: Some(GameRef { title }),
            system: Some("nes"),
            ..Default::default()
        }
    }

    #[test]
    fn a_confirmed_game_fact_is_used_for_exactly_that_game() {
        let a = answer(
            "cheat-assistant.verified",
            &game("Super Mario Bros. (World)"),
        );
        assert_eq!(a.confidence, Confidence::Known);
        assert!(a.text.contains("0x075A"));
        assert!(a.facts.iter().all(|f| f.kind == FactKind::ThisGame));
        assert!(!a.text.contains("Mega Man"));
    }

    #[test]
    fn a_game_fact_is_not_used_for_a_different_game_or_no_game() {
        for c in [game("Super Mario Bros. 3 (USA)"), ctx(Some("nes"))] {
            let a = answer("cheat-assistant.verified", &c);
            assert_eq!(a.confidence, Confidence::Unknown);
            assert!(a.facts.is_empty());
            assert_eq!(a.text, "That has not been tested with this game yet.");
        }
    }

    #[test]
    fn a_game_fact_always_says_how_it_was_confirmed() {
        let a = answer(
            "cheat-assistant.verified",
            &game("Super Mario Bros. (World)"),
        );
        assert!(a.facts.iter().all(|f| f.evidence.is_some()));
        let lives = a
            .facts
            .iter()
            .find(|f| f.statement.contains("0x075A"))
            .unwrap();
        assert_eq!(lives.evidence.as_deref(), Some("CONFIRMED by a write test"));
        let y = a
            .facts
            .iter()
            .find(|f| f.statement.contains("0x00CE"))
            .unwrap();
        assert!(
            y.evidence
                .as_deref()
                .unwrap()
                .contains("direct write reverted")
        );
    }

    #[test]
    fn fallback_tips_keep_bigbrains_status_and_stay_with_their_game() {
        let topic = "cheat-assistant.search-fallback";
        let general = answer(topic, &ctx(Some("nes")));
        assert!(!general.facts.is_empty());
        assert!(
            general.facts.iter().all(|f| f.kind != FactKind::ThisGame),
            "a game's own tip must not show for no game"
        );
        // Some tips are only technique ideas, so the answer is not "known".
        assert_eq!(general.confidence, Confidence::Partial);
        let mario = answer(topic, &game("Super Mario Bros. (World)"));
        assert!(mario.facts.iter().any(|f| f.kind == FactKind::ThisGame));
        assert!(
            mario
                .facts
                .iter()
                .all(|f| !f.statement.contains("Mega Man"))
        );
        assert!(
            mario
                .facts
                .iter()
                .filter(|f| f.kind == FactKind::ThisGame)
                .all(|f| f.evidence.is_some())
        );
    }

    #[test]
    fn every_offered_finder_step_is_one_the_finder_accepts() {
        for ok in [
            "start unknown",
            "start exact 7",
            "narrow decreased-by 1",
            "narrow same",
            "type u16",
        ] {
            assert!(is_finder_op(ok), "{ok}");
        }
        for bad in [
            "narrow between 1 2",
            "scan pointers",
            "type u128",
            "narrow decreased-by x",
            "",
        ] {
            assert!(!is_finder_op(bad), "{bad}");
        }
        for r in rows() {
            for o in &r.ops {
                assert!(is_finder_op(&o.op), "{}: {}", r.id, o.op);
            }
        }
    }

    #[test]
    fn a_tip_offers_a_button_that_runs_a_step_and_a_plain_tip_does_not() {
        let tips = answer("cheat-assistant.search-fallback", &ctx(None));
        let runs: Vec<&str> = tips.next.iter().filter_map(|n| n.op.as_deref()).collect();
        assert!(runs.contains(&"narrow decreased-by 1"));
        assert!(runs.contains(&"type u16"));
        assert!(
            tips.next
                .iter()
                .filter(|n| n.op.is_some())
                .all(|n| n.target == Target::Action("run-finder-op".into()))
        );
        // A page button never carries a step.
        let page = answer("nes-core", &ctx(Some("nes")));
        assert!(page.next.iter().all(|n| n.op.is_none()));
    }

    #[test]
    fn grounding_returns_only_verified_facts_that_fit_the_question() {
        let none = ctx(None);
        // Only verified, and only what the question is about.
        let lines = grounding(&none, "Are cheats safe to use?", 4);
        assert!(!lines.is_empty() && lines.len() <= 4);
        assert!(lines.iter().all(|l| l.ends_with(')')));
        let verified: Vec<String> = rows()
            .iter()
            .filter(|r| r.status == "verified")
            .map(|r| format!("{} ({GROUNDED_SOURCE})", r.text))
            .collect();
        assert!(lines.iter().all(|l| verified.contains(l)));
        // No internal file or folder name is ever shown as a source.
        assert!(
            lines
                .iter()
                .all(|l| !l.contains("bigbrain") && !l.contains("docs/") && !l.contains(".md"))
        );
        // A single shared word is not enough.
        assert!(grounding(&none, "cheats", 4).is_empty());
        // A question that matches nothing returns nothing, not a guess.
        assert!(grounding(&none, "zxqv plorf", 4).is_empty());
        assert!(grounding(&none, "", 4).is_empty());
        assert!(grounding(&none, "cheats safe", 0).is_empty());
        // Same question, same order.
        assert_eq!(lines, grounding(&none, "Are cheats safe to use?", 4));
    }

    #[test]
    fn an_ordinary_question_still_finds_its_fact_with_two_words_needed() {
        let none = ctx(None);
        let has = |question: &str, id_text: &str| {
            let lines = grounding(&none, question, 4);
            let row = rows().iter().find(|r| r.id == id_text).unwrap();
            lines.iter().any(|l| l.starts_with(&row.text))
        };
        // Plural or singular, the same fact.
        assert!(has(
            "How do I update all catalogues?",
            "catalogues.update-all"
        ));
        assert!(has(
            "Does recognising a system mean I have its catalogue?",
            "catalogues.recognised-is-not-supported"
        ));
        assert!(has(
            "How do I undo an installed cheat?",
            "cheats.undo-install"
        ));
        // One meaningful word is not enough: no fact, so the model says it
        // does not know instead of being handed something loosely related.
        assert!(grounding(&none, "Where are my saves?", 4).is_empty());
    }

    #[test]
    fn grounding_keeps_a_games_own_facts_to_that_game() {
        let q = "Where is the lives value stored?";
        let other = grounding(&game("Super Mario Bros. 3 (USA)"), q, 6);
        assert!(other.iter().all(|l| !l.contains("0x075A")));
        let mario = grounding(&game("Super Mario Bros. (World)"), q, 6);
        assert!(mario.iter().any(|l| l.contains("0x075A")), "{mario:?}");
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
        assert!(
            a.facts
                .iter()
                .all(|f| !f.source.is_empty() && !f.id.is_empty())
        );
        assert!(a.facts.iter().any(|f| f.id == "core.fceumm-is-mesen"));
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
        assert!(none.is_empty(), "nothing given, nothing said");
        let some = about_collection(&CollectionSummary {
            games: Some(12),
            verified_games: Some(5),
            emulators_known: true,
            installed_emulators: vec!["RetroArch".into()],
            missing_bios: vec!["PS2 BIOS".into()],
            ..Default::default()
        });
        assert_eq!(some.len(), 4);
        assert!(some[0].statement.contains("12"));
    }
}
