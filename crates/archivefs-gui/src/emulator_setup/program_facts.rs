//! Facts about the programs installed on this computer, for what is drawn.
//!
//! Finding out whether a chosen emulator is still there, which other copies
//! exist, or what a search of the usual folders turns up means reading the
//! disk, and the disk may be a drive that does not answer. None of that may
//! happen while the window is being drawn. So the window asks here, with a
//! key made only of things already in memory, and is handed what is known:
//!
//! - [`Facts::Checking`]: nothing is known for this question yet. The card
//!   says "Checking…" and Play stays as it was remembered. Nothing starts.
//! - [`Facts::Known`]: the answer a worker found. When it is merely old it is
//!   still handed over while the worker looks again, so the card does not
//!   flicker back to "Checking…" every half minute.
//! - [`Facts::NotAnswering`] / [`Facts::BrokeOff`]: the look hangs or failed.
//!
//! The work is done by the existing [`Looker`] (one look at a time on a
//! thread of its own, so a hanging drive holds up one thread and nothing
//! else); this module adds the typed value, the key and the rules below.
//!
//! **The key.** A [`Subject`] holds what the answer depends on: which kind of
//! fact, for which emulator and system, the number of the saved choices
//! ([`archivefs_core::emulator_install_choice::generation`], raised on every
//! save) and a number for the folders that were searched. A changed choice or
//! folder list is a different key, so an answer worked out for the old one is
//! never shown for the new one. Nothing in the key is read from the disk: the
//! stamp of the choices file or of the chosen program is read by the worker
//! and kept inside the answer if it is wanted.
//!
//! **Display only.** These facts are for drawing. Directly before anything is
//! started, the worker that starts it checks the chosen program afresh
//! ([`must_still_hold`]); on any difference it holds with the reason and
//! never starts another program.
//!
//! A new kind of fact (xemu's, say) adds a [`FactKind`], a variant of
//! [`ProgramFacts`] and its own look; the key, the worker and the rules stay
//! as they are.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use archivefs_core::emulator_install_choice::ChosenCopyProblem;

use crate::launch_readiness_page::held_look::{Held, Looker};

/// Which question a fact answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum FactKind {
    /// Whether the copy the player chose can be used, and the other copies.
    Copies,
}

/// What a worker found out about installed programs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProgramFacts {
    /// The problem with the chosen copy (`None`: it is fine or none is
    /// chosen) and the other copies of the same emulator that were found.
    Copies {
        problem: Option<ChosenCopyProblem>,
        others: Vec<PathBuf>,
    },
}

/// What an answer depends on. Built from values already in memory.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Subject {
    pub(crate) kind: FactKind,
    /// The id the emulator's choice is saved under.
    pub(crate) emulator: String,
    /// The game's system; empty for a question about the emulator alone.
    pub(crate) platform: String,
    /// `emulator_install_choice::generation()` when asked.
    pub(crate) choices: u64,
    /// A number for the folders searched (0 when there is no list).
    pub(crate) folders: u64,
}

impl Subject {
    /// The subject as asked now: the choices' number is taken from memory.
    #[must_use]
    pub(crate) fn now(kind: FactKind, emulator: &str, platform: &str, folders: u64) -> Self {
        Self {
            kind,
            emulator: emulator.to_ascii_lowercase(),
            platform: platform.to_owned(),
            choices: archivefs_core::emulator_install_choice::generation(),
            folders,
        }
    }

    fn key(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.hash(&mut hasher);
        hasher.finish()
    }
}

/// What the window is handed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Facts {
    /// Nothing is known for this subject yet: say so, start nothing.
    Checking,
    Known(Arc<ProgramFacts>),
    /// The drive or folder does not answer.
    NotAnswering,
    /// The look itself failed; nothing is known.
    BrokeOff,
}

impl Facts {
    /// The facts, only when they are known.
    #[must_use]
    pub(crate) fn known(&self) -> Option<&ProgramFacts> {
        match self {
            Self::Known(facts) => Some(facts),
            _ => None,
        }
    }
}

/// The store the window uses.
pub(crate) fn shared() -> &'static Looker<Arc<ProgramFacts>> {
    static SHARED: OnceLock<Looker<Arc<ProgramFacts>>> = OnceLock::new();
    SHARED.get_or_init(Looker::new)
}

/// For the window: what is known for `subject`, never waiting. A new look
/// begins on a worker when the answer is missing or old; `look` is run there
/// and nowhere else.
pub(crate) fn facts(
    store: &'static Looker<Arc<ProgramFacts>>,
    subject: &Subject,
    look: impl FnOnce() -> ProgramFacts + Send + 'static,
) -> Facts {
    match store.held(subject.key(), move || Arc::new(look())) {
        Held::Known(facts) => Facts::Known(facts),
        Held::Looking => Facts::Checking,
        Held::NotAnswering => Facts::NotAnswering,
        Held::BrokeOff => Facts::BrokeOff,
    }
}

