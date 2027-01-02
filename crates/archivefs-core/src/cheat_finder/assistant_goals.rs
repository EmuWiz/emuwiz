//! B1: guided goal plans for the Advanced Cheat Assistant. A plan is plain
//! data: the question steps for one goal, each saying what to do in the game
//! and why, and which existing Cheat Finder search it uses. The pages render
//! the words; the session facade runs the searches. Nothing here searches or
//! writes memory.
//!
//! Honesty: every step carries a [`Tested`] state. Only what BigBrain
//! recorded as verified in a real game is marked so, and then for that game
//! only; everything else says it has not been tested.

/// What the person wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Goal {
    Lives,
    Health,
    Invincibility,
    Ammo,
    Speed,
    Gravity,
    MoonJump,
    Flight,
    FreeCamera,
    LevelSelect,
    CharacterModifiers,
    Collision,
}

impl Goal {
    pub const ALL: [Self; 12] = [
        Self::Health,
        Self::Lives,
        Self::Ammo,
        Self::Invincibility,
        Self::Speed,
        Self::MoonJump,
        Self::Flight,
        Self::Gravity,
        Self::FreeCamera,
        Self::LevelSelect,
        Self::CharacterModifiers,
        Self::Collision,
    ];

    /// A short stable name for records and requests (`lives`, `moon_jump`, ...).
    pub fn id(self) -> &'static str {
        match self {
            Self::Lives => "lives",
            Self::Health => "health",
            Self::Invincibility => "invincibility",
            Self::Ammo => "ammo",
            Self::Speed => "speed",
            Self::Gravity => "gravity",
            Self::MoonJump => "moon_jump",
            Self::Flight => "flight",
            Self::FreeCamera => "free_camera",
            Self::LevelSelect => "level_select",
            Self::CharacterModifiers => "character_modifiers",
            Self::Collision => "collision",
        }
    }

    /// The goal with this id, if there is one.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.id() == id)
    }

    /// The card title.
    pub fn title(self) -> &'static str {
        match self {
            Self::Lives => "Infinite lives",
            Self::Health => "Infinite health",
            Self::Invincibility => "Invincibility",
            Self::Ammo => "Infinite ammunition",
            Self::Speed => "Super speed",
            Self::Gravity => "Change gravity",
            Self::MoonJump => "Moon jump",
            Self::Flight => "Flight",
            Self::FreeCamera => "Free camera",
            Self::LevelSelect => "Level select",
            Self::CharacterModifiers => "Change your character",
            Self::Collision => "Walk through walls",
        }
    }
}

/// What kind of number the game probably keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A whole number the person can read on screen.
    WholeNumber,
    /// A number the person cannot read (speed, position, gravity).
    Hidden,
    /// A decimal number (usually speed, position, gravity).
    Decimal,
}

/// How a step uses the existing Cheat Finder (the facade maps each to a
/// `script::Command`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKind {
    /// Take the first snapshot. `Exact` when the person types the number
    /// they see; `Unknown` otherwise.
    Start { kind: Kind, exact: bool },
    /// Keep the places that moved this way since the last answer.
    Narrow(Answer),
    /// Show the best few, ranked.
    Rank,
    /// Change one value for a moment, on a scratch copy, then restore.
    TemporaryTest,
    /// Keep the cheat once the person saw the game change.
    Save,
    /// Not a search: guidance only (look it up, check the version).
    Info,
}

/// What the person tells the assistant happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// The value is exactly this number (typed by the person).
    Exactly,
    Changed,
    Unchanged,
    Increased,
    Decreased,
    IncreasedByOne,
    DecreasedByOne,
}

