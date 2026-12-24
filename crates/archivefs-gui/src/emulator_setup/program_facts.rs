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
//! ([`must_still_hold`]); on any difference in what decides it, it holds with the reason and
//! never starts another program.
//!
//! A new kind of fact (xemu's, say) adds a [`FactKind`], a variant of
//! [`ProgramFacts`] and its own look; the key, the worker and the rules stay
//! as they are.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use archivefs_core::emulator_install_choice::ChosenCopyProblem;

use crate::launch_readiness_page::held_look::{Held, Looker};

/// Which question a fact answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum FactKind {
    /// Whether the copy the player chose can be used, and the other copies.
    Copies,
    /// Which xemu starts for an Xbox game, and the settings it may use.
    Xemu,
}

/// What a worker found out about installed programs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProgramFacts {
    /// The problem with the chosen copy (`None`: it is fine or none is
    /// chosen) and the other copies of the same emulator that were found.
    Copies {
        /// The program the player chose, when it is a program.
        chosen: Option<PathBuf>,
        problem: Option<ChosenCopyProblem>,
        others: Vec<PathBuf>,
    },
    /// xemu's one decision with the settings folders it allows.
    Xemu(Box<XemuLook>),
}

/// What a worker worked out about xemu for one Xbox game: the one decision
/// (`decide_xemu`) and the settings folders Play may use, all plain values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XemuLook {
    pub(crate) decision: archivefs_core::launch::XemuDecision,
    pub(crate) inputs: Vec<archivefs_core::launch::StandaloneProfileInput>,
    pub(crate) default_profile: Option<String>,
    /// The roots that start exactly the decided xemu (see `roots_for_decided`).
    pub(crate) roots: archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
    /// The settings found with `roots`.
    pub(crate) discovery: archivefs_core::patch_manager::XemuProfileDiscovery,
    /// Every other xemu that could be chosen for this game, with what
    /// starting exactly it needs.
    pub(crate) alternatives: Vec<XemuAlternative>,
}

/// What starting one particular xemu, other than the decided one, needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XemuAlternative {
    pub(crate) profile_id: String,
    pub(crate) discovery: archivefs_core::patch_manager::XemuProfileDiscovery,
    pub(crate) roots: archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
}

impl ProgramFacts {
    /// Whether `other` says the same about what decides a start. Each kind
    /// names that part itself: for the copies it is the chosen program and
    /// its problem. A second copy that turned up meanwhile (`others`) does
    /// not change what a start does, so it never holds one.
    #[must_use]
    pub(crate) fn same_decision(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Copies {
                    chosen: a,
                    problem: x,
                    ..
                },
                Self::Copies {
                    chosen: b,
                    problem: y,
                    ..
                },
            ) => a == b && x == y,
            (Self::Xemu(a), Self::Xemu(b)) => {
                use archivefs_core::launch::XemuDecision as D;
                match (&a.decision, &b.decision) {
                    // The same program with the same settings; nothing else
                    // that turned up meanwhile changes what a start does.
                    (D::Start { .. }, D::Start { .. }) => a.decision == b.decision,
                    (D::Ask(_), D::Ask(_)) => true,
                    (D::CannotStart { reason: x, .. }, D::CannotStart { reason: y, .. }) => x == y,
                    _ => false,
                }
            }
            _ => false,
        }
    }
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
    /// One more number the asking page gives, worked out from memory only
    /// (xemu: the choice for the game or system, the older setting, the
    /// remembered setup, Play once). 0 when there is none.
    pub(crate) extra: u64,
}

