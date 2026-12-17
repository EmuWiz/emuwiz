//! B1: what to try when a straightforward search finds nothing. Fixed rules,
//! no AI needed: the assistant (and Mr Wizzy, when a model is running) offer
//! these in order. A displayed number is not always the stored number: games
//! keep one less than shown, scaled values, timers that count down, or a
//! value that changes every frame.
//!
//! Pure data and one function; nothing searches or writes here.

use super::assistant_goals::{Answer, Goal, Kind, SearchKind};

/// A different way to search, with the words for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alternative {
    pub title: &'static str,
    /// One plain sentence: what to do and why.
    pub say: &'static str,
    /// The existing Finder search it maps to (the facade runs it).
    pub search: Retry,
    /// A real game where this was seen working (recorded evidence), or
    /// `None`: a sound technique that has not been tried here.
    pub seen: Option<&'static str>,
}

/// What the facade does to try it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// Search again with another value width (8, 16 or 32 bits).
    Width(u8),
    /// Search again treating the value as signed.
    Signed,
    /// Search again as a decimal number.
    Decimal,
    /// Search again as a whole number (8-bit, then wider).
    WholeNumber,
    /// Do not type the number: start without one and use relative answers.
    StartWithoutNumber,
    /// Answer with a relative change instead of an exact number.
    Relative(Answer),
    /// Ask for the exact number plus or minus a small offset.
    OffsetFromShown(i8),
    /// The value keeps changing by itself: compare over several short steps.
    ContinuouslyChanging,
}

fn alt(title: &'static str, say: &'static str, search: Retry) -> Alternative {
    Alternative {
        title,
        say,
        search,
        seen: None,
    }
}

fn seen(mut a: Alternative, game: &'static str) -> Alternative {
    a.seen = Some(game);
    a
}