/// What a step should leave on screen, for the progress line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expectation {
    /// Fewer places than before.
    FewerCandidates,
    /// A short list worth testing.
    ShortList,
    /// The game visibly changes, and then is put back.
    GameChanges,
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tested {
    /// Worked in a real game on a scratch copy (named in `note`).
    Verified,
    /// A sound technique, not yet tried here.
    NotTested,
    /// Needs a feature that is not built yet.
    Planned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub title: &'static str,
    pub do_in_game: &'static str,
    pub why: &'static str,
    pub search: SearchKind,
    pub expect: Expectation,
    pub tested: Tested,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalPlan {
    pub goal: Goal,
    pub steps: Vec<Step>,
    /// One honest line about how far this plan has been proven.
    pub note: &'static str,
}

const fn step(
    title: &'static str,
    do_in_game: &'static str,
    why: &'static str,
    search: SearchKind,
    expect: Expectation,
    tested: Tested,
) -> Step {
    Step {
        title,
        do_in_game,
        why,
        search,
        expect,
        tested,
    }
}

const WHOLE: SearchKind = SearchKind::Start {
    kind: Kind::WholeNumber,
    exact: true,
};
const HIDDEN: SearchKind = SearchKind::Start {
    kind: Kind::Hidden,
    exact: false,
};
const DECIMAL: SearchKind = SearchKind::Start {
    kind: Kind::Decimal,
    exact: false,
};
const NT: Tested = Tested::NotTested;

fn test_and_save() -> [Step; 2] {
    [
        step(
            "Try it for a moment",
            "Pick the top place, then let EmuWiz change it for a moment. Watch the game.",
            "EmuWiz keeps setting the value for a few seconds, then puts it back, and your saves are never touched. If the game changes it straight back, this place is probably only a copy used for display.",
            SearchKind::TemporaryTest,
            Expectation::GameChanges,
            NT,
        ),
        step(
            "Keep it",
            "If the game changed the way you wanted, keep the cheat.",
            "Saved with the game version and emulator it worked on, so it is only used where it is known to work.",
            SearchKind::Save,
            Expectation::Nothing,
            NT,
        ),
    ]
}

fn finish(goal: Goal, mut steps: Vec<Step>, note: &'static str) -> GoalPlan {
    steps.push(step(
        "See the best places",
        "Look at the short list EmuWiz found.",
        "EmuWiz puts the most likely places first, but the real one is not always first, so try a few from the top.",
        SearchKind::Rank,
        Expectation::ShortList,
        NT,
    ));
    steps.extend(test_and_save());
    GoalPlan { goal, steps, note }
}

/// The plan for one goal. Plans ask for at least two repeats of the same
/// action before a test: repeating cuts the candidates fastest.
pub fn plan(goal: Goal) -> GoalPlan {
    use Answer::*;
    use Expectation::FewerCandidates as Fewer;
    match goal {
        Goal::Lives => finish(
            goal,
            vec![
                step(
                    "Note your lives",
                    "Look at your lives counter and remember the number.",
                    "Lives are shown as a whole number, so the game keeps that number somewhere.",
                    WHOLE,
                    Fewer,
                    NT,
                ),
                step(
                    "Lose a life",
                    "Lose one life on purpose, then tell EmuWiz the new number. If nothing is found, some games keep one less than the number shown, so try answering that it went down by one.",
                    "Only the real counter drops by exactly one.",
                    SearchKind::Narrow(Exactly),
                    Fewer,
                    NT,
                ),
                step(
                    "Do it once more",
                    "Lose another life and give the new number again.",
                    "Repeating leaves only a handful of places.",
                    SearchKind::Narrow(Exactly),
                    Fewer,
                    NT,
                ),
            ],
            "A lives counter was confirmed in one game (Super Mario Bros., NES). Other games are not tested.",
        ),
        Goal::Health => finish(
            goal,
            vec![
                step(
                    "Start the search",
                    "Stay in the game with full health. If you can read the number, enter it; otherwise start without one.",
                    "Health is often a small whole number, sometimes a decimal. Some games show a bar instead of a number; then start without a number.",
                    WHOLE,
                    Fewer,
                    NT,
                ),
                step(
                    "Get hurt",
                    "Take one hit, then tell EmuWiz that your health went down.",
                    "The real health value drops when you are hit.",
                    SearchKind::Narrow(Decreased),
                    Fewer,
                    NT,
                ),
                step(
                    "Wait a moment",
                    "Do nothing for a few seconds without getting hit.",
                    "Places that keep changing on their own are not health.",
                    SearchKind::Narrow(Unchanged),
                    Fewer,
                    NT,
                ),
                step(
                    "Get hurt again",
                    "Take another hit and answer the same way.",
                    "A second hit removes most false matches.",
                    SearchKind::Narrow(Decreased),
                    Fewer,
                    NT,
                ),
            ],
            "Health was confirmed in one game (Mega Man, NES). Other games are not tested.",
        ),
        Goal::Invincibility => finish(
            goal,
            vec![
                step(
                    "Start the search",
                    "Play normally, not invincible.",
                    "Invincibility is usually a flag that is off by default.",
                    HIDDEN,
                    Fewer,
                    NT,
                ),
                step(
                    "Become invincible",
                    "Pick up a star or a shield, then tell EmuWiz it changed.",
                    "The flag changes when the effect is on.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
                step(
                    "Stay invincible",
                    "Wait while it is still active and answer that nothing changed.",
                    "The real flag stays steady while the effect lasts. Some games count the effect down instead; if nothing is found, try answering that it went down.",
                    SearchKind::Narrow(Unchanged),
                    Fewer,
                    NT,
                ),
                step(
                    "Let it run out",
                    "Wait for the effect to end, then tell EmuWiz it changed.",
                    "The flag goes back when the effect ends.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
            ],
            "Not tested in a real game yet.",
        ),
        Goal::Ammo => finish(
            goal,
            vec![
                step(
                    "Note your ammunition",
                    "Look at your ammunition and remember the number.",
                    "Ammunition is shown as a whole number.",
                    WHOLE,
                    Fewer,
                    NT,
                ),
                step(
                    "Fire once",
                    "Fire one shot and enter the new number.",
                    "The counter usually drops by one per shot (some weapons use more).",
                    SearchKind::Narrow(Exactly),
                    Fewer,
                    NT,
                ),
                step(
                    "Fire again",
                    "Fire another shot and enter the number again.",
                    "Repeating leaves only a handful of places.",
                    SearchKind::Narrow(Exactly),
                    Fewer,
                    NT,
                ),
            ],
            "Not tested in a real game yet.",
        ),
        Goal::Speed => finish(
            goal,
            vec![
                step(
                    "Start the search",
                    "Stand still in the game.",
                    "Speed can be a decimal or a whole number you cannot read; older games often use whole numbers, so try both if one finds nothing.",
                    DECIMAL,
                    Fewer,
                    NT,
                ),
                step(
                    "Walk",
                    "Walk, then tell EmuWiz the value changed.",
                    "Speed changes when you move.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
                step(
                    "Stop",
                    "Stand still again and answer that nothing changed.",
                    "Speed goes back when you stop.",
                    SearchKind::Narrow(Unchanged),
                    Fewer,
                    NT,
                ),
                step(
                    "Walk again",
                    "Walk once more and answer that it changed.",
                    "A second walk removes most false matches.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
                step(
                    "Run",
                    "Run, then tell EmuWiz it went up.",
                    "Running is faster than walking.",
                    SearchKind::Narrow(Increased),
                    Fewer,
                    NT,
                ),
            ],
            "Not tested in a real game yet.",
        ),
        Goal::Gravity => finish(
            goal,
            vec![
                step(
                    "Start the search",
                    "Stand on the ground.",
                    "Some games keep gravity as a number you can find; many do not.",
                    DECIMAL,
                    Fewer,
                    NT,
                ),
                step(
                    "Fall",
                    "Jump or drop and, while falling, answer that nothing changed.",
                    "Gravity itself stays steady while you fall, unlike your height.",
                    SearchKind::Narrow(Unchanged),
                    Fewer,
                    NT,
                ),
                step(
                    "Fall again",
                    "Jump or drop a second time and answer that nothing changed while falling.",
                    "A second fall removes most false matches.",
                    SearchKind::Narrow(Unchanged),
                    Fewer,
                    NT,
                ),
                step(
                    "Go somewhere different",
                    "Go to an area where things fall differently, such as water, and answer that it changed.",
                    "If the game keeps gravity as a number, only that number differs there.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
            ],
            "Gravity was not found in the one game tried (Super Mario Bros.), so this may not work. The Moon jump goal is the tested way to change how high you jump.",
        ),
        Goal::MoonJump => finish(
            goal,
            vec![
                step(
                    "Start the search",
                    "Stand on the ground.",
                    "Jump height comes from your vertical speed, which is usually zero on the ground. Which direction counts as up differs between games (Super Mario Bros. uses a negative number), so judge by what you see.",
                    HIDDEN,
                    Fewer,
                    NT,
                ),
                step(
                    "Jump",
                    "Jump and, while rising, tell EmuWiz the value changed.",
                    "Vertical speed is not zero in the air.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
                step(
                    "Land",
                    "Land and stand still, then answer that it is back to its first value.",
                    "It returns to zero on the ground.",
                    SearchKind::Narrow(Unchanged),
                    Fewer,
                    NT,
                ),
                step(
                    "Jump again",
                    "Jump a second time and answer that it changed.",
                    "A second jump removes most false matches.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
            ],
            "The vertical speed was confirmed in one game (Super Mario Bros., NES): writing a steady upward value while jump was held kept Mario rising. These search steps are not tested yet, and other games are not tested.",
        ),
        Goal::Flight => finish(
            goal,
            vec![
                step(
                    "Start the search",
                    "Stand on the ground.",
                    "Flying means holding your vertical speed upward. Which direction counts as up differs between games, so judge by what you see.",
                    HIDDEN,
                    Fewer,
                    NT,
                ),
                step(
                    "Jump",
                    "Jump and tell EmuWiz the value changed while you rise.",
                    "Vertical speed is not zero in the air.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
                step(
                    "Land",
                    "Land and answer that it is back to its first value.",
                    "It returns to zero on the ground.",
                    SearchKind::Narrow(Unchanged),
                    Fewer,
                    NT,
                ),
                step(
                    "Jump again",
                    "Jump once more and answer that it changed.",
                    "A second jump removes most false matches.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
            ],
            "Worked in one game (Super Mario Bros., NES): writing a steady upward speed every frame while jump was held made Mario rise off the screen. Doing it only while a button is held needs that game's controller address and is tested in one game only.",
        ),
        Goal::FreeCamera => finish(
            goal,
            vec![
                step(
                    "Start the search",
                    "Stand still with the camera still.",
                    "Camera position is often a set of decimal numbers.",
                    DECIMAL,
                    Fewer,
                    NT,
                ),
                step(
                    "Turn the camera",
                    "Move the camera and tell EmuWiz it changed.",
                    "The camera numbers change when it moves.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
                step(
                    "Hold still",
                    "Keep the camera still and answer that nothing changed.",
                    "Places that keep moving are not the camera.",
                    SearchKind::Narrow(Unchanged),
                    Fewer,
                    NT,
                ),
                step(
                    "Turn it again",
                    "Move the camera again and answer that it changed.",
                    "A second move removes most false matches.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
            ],
            "Not guaranteed: many games recompute the camera every frame. Not tested yet.",
        ),
        Goal::LevelSelect => GoalPlan {
            goal,
            steps: vec![
                step(
                    "Look for a ready-made one",
                    "Check the Museum and the cheats list for this game first.",
                    "Level selects are often already known, which is quicker than searching.",
                    SearchKind::Info,
                    Expectation::Nothing,
                    NT,
                ),
                step(
                    "Check your game version",
                    "Make sure your copy is the same version as the one the cheat was made for.",
                    "A code for one version can break another.",
                    SearchKind::Info,
                    Expectation::Nothing,
                    NT,
                ),
                step(
                    "Start the search",
                    "Note the level number you are on and enter it.",
                    "The current level is usually a small whole number.",
                    WHOLE,
                    Fewer,
                    NT,
                ),
                step(
                    "Go to the next level",
                    "Finish the level and tell EmuWiz the number went up by one.",
                    "The real level number rises by one.",
                    SearchKind::Narrow(IncreasedByOne),
                    Fewer,
                    NT,
                ),
                step(
                    "Go to the next one again",
                    "Finish another level and answer the same way.",
                    "Repeating leaves only a handful of places.",
                    SearchKind::Narrow(IncreasedByOne),
                    Fewer,
                    NT,
                ),
                step(
                    "See the best places",
                    "Look at the short list.",
                    "EmuWiz puts the most likely places first, but the real one is not always first, so try a few from the top.",
                    SearchKind::Rank,
                    Expectation::ShortList,
                    NT,
                ),
                test_and_save()[0].clone(),
                test_and_save()[1].clone(),
            ],
            note: "A known level-select code was seen working in one game (Contra Hard Corps, Genesis). Searching for a new one is not tested yet.",
        },
        Goal::CharacterModifiers => finish(
            goal,
            vec![
                step(
                    "Start the search",
                    "Note the number for the thing you want to change (a level, a skill, a count) and enter it.",
                    "These are often small whole numbers.",
                    WHOLE,
                    Fewer,
                    NT,
                ),
                step(
                    "Change it in the game",
                    "Change it normally in the game and tell EmuWiz it changed.",
                    "The real value changes with it.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
                step(
                    "Change it again",
                    "Change it a second time in the game and answer that it changed.",
                    "A second change removes most false matches.",
                    SearchKind::Narrow(Changed),
                    Fewer,
                    NT,
                ),
                step(
                    "Leave it alone",
                    "Wait and answer that nothing changed.",
                    "Places that keep changing are not it.",
                    SearchKind::Narrow(Unchanged),
                    Fewer,
                    NT,
                ),
            ],
            "Not tested in a real game yet.",
        ),
        Goal::Collision => GoalPlan {
            goal,
            steps: vec![step(
                "Advanced goal",
                "Walking through walls usually needs a ready-made code, because most games have no setting to find.",
                "Check the cheats list for this game; EmuWiz cannot guide you step by step yet.",
                SearchKind::Info,
                Expectation::Nothing,
                Tested::Planned,
            )],
            note: "Not available as a guided search yet.",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_goal_has_a_plan_that_ends_in_test_and_save_unless_it_is_info_only() {
        for goal in Goal::ALL {
            let p = plan(goal);
            assert_eq!(p.goal, goal);
            assert!(!p.steps.is_empty(), "{goal:?}");
            if goal != Goal::Collision {
                let kinds: Vec<_> = p.steps.iter().map(|s| s.search).collect();
                assert!(kinds.contains(&SearchKind::TemporaryTest), "{goal:?}");
                assert_eq!(kinds.last(), Some(&SearchKind::Save), "{goal:?}");
                // A test never comes before something has been searched.
                let first_test = kinds.iter().position(|k| *k == SearchKind::TemporaryTest);
                assert!(first_test.unwrap() >= 2, "{goal:?}");
            }
        }
    }

    #[test]
    fn searching_plans_repeat_an_action_at_least_twice_before_a_test() {
        for goal in Goal::ALL {
            let p = plan(goal);
            if matches!(goal, Goal::Collision | Goal::LevelSelect) {
                continue;
            }
            let narrows: Vec<_> = p
                .steps
                .iter()
                .filter_map(|s| match s.search {
                    SearchKind::Narrow(a) => Some(a),
                    _ => None,
                })
                .collect();
            let repeated = narrows
                .iter()
                .any(|a| narrows.iter().filter(|b| *b == a).count() >= 2);
            assert!(repeated, "{goal:?} never repeats an answer");
        }
    }

    #[test]
    fn nothing_is_called_tested_except_what_was_recorded() {
        for goal in Goal::ALL {
            for s in plan(goal).steps {
                assert_ne!(s.tested, Tested::Verified, "{goal:?}");
            }
        }
        assert_eq!(plan(Goal::Collision).steps[0].tested, Tested::Planned);
    }

    #[test]
    fn the_words_are_plain_and_never_name_internals() {
        for goal in Goal::ALL {
            let p = plan(goal);
            for s in &p.steps {
                for text in [s.title, s.do_in_game, s.why] {
                    assert!(!text.trim().is_empty());
                    for banned in ["database", "provenance", "evidence", "Wizzy", "0x"] {
                        assert!(!text.contains(banned), "{goal:?}: {text}");
                    }
                }
            }
            assert!(!p.note.is_empty());
        }
    }
}