impl Subject {
    /// The subject as asked now: the choices' number is taken from memory.
    #[must_use]
    pub(crate) fn now(
        kind: FactKind,
        emulator: &str,
        platform: &str,
        folders: u64,
        extra: u64,
    ) -> Self {
        Self {
            kind,
            emulator: emulator.to_ascii_lowercase(),
            platform: platform.to_owned(),
            choices: archivefs_core::emulator_install_choice::generation(),
            folders,
            extra,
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

/// The most emulators that get a look of their own; any later one shares
/// the last, so the number of threads has a fixed upper limit.
const MOST_STORES: usize = 40;

type Store = &'static Looker<Arc<ProgramFacts>>;

/// One [`Looker`] per emulator: a look that hangs on a dead drive holds up
/// that emulator's facts only, never another's.
pub(crate) struct Stores(Mutex<Vec<(String, Store)>>);

impl Stores {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(Vec::new()))
    }

    /// The store of `emulator` (any case).
    pub(crate) fn of(&self, emulator: &str) -> Store {
        let name = emulator.to_ascii_lowercase();
        let mut stores = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, store)) = stores.iter().find(|(known, _)| *known == name) {
            return store;
        }
        if stores.len() >= MOST_STORES {
            return stores[MOST_STORES - 1].1;
        }
        let store: Store = Box::leak(Box::new(Looker::new()));
        stores.push((name, store));
        store
    }
}

/// The stores the window uses.
pub(crate) fn shared() -> &'static Stores {
    static SHARED: Stores = Stores::new();
    &SHARED
}

/// For the window: what is known for `subject`, never waiting. A new look
/// begins on its emulator's worker when the answer is missing or old; `look`
/// is run there and nowhere else.
pub(crate) fn facts(
    stores: &'static Stores,
    subject: &Subject,
    look: impl FnOnce() -> ProgramFacts + Send + 'static,
) -> Facts {
    match stores
        .of(&subject.emulator)
        .held(subject.key(), move || Arc::new(look()))
    {
        Held::Known(facts) => Facts::Known(facts),
        Held::Looking => Facts::Checking,
        Held::NotAnswering => Facts::NotAnswering,
        Held::BrokeOff => Facts::BrokeOff,
    }
}

/// "Check again": every answer stands only until its next look has ended.
pub(crate) fn look_again(stores: &'static Stores, emulator: &str) {
    stores.of(emulator).look_again();
}