/// Ordered alternatives after a search ended with nothing (or when the
/// remaining places do not behave). Order: cheapest and most common first.
pub fn alternatives(goal: Goal, how_started: SearchKind) -> Vec<Alternative> {
    let exact = matches!(how_started, SearchKind::Start { exact: true, .. });
    let kind = match how_started {
        SearchKind::Start { kind, .. } => Some(kind),
        _ => None,
    };
    let mut out = Vec::new();
    if exact {
        out.push(alt(
            "Search without typing a number",
            "The number on screen may not be the number the game stores. Start again without a number and answer only whether it went up or down.",
            Retry::StartWithoutNumber,
        ));
        out.push(seen(
            alt(
                "Try one less than shown",
                "Some games keep one less than the number you see (a counter that shows 3 may hold 2).",
                Retry::OffsetFromShown(-1),
            ),
            "Seen in Super Mario Bros. (NES)",
        ));
        out.push(alt(
            "Try one more than shown",
            "Some games keep one more than the number you see.",
            Retry::OffsetFromShown(1),
        ));
    }
    if kind != Some(Kind::Decimal) {
        out.push(alt(
            "Try a wider number",
            "Big numbers need more room. Search again as a 16-bit number, then a 32-bit one.",
            Retry::Width(16),
        ));
        out.push(seen(
            alt(
                "Try a number that can be negative",
                "Speeds, positions and some counters can be negative. Search again as a signed number.",
                Retry::Signed,
            ),
            "Seen in Super Mario Bros. (NES): upward speed is negative",
        ));
    }
    if kind == Some(Kind::Decimal) {
        out.push(alt(
            "Try a whole number",
            "Older games often keep speeds and positions as whole numbers. Search again as a whole number, then a wider one.",
            Retry::WholeNumber,
        ));
        out.push(alt(
            "Try a number that can be negative",
            "Up and left are often negative. Search again as a signed whole number.",
            Retry::Signed,
        ));
    } else {
        out.push(alt(
            "Try a decimal number",
            "Some games keep speed, position or health as a decimal number. Search again as a decimal.",
            Retry::Decimal,
        ));
    }
    out.push(alt(
        "Use only up and down answers",
        "Stop typing numbers. Make the thing go up, answer that it went up; make it go down, answer that it went down.",
        Retry::Relative(Answer::Increased),
    ));
    out.push(alt(
        "It may change by itself",
        "Some values change every moment (a timer, a camera). Compare over several short steps and keep the places that change in step with what you do.",
        Retry::ContinuouslyChanging,
    ));
    // Goal-specific hints go first because they are the likeliest cause.
    let mut first = Vec::new();
    match goal {
        Goal::Invincibility => first.push(alt(
            "It may be a timer",
            "Some games count the effect down instead of keeping a flag. Answer that it went down while the effect runs.",
            Retry::Relative(Answer::Decreased),
        )),
        Goal::Lives | Goal::Ammo | Goal::Health => first.push(seen(
            alt(
                "The display may be a copy",
                "If the game puts the value straight back after a test, this place is only what is drawn on screen. Try the next one.",
                Retry::StartWithoutNumber,
            ),
            "Seen in Super Mario Bros. (NES): a position written once was overwritten",
        )),
        Goal::Gravity => first.push(alt(
            "It may not be a number you can find",
            "Many games keep gravity in their code, not in memory. The Moon jump goal changes how high you jump and is the tested way.",
            Retry::Relative(Answer::Changed),
        )),
        _ => {}
    }
    first.extend(out);
    first
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cheat_finder::assistant_goals::plan;

    fn start_of(goal: Goal) -> SearchKind {
        plan(goal)
            .steps
            .iter()
            .map(|s| s.search)
            .find(|s| matches!(s, SearchKind::Start { .. }))
            .unwrap_or(SearchKind::Info)
    }

    #[test]
    fn a_typed_number_that_finds_nothing_gets_the_displayed_is_not_stored_advice() {
        let alts = alternatives(Goal::Lives, start_of(Goal::Lives));
        let kinds: Vec<_> = alts.iter().map(|a| a.search).collect();
        assert!(kinds.contains(&Retry::StartWithoutNumber));
        assert!(kinds.contains(&Retry::OffsetFromShown(-1)));
        assert!(kinds.contains(&Retry::Width(16)));
        assert!(kinds.contains(&Retry::Signed));
        assert!(kinds.contains(&Retry::ContinuouslyChanging));
    }

    #[test]
    fn a_search_without_a_number_is_not_told_to_drop_the_number_again() {
        let alts = alternatives(Goal::MoonJump, start_of(Goal::MoonJump));
        assert!(!alts.iter().any(|a| a.search == Retry::OffsetFromShown(-1)));
        assert!(alts.iter().any(|a| a.search == Retry::Signed));
    }

    #[test]
    fn goal_specific_advice_comes_first_and_gravity_is_honest() {
        let g = alternatives(Goal::Gravity, start_of(Goal::Gravity));
        assert!(g[0].say.contains("Moon jump"));
        let i = alternatives(Goal::Invincibility, start_of(Goal::Invincibility));
        assert_eq!(i[0].search, Retry::Relative(Answer::Decreased));
    }

    #[test]
    fn only_what_was_recorded_in_a_real_game_says_it_was_seen() {
        let lives = alternatives(Goal::Lives, start_of(Goal::Lives));
        let seen: Vec<_> = lives.iter().filter(|a| a.seen.is_some()).collect();
        assert!(seen.iter().any(|a| a.search == Retry::OffsetFromShown(-1)));
        assert!(
            lives
                .iter()
                .find(|a| a.search == Retry::Width(16))
                .unwrap()
                .seen
                .is_none()
        );
    }

    #[test]
    fn every_goal_has_alternatives_in_plain_words() {
        for goal in Goal::ALL {
            let alts = alternatives(goal, start_of(goal));
            assert!(alts.len() >= 4, "{goal:?}");
            for a in alts {
                for text in [a.title, a.say] {
                    assert!(!text.trim().is_empty());
                    for banned in ["database", "provenance", "Wizzy", "0x"] {
                        assert!(!text.contains(banned), "{text}");
                    }
                }
            }
        }
    }
}
