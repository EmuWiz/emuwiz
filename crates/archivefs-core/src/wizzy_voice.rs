//! Mr Wizzy's voice: short, friendly lines for the moments around an answer.
//! Friendly and a little witty, with a retro-gaming wink, never during a
//! problem. The facts themselves come from [`crate::facts`]; this only adds
//! warmth around them and never states anything about a game or setting.
//!
//! Pure and deterministic: the caller passes a counter (for example how many
//! answers have been shown) and the line last shown, and the same line is
//! never picked twice in a row. Moments where something has gone wrong or data
//! is at stake have no jokes at all.

/// When a line is wanted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    /// Opening the Ask page.
    Greeting,
    /// A step went well and the person can carry on.
    Progress,
    /// A cheat or setting was found and confirmed.
    Success,
    /// Nothing known for the question.
    DontKnow,
    /// Before a temporary test: reassurance about saves and restoring.
    Safety,
    /// Something failed or data is at stake: plain and calm, no wit.
    Problem,
}

impl Moment {
    /// Whether a light joke is ever appropriate for this moment.
    pub const fn allows_wit(self) -> bool {
        matches!(self, Self::Greeting | Self::Progress | Self::Success)
    }

    fn lines(self) -> &'static [&'static str] {
        match self {
            Self::Greeting => &[
                "Hello! Mr Wizzy here. Ask me anything about your games, emulators, saves or cheats.",
                "Welcome back! Pick a question, or tell me what you're trying to do.",
                "Ready when you are. What shall we sort out first?",
                "Press start! What can I help you with?",
            ],
            Self::Progress => &[
                "Nicely done. On to the next step.",
                "That's one checkpoint down.",
                "Good. That narrows it down.",
                "Got it. Here's what comes next.",
            ],
            Self::Success => &[
                "Found it, and you confirmed it. That's a proper win.",
                "That one works. Extra life earned.",
                "Brilliant, that's confirmed and saved.",
                "Done and checked. Nicely played.",
            ],
            Self::DontKnow => &[
                "I don't know that one yet, and I won't guess.",
                "I haven't got that written down yet, so I'd rather not make it up.",
                "That's not something I can vouch for yet.",
            ],
            Self::Safety => &[
                "I'll try this on a scratch copy, so your saves stay untouched, and you can put it back.",
                "This is only a temporary test. Your real saves aren't touched, and it can be restored.",
            ],
            Self::Problem => &[
                "That didn't work. Nothing of yours was changed. Here's what I can see.",
                "Something went wrong, and your files are safe. Let's look at what happened.",
            ],
        }
    }
}

/// Picks the line for `moment`. `counter` varies the choice from call to call;
/// `last` is the line shown last, which is never repeated when another exists.
pub fn line(moment: Moment, counter: usize, last: Option<&str>) -> &'static str {
    let lines = moment.lines();
    let first = counter % lines.len();
    (0..lines.len())
        .map(|k| lines[(first + k) % lines.len()])
        .find(|l| Some(*l) != last)
        .unwrap_or(lines[first])
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Moment; 6] = [
        Moment::Greeting,
        Moment::Progress,
        Moment::Success,
        Moment::DontKnow,
        Moment::Safety,
        Moment::Problem,
    ];

    #[test]
    fn he_is_always_called_mr_wizzy() {
        for m in ALL {
            for l in m.lines() {
                for (at, _) in l.match_indices("Wizzy") {
                    assert!(l[..at].ends_with("Mr "), "{l}");
                }
            }
        }
    }

    #[test]
    fn the_same_line_is_never_shown_twice_in_a_row() {
        for m in ALL {
            for counter in 0..20 {
                let a = line(m, counter, None);
                assert_ne!(line(m, counter, Some(a)), a, "{m:?}");
            }
        }
    }

    #[test]
    fn a_counter_gives_variety() {
        for m in [Moment::Greeting, Moment::Progress, Moment::Success] {
            let mut seen: Vec<&str> = (0..8).map(|c| line(m, c, None)).collect();
            seen.sort_unstable();
            seen.dedup();
            assert!(seen.len() >= 3, "{m:?}");
        }
    }

    #[test]
    fn no_wit_when_something_went_wrong_or_data_is_at_stake() {
        for m in [Moment::DontKnow, Moment::Safety, Moment::Problem] {
            assert!(!m.allows_wit());
        }
        for l in Moment::Problem.lines().iter().chain(Moment::Safety.lines()) {
            assert!(!l.contains('!'), "{l}");
        }
    }

    #[test]
    fn safety_lines_always_say_saves_are_safe_and_it_can_be_restored() {
        for l in Moment::Safety.lines() {
            assert!(l.contains("saves"), "{l}");
            assert!(l.contains("restored") || l.contains("put it back"), "{l}");
        }
    }

    #[test]
    fn a_line_never_claims_a_result() {
        // Success wording is only for something the person confirmed; the
        // other moments must not sound like a finished result.
        for m in [Moment::Greeting, Moment::Progress, Moment::DontKnow] {
            for l in m.lines() {
                assert!(!l.to_lowercase().contains("confirmed"), "{l}");
            }
        }
    }
}