/// The check directly before a start, run by the worker that starts: the
/// facts the person was shown against what is found afresh now. Any
/// difference in what decides the start ([`ProgramFacts::same_decision`])
/// means the start is held with the reason and nothing else is
/// started in its place.
///
/// # Errors
/// `Err(shown)` carrying the facts that were drawn, when they are no longer
/// what is found.
pub(crate) fn must_still_hold(
    shown: &ProgramFacts,
    now: impl FnOnce() -> ProgramFacts,
) -> Result<(), Box<ProgramFacts>> {
    if shown.same_decision(&now()) {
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

    fn stores() -> &'static Stores {
        Box::leak(Box::new(Stores::new()))
    }

    fn copies(others: &[&str]) -> ProgramFacts {
        ProgramFacts::Copies {
            chosen: Some("/apps/Cemu.AppImage".into()),
            problem: None,
            others: others.iter().map(PathBuf::from).collect(),
        }
    }

    fn subject_of(emulator: &str, choices: u64) -> Subject {
        Subject {
            kind: FactKind::Copies,
            emulator: emulator.into(),
            platform: "Wii U".into(),
            choices,
            folders: 0,
            extra: 0,
        }
    }

    fn subject(choices: u64) -> Subject {
        subject_of("cemu", choices)
    }

    fn until_known(stores: &'static Stores, subject: &Subject, wanted: &ProgramFacts) {
        for _ in 0..500 {
            if facts(stores, subject, || panic!("no new look is wanted")).known() == Some(wanted) {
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
        let stores = stores();
        let (_never, stuck) = mpsc::channel::<()>();
        let asked = Instant::now();
        let first = facts(stores, &subject(1), move || {
            let _ = stuck.recv();
            copies(&[])
        });
        assert_eq!(first, Facts::Checking);
        for _ in 0..50 {
            assert_ne!(
                facts(stores, &subject(1), || copies(&[])).known(),
                Some(&copies(&[]))
            );
        }
        assert!(asked.elapsed() < Duration::from_secs(2));
    }

    /// One emulator's look hangs on a dead drive: another emulator still gets
    /// its answer.
    #[test]
    fn a_hanging_look_for_one_emulator_does_not_hold_up_another() {
        let stores = stores();
        let (_never, stuck) = mpsc::channel::<()>();
        let _ = facts(stores, &subject_of("cemu", 1), move || {
            let _ = stuck.recv();
            copies(&[])
        });
        let xemu = subject_of("xemu", 1);
        assert_eq!(facts(stores, &xemu, || copies(&["x"])), Facts::Checking);
        until_known(stores, &xemu, &copies(&["x"]));
        assert_eq!(
            facts(stores, &subject_of("cemu", 1), || copies(&[])),
            Facts::Checking,
            "Cemu is still being looked at"
        );
    }

    #[test]
    fn the_number_of_stores_has_a_fixed_upper_limit() {
        let stores = stores();
        for n in 0..MOST_STORES + 10 {
            stores.of(&format!("emulator-{n}"));
        }
        assert_eq!(stores.0.lock().unwrap().len(), MOST_STORES);
    }

    /// An answer that is merely old stays visible while the new look runs.
    #[test]
    fn an_old_answer_stays_visible_while_the_next_look_runs() {
        let stores = stores();
        let which = subject(7);
        assert_eq!(facts(stores, &which, || copies(&["a"])), Facts::Checking);
        until_known(stores, &which, &copies(&["a"]));
        look_again(stores, "cemu");
        let (release, wait) = mpsc::channel::<()>();
        let during = facts(stores, &which, move || {
            let _ = wait.recv();
            copies(&["b"])
        });
        assert_eq!(during.known(), Some(&copies(&["a"])), "no flicker");
        release.send(()).unwrap();
        until_known(stores, &which, &copies(&["b"]));
    }

    /// A changed choice is another subject: the old answer is never shown for it.
    #[test]
    fn a_changed_choice_never_shows_the_old_answer() {
        let stores = stores();
        assert_eq!(
            facts(stores, &subject(10), || copies(&["old"])),
            Facts::Checking
        );
        until_known(stores, &subject(10), &copies(&["old"]));
        let (_never, stuck) = mpsc::channel::<()>();
        let changed = facts(stores, &subject(11), move || {
            let _ = stuck.recv();
            copies(&["new"])
        });
        assert_eq!(changed, Facts::Checking);
    }

    #[test]
    fn the_key_follows_the_saved_choices_number_and_the_callers_number() {
        use archivefs_core::emulator_install_choice::{Choice, generation, set_in_memory_for_test};
        let before = Subject::now(FactKind::Copies, "Cemu", "Wii U", 3, 0);
        assert_eq!(
            before,
            Subject::now(FactKind::Copies, "cemu", "Wii U", 3, 0)
        );
        let number = generation();
        set_in_memory_for_test(
            "Cemu",
            Some(Choice::Path {
                path: "/nonexistent-emuwiz-choice/Cemu".into(),
            }),
        );
        assert!(generation() > number);
        let after = Subject::now(FactKind::Copies, "cemu", "Wii U", 3, 0);
        assert_ne!(before.key(), after.key());
        assert_ne!(
            after.key(),
            Subject::now(FactKind::Copies, "cemu", "Wii U", 4, 0).key(),
            "another folder list is another subject"
        );
        assert_ne!(
            after.key(),
            Subject::now(FactKind::Copies, "cemu", "Wii U", 3, 9).key(),
            "the caller's own number is part of the key"
        );
    }

    #[test]
    fn a_start_is_held_when_the_chosen_program_is_not_what_was_shown() {
        assert!(must_still_hold(&copies(&["a"]), || copies(&["a"])).is_ok());
        let gone = ProgramFacts::Copies {
            chosen: Some("/apps/Cemu.AppImage".into()),
            problem: Some(ChosenCopyProblem::NotReady),
            others: vec![],
        };
        assert!(must_still_hold(&copies(&[]), || gone.clone()).is_err());
        let moved = ProgramFacts::Copies {
            chosen: Some("/elsewhere/Cemu.AppImage".into()),
            problem: None,
            others: vec![],
        };
        assert!(must_still_hold(&copies(&[]), || moved.clone()).is_err());
    }

    /// A second copy that turned up meanwhile has nothing to do with this start.
    #[test]
    fn another_copy_turning_up_does_not_hold_a_start() {
        assert!(must_still_hold(&copies(&[]), || copies(&["/other/Cemu"])).is_ok());
        assert!(must_still_hold(&copies(&["/a", "/b"]), || copies(&[])).is_ok());
    }
}
