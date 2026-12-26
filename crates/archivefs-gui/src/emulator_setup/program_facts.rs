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
//! (`play_installation`); on any difference it holds with the reason and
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
    /// Which DuckStation Play starts, with the settings it may use.
    DuckStation,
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
    /// What the shared resolver lets Play use for DuckStation.
    DuckStation(Box<HeldSelection>),
}

/// A finished DuckStation selection, held. Two are the same when they say the
/// same: the selection's types are not comparable, its text is.
#[derive(Clone, Debug)]
pub(crate) struct HeldSelection(pub(crate) super::profile_resolution::DuckStationLaunchSelection);

impl PartialEq for HeldSelection {
    fn eq(&self, other: &Self) -> bool {
        format!("{:?}", self.0) == format!("{:?}", other.0)
    }
}

impl Eq for HeldSelection {}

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
    /// What is wrong with the installation chosen in Emulator Setup (or the
    /// older program setting), read where the disk is read.
    pub(crate) chosen_problem: Option<ChosenCopyProblem>,
    /// Other copies of xemu a renamed or moved one may be replaced by
    /// ("Use ... instead"); read where the disk is read, never in a test.
    pub(crate) other_copies: Vec<PathBuf>,
}

/// What starting one particular xemu, other than the decided one, needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct XemuAlternative {
    pub(crate) profile_id: String,
    pub(crate) discovery: archivefs_core::patch_manager::XemuProfileDiscovery,
    pub(crate) roots: archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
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
    let key = subject.key();
    match stores.of(&subject.emulator).held(key, move || {
        let found = Arc::new(look());
        let _ = note_if_changed(key, &found);
        found
    }) {
        Held::Known(facts) => Facts::Known(facts),
        Held::Looking => Facts::Checking,
        Held::NotAnswering => Facts::NotAnswering,
        Held::BrokeOff => Facts::BrokeOff,
    }
}

/// How many times a look found something different from what the same
/// question found before (a repaired or broken program, a new copy). The
/// background readiness checks compare it, so a card that was settled as
/// "isn't ready" is worked out again when the machine changed, without a
/// visit to the Emulators page.
static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The most questions whose last answer is remembered for the comparison.
const MOST_REMEMBERED: usize = 64;

type LastAnswers = Mutex<std::collections::HashMap<u64, Arc<ProgramFacts>>>;

fn last_answers() -> &'static LastAnswers {
    static LAST: std::sync::OnceLock<LastAnswers> = std::sync::OnceLock::new();
    LAST.get_or_init(Default::default)
}

/// Remembers `found` as the answer to question `key` and counts a change
/// when an earlier answer to the same question differed.
fn note_if_changed(key: u64, found: &Arc<ProgramFacts>) -> bool {
    let mut last = last_answers()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if last.len() >= MOST_REMEMBERED && !last.contains_key(&key) {
        last.clear();
    }
    // A program that keeps flipping (a drive that comes and goes) must not
    // keep the checks running: after one count, the next waits `MIN_GAP`.
    // A change held back is not stored, so the next look still finds it.
    let differs = last.get(&key).is_some_and(|before| **before != **found);
    if differs {
        let mut at = last_count_at()
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if at.is_some_and(|at| at.elapsed() < MIN_GAP) {
            return false;
        }
        *at = Some(std::time::Instant::now());
    }
    last.insert(key, Arc::clone(found));
    if differs {
        CHANGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    differs
}

/// The least time between two counted changes.
const MIN_GAP: std::time::Duration = std::time::Duration::from_secs(120);

fn last_count_at() -> &'static Mutex<Option<std::time::Instant>> {
    static AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    &AT
}

/// The number of changed answers so far (see [`CHANGES`]).
#[must_use]
pub(crate) fn changes() -> u64 {
    CHANGES.load(std::sync::atomic::Ordering::Relaxed)
}

/// "Check again": every answer stands only until its next look has ended.
pub(crate) fn look_again(stores: &'static Stores, emulator: &str) {
    stores.of(emulator).look_again();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn stores() -> &'static Stores {
        Box::leak(Box::new(Stores::new()))
    }

    /// A card settled as "isn't ready" is worked out again when a later look
    /// finds the program changed (repaired), and not when it finds the same.
    #[test]
    fn a_later_look_that_finds_a_change_is_counted_and_the_same_is_not() {
        let key = 0x5eed_c0de_u64;
        *last_count_at().lock().unwrap() = None;
        let broken = Arc::new(copies(&[]));
        let repaired = Arc::new(copies(&["/home/user/xemu"]));
        assert!(!note_if_changed(key, &broken), "the first answer");
        assert!(!note_if_changed(key, &broken), "the same answer again");
        let before = changes();
        assert!(note_if_changed(key, &repaired), "a repaired program");
        assert!(changes() > before);
        assert!(!note_if_changed(key, &repaired), "and the same again");
        // A second change straight after is held back, not lost.
        assert!(!note_if_changed(key, &broken), "flipping back at once");
        assert!(!note_if_changed(key, &broken), "still held back");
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
}