/// "Check again": every answer stands only until its next look has ended.
pub(crate) fn look_again(store: &'static Looker<Arc<ProgramFacts>>) {
    store.look_again();
}

/// The check directly before a start, run by the worker that starts: the
/// facts the person was shown against what is found afresh now. Any
/// difference means the start is held with the reason and nothing else is
/// started in its place.
///
/// # Errors
/// `Err(shown)` carrying the facts that were drawn, when they are no longer
/// what is found.
pub(crate) fn must_still_hold(
    shown: &ProgramFacts,
    now: impl FnOnce() -> ProgramFacts,
) -> Result<(), Box<ProgramFacts>> {
    if *shown == now() {
        Ok(())
    } else {
        Err(Box::new(shown.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn store() -> &'static Looker<Arc<ProgramFacts>> {
        Box::leak(Box::new(Looker::new()))
    }

    fn copies(others: &[&str]) -> ProgramFacts {
        ProgramFacts::Copies {
            problem: None,
            others: others.iter().map(PathBuf::from).collect(),
        }
    }

    fn subject(choices: u64) -> Subject {
        Subject {
            kind: FactKind::Copies,
            emulator: "cemu".into(),
            platform: "Wii U".into(),
            choices,
            folders: 0,
        }
    }

    fn until_known(
        store: &'static Looker<Arc<ProgramFacts>>,
        subject: &Subject,
        wanted: &ProgramFacts,
    ) {
        for _ in 0..500 {
            if facts(store, subject, || panic!("no new look is wanted")).known() == Some(wanted) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the answer never arrived");
    }

    /// A look that never answers: the window is handed "checking" at once,
    /// however often it asks.
    #[test]
    fn a_look_that_never_answers_does_not_hold_up_the_page() {
        let store = store();
        let (_never, stuck) = mpsc::channel::<()>();
        let asked = Instant::now();
        let first = facts(store, &subject(1), move || {
            let _ = stuck.recv();
            copies(&[])
        });
        assert_eq!(first, Facts::Checking);
        for _ in 0..50 {
            assert_ne!(
                facts(store, &subject(1), || copies(&[])).known(),
                Some(&copies(&[]))
            );
        }
        assert!(asked.elapsed() < Duration::from_secs(2));
    }

    /// An answer that is merely old stays visible while the new look runs.
    #[test]
    fn an_old_answer_stays_visible_while_the_next_look_runs() {
        let store = store();
        let which = subject(7);
        assert_eq!(facts(store, &which, || copies(&["a"])), Facts::Checking);
        until_known(store, &which, &copies(&["a"]));
        look_again(store);
        let (release, wait) = mpsc::channel::<()>();
        let during = facts(store, &which, move || {
            let _ = wait.recv();
            copies(&["b"])
        });
        assert_eq!(during.known(), Some(&copies(&["a"])), "no flicker");
        release.send(()).unwrap();
        until_known(store, &which, &copies(&["b"]));
    }

    /// A changed choice is another subject: the old answer is never shown for it.
    #[test]
    fn a_changed_choice_never_shows_the_old_answer() {
        let store = store();
        assert_eq!(
            facts(store, &subject(10), || copies(&["old"])),
            Facts::Checking
        );
        until_known(store, &subject(10), &copies(&["old"]));
        let (_never, stuck) = mpsc::channel::<()>();
        let changed = facts(store, &subject(11), move || {
            let _ = stuck.recv();
            copies(&["new"])
        });
        assert_eq!(changed, Facts::Checking);
    }

    #[test]
    fn the_key_follows_the_saved_choices_number_and_nothing_on_disk() {
        use archivefs_core::emulator_install_choice::{Choice, generation, set_in_memory_for_test};
        let before = Subject::now(FactKind::Copies, "Cemu", "Wii U", 3);
        assert_eq!(before, Subject::now(FactKind::Copies, "cemu", "Wii U", 3));
        let number = generation();
        set_in_memory_for_test(
            "Cemu",
            Some(Choice::Path {
                path: "/nonexistent-emuwiz-choice/Cemu".into(),
            }),
        );
        assert!(generation() > number);
        assert_ne!(
            before.key(),
            Subject::now(FactKind::Copies, "cemu", "Wii U", 3).key()
        );
        assert_ne!(
            before.key(),
            Subject::now(FactKind::Copies, "cemu", "Wii U", 4).key(),
            "another folder list is another subject"
        );
    }

    #[test]
    fn a_start_is_held_when_the_program_is_not_what_was_shown() {
        assert!(must_still_hold(&copies(&["a"]), || copies(&["a"])).is_ok());
        assert!(must_still_hold(&copies(&["a"]), || copies(&["b"])).is_err());
        let gone = ProgramFacts::Copies {
            problem: Some(ChosenCopyProblem::NotReady),
            others: vec![],
        };
        assert!(must_still_hold(&copies(&[]), || gone.clone()).is_err());
    }
}
