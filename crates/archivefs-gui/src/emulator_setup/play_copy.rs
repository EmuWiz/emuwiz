//! The one copy of an emulator Play uses, for pages that act without a game
//! (mods, texture packs, packages, memory cards, settings).
//!
//! Each answer is built from Play's own inputs: the same discovery roots
//! Play's readiness builds (the root builders below are the ones
//! `readiness_input` and the PCSX2 launch scan call) and the same launch
//! binding Play offers a settings folder with. A page acts only on
//! [`PlayCopy::Exact`]; every other answer is shown in plain words with a
//! way to Emulator Setup, and nothing is written.
//!
//! The saved choice is a parameter ([`SavedChoice`]) so the rule can be
//! tested without the player's real choices file; production passes
//! [`SavedChoice::current`]. Blocking filesystem work: call from a worker.

use std::path::{Path, PathBuf};

use archivefs_core::emulator_install_choice::{self, Choice, ChosenCopyProblem};
use archivefs_core::launch::installation::LaunchInstallation;
use archivefs_core::launch::rpcs3_installed::{Rpcs3HddLocation, rpcs3_dev_hdd0_location};
use archivefs_core::patch_manager::{
    CemuLaunchBlockerKind, CemuProfile, CemuProfileDiscoveryRoots, DolphinLaunchBlockerKind,
    DolphinLocalDiscoveryRoots, DolphinLocalProfile, MelonDsLaunchBlockerKind, MelonDsProfile,
    MelonDsProfileDiscoveryRoots, Pcsx2LaunchBlockerKind, Pcsx2Profile, Pcsx2ProfileDiscoveryRoots,
    PpssppLaunchBlockerKind, PpssppProfile, PpssppProfileDiscoveryRoots, Rpcs3LaunchBlockerKind,
    Rpcs3Profile, Rpcs3ProfileDiscoveryRoots, discover_cemu_profiles,
    discover_dolphin_local_profiles, discover_melonds_profiles, discover_pcsx2_profiles,
    discover_ppsspp_profiles, discover_rpcs3_profiles, resolve_cemu_native_launch_binding,
    resolve_dolphin_native_launch_binding, resolve_melonds_native_launch_binding,
    resolve_pcsx2_native_launch_binding, resolve_ppsspp_native_launch_binding,
    resolve_rpcs3_native_launch_binding,
};

use crate::emulator_setup_overrides::{EmulatorPathOverrides, OverridableEmulator};

/// Which copy of an emulator Play uses, or why that cannot be said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PlayCopy<P> {
    /// The settings folder (profile) Play starts, and what makes it that
    /// copy. Pages act only here, and write only while [`SameCopy`] holds.
    Exact(P, SameCopy),
    /// More than one copy could be started and none is chosen.
    ChooseOne { copies: usize },
    /// The player chose a copy that cannot be used now.
    ChosenUnusable { reason: String },
    /// The saved choices file could not be read: never treated as "nothing
    /// chosen", so no copy is guessed.
    ChoicesUnreadable { kept_copy: PathBuf },
    /// No copy Play could start was found.
    NotFound,
}

impl<P> PlayCopy<P> {
    #[cfg(test)]
    pub(crate) fn exact(&self) -> Option<&P> {
        match self {
            Self::Exact(profile, _) => Some(profile),
            _ => None,
        }
    }

    /// What makes the answer that copy; `None` unless `Exact`.
    pub(crate) fn same_copy(&self) -> Option<&SameCopy> {
        match self {
            Self::Exact(_, copy) => Some(copy),
            _ => None,
        }
    }

    /// The same answer about something derived from the profile.
    #[cfg(test)]
    pub(crate) fn map<Q>(self, f: impl FnOnce(P) -> Q) -> PlayCopy<Q> {
        match self {
            Self::Exact(profile, copy) => PlayCopy::Exact(f(profile), copy),
            Self::ChooseOne { copies } => PlayCopy::ChooseOne { copies },
            Self::ChosenUnusable { reason } => PlayCopy::ChosenUnusable { reason },
            Self::ChoicesUnreadable { kept_copy } => PlayCopy::ChoicesUnreadable { kept_copy },
            Self::NotFound => PlayCopy::NotFound,
        }
    }

    /// The answer without its profile, for a page's state.
    pub(crate) fn without_profile(&self) -> PlayCopy<()> {
        match self {
            Self::Exact(_, copy) => PlayCopy::Exact((), copy.clone()),
            Self::ChooseOne { copies } => PlayCopy::ChooseOne { copies: *copies },
            Self::ChosenUnusable { reason } => PlayCopy::ChosenUnusable {
                reason: reason.clone(),
            },
            Self::ChoicesUnreadable { kept_copy } => PlayCopy::ChoicesUnreadable {
                kept_copy: kept_copy.clone(),
            },
            Self::NotFound => PlayCopy::NotFound,
        }
    }

    /// One heading for a page that cannot act; `None` for `Exact`.
    pub(crate) fn title(&self, emulator: &str) -> Option<String> {
        match self {
            Self::Exact(..) => None,
            Self::ChooseOne { .. } => Some(format!("Choose which {emulator} Play uses")),
            Self::ChosenUnusable { .. } => Some(format!("The {emulator} you chose can't be used")),
            Self::ChoicesUnreadable { .. } => {
                Some("Your saved emulator choices could not be read".into())
            }
            Self::NotFound => Some(format!("{emulator} not found")),
        }
    }

    /// The plain sentence for a page that cannot act; `None` for `Exact`.
    pub(crate) fn sentence(&self, emulator: &str) -> Option<String> {
        match self {
            Self::Exact(..) => None,
            Self::ChooseOne { .. } => Some(format!(
                "More than one {emulator} is set up. Choose the one Play uses in Emulator Setup."
            )),
            Self::ChosenUnusable { reason } => Some(format!(
                "The {emulator} you chose can't be used: {reason}. Open Emulator Setup to choose again."
            )),
            Self::ChoicesUnreadable { kept_copy } => Some(
                emulator_install_choice::choices_unreadable_sentence(emulator, kept_copy),
            ),
            Self::NotFound => Some(format!(
                "No {emulator} that Play can start was found. Set one up in Emulator Setup."
            )),
        }
    }
}

/// Shows a non-`Exact` answer as a card with an "Open Emulator Setup"
/// button. Returns whether that button was pressed.
pub(crate) fn show_unanswered<P>(
    ui: &mut eframe::egui::Ui,
    emulator: &str,
    answer: &PlayCopy<P>,
) -> bool {
    let (Some(title), Some(sentence)) = (answer.title(emulator), answer.sentence(emulator)) else {
        return false;
    };
    crate::ui::components::empty_state(ui, &title, &sentence, Some(OPEN_SETUP))
}

pub(crate) const OPEN_SETUP: &str = "Open Emulator Setup";

/// How long a page reuses an answer before a worker asks again, so the
/// filesystem is not probed on every frame.
pub(crate) const LOOKUP_TTL: std::time::Duration = std::time::Duration::from_secs(5);

/// A page's answer, found on a worker and never on the window thread.
pub(crate) struct PlayCopyLookup<P> {
    answer: Option<(std::time::Instant, PlayCopy<P>)>,
    running: Option<std::sync::mpsc::Receiver<PlayCopy<P>>>,
}

impl<P> Default for PlayCopyLookup<P> {
    fn default() -> Self {
        Self {
            answer: None,
            running: None,
        }
    }
}

impl<P: Clone + Send + 'static> PlayCopyLookup<P> {
    /// The latest answer; `None` until the first one arrives. When none is
    /// fresh (older than [`LOOKUP_TTL`]) and no worker runs, `find` is
    /// started on a worker.
    pub(crate) fn answer(
        &mut self,
        now: std::time::Instant,
        find: impl FnOnce() -> PlayCopy<P> + Send + 'static,
    ) -> Option<PlayCopy<P>> {
        use std::sync::mpsc::TryRecvError;
        if let Some(receiver) = &self.running {
            match receiver.try_recv() {
                Ok(answer) => {
                    self.answer = Some((now, answer));
                    self.running = None;
                }
                Err(TryRecvError::Disconnected) => self.running = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        let fresh = self
            .answer
            .as_ref()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) < LOOKUP_TTL);
        if !fresh && self.running.is_none() {
            let (sender, receiver) = std::sync::mpsc::channel();
            crate::gui_v2::backend::spawn_worker(move || {
                let _ = sender.send(find());
            });
            self.running = Some(receiver);
        }
        self.answer.as_ref().map(|(_, answer)| answer.clone())
    }

    /// Whether a worker is still looking (the page repaints until it ends).
    pub(crate) fn is_running(&self) -> bool {
        self.running.is_some()
    }
}

/// One "which copy does Play use now?" check right before a write, run on
/// the shared worker so the window thread never probes the filesystem.
pub(crate) struct RecheckOnWorker<P> {
    running: Option<std::sync::mpsc::Receiver<PlayCopy<P>>>,
}

impl<P> Default for RecheckOnWorker<P> {
    fn default() -> Self {
        Self { running: None }
    }
}

impl<P: Send + 'static> RecheckOnWorker<P> {
    /// Starts `find` on a worker unless a check is already running.
    pub(crate) fn start(&mut self, find: impl FnOnce() -> PlayCopy<P> + Send + 'static) {
        if self.running.is_some() {
            return;
        }
        let (sender, receiver) = std::sync::mpsc::channel();
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(find());
        });
        self.running = Some(receiver);
    }

    /// Whether a check is still running (the page shows that it is checking).
    pub(crate) fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// The answer once the worker has finished. A worker that ended
    /// without answering is `NotFound`, so the write is refused.
    pub(crate) fn finished(&mut self) -> Option<PlayCopy<P>> {
        use std::sync::mpsc::TryRecvError;
        let answer = match self.running.as_ref()?.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Disconnected) => PlayCopy::NotFound,
            Err(TryRecvError::Empty) => return None,
        };
        self.running = None;
        Some(answer)
    }
}

/// What the player saved for one emulator.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SavedChoice {
    /// Where the unreadable choices file was kept, when it could not be read.
    pub(crate) unreadable: Option<PathBuf>,
    pub(crate) chosen: Option<Choice>,
    /// Why the chosen copy cannot be used, when it cannot.
    pub(crate) problem: Option<ChosenCopyProblem>,
}

impl SavedChoice {
    /// What is saved now. Production only: this reads the player's choices
    /// file, so tests build a `SavedChoice` themselves.
    pub(crate) fn current(emulator_id: &str) -> Self {
        // `get` loads the file first, so an unreadable file is known after it.
        let chosen = emulator_install_choice::get(emulator_id);
        let unreadable = emulator_install_choice::unreadable_choices_file();
        let problem = chosen
            .as_ref()
            .and_then(|_| emulator_install_choice::chosen_copy_problem(emulator_id));
        Self {
            unreadable,
            chosen,
            problem,
        }
    }
}

/// What makes a copy the same copy for a write: its settings folder, the
/// program Play starts and how, and where it keeps its data when that is
/// set apart from the folder (RPCS3's `dev_hdd0`). A write goes ahead only
/// when all of them are still what the preview or plan was made for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SameCopy {
    pub(crate) folder: PathBuf,
    pub(crate) program: PathBuf,
    pub(crate) launch: LaunchInstallation,
    pub(crate) data: Option<PathBuf>,
}

/// One settings folder with the program Play's binding starts for it.
pub(crate) struct Candidate<P> {
    pub(crate) profile: P,
    /// The settings folder of `profile`.
    pub(crate) folder: PathBuf,
    pub(crate) program: PathBuf,
    pub(crate) launch: LaunchInstallation,
}

/// What Play's binding said for one settings folder.
pub(crate) enum Bound<P> {
    /// One program starts it.
    One(Candidate<P>),
    /// More than one program could start it and none is distinguished
    /// (two programs sharing one settings folder): Play would ask.
    Ambiguous,
    /// Nothing Play may start uses it.
    Unusable,
}

/// Whether the program a binding starts is the chosen installation.
fn is_chosen(choice: &Choice, program: &Path, launch: &LaunchInstallation) -> bool {
    match (choice, launch) {
        (Choice::Flatpak { app_id }, LaunchInstallation::Flatpak { app_id: found }) => {
            app_id == found
        }
        (Choice::Path { .. }, LaunchInstallation::Flatpak { .. }) => false,
        (Choice::Path { path }, _) => emulator_install_choice::starts_chosen(path, program),
        _ => false,
    }
}

fn chosen_reason(problem: Option<&ChosenCopyProblem>) -> String {
    match problem {
        Some(ChosenCopyProblem::Gone) => "it can't be found".into(),
        Some(ChosenCopyProblem::PlaceUnavailable { folder }) => {
            format!("it is in {}, which isn't available", folder.display())
        }
        Some(ChosenCopyProblem::NotReady) => {
            "it isn't ready to play yet (a copy that has never been opened has no settings folder)"
                .into()
        }
        // `decide` answers unreadable choices before any reason is needed.
        Some(ChosenCopyProblem::ChoicesUnreadable { .. }) => {
            "your saved emulator choices could not be read".into()
        }
        Some(ChosenCopyProblem::FlatpakNotStartable) => {
            "it is the Flatpak version, which EmuWiz can't start yet".into()
        }
        None => "Play can't start it".into(),
    }
}

/// The rule every page follows, from the settings folders Play's binding
/// accepts. With a saved choice only the chosen copy counts (the finders
/// already keep only it; this repeats the rule so no other copy can slip
/// in). An unreadable choices file is never read as "nothing chosen".
///
/// No copy binds and nothing is chosen: `NotFound`, not `ChosenUnusable`.
/// Nothing was chosen, so "the copy you chose" would be untrue; and Play
/// itself offers no copy then, so "set one up" is the honest next step.
///
/// A settings folder that more than one program could start (`ambiguous`,
/// counted by the caller from Play's binding) is never `NotFound`: Play
/// would have to ask which one, so the page asks too.
pub(crate) fn decide<P>(
    bound: Vec<Candidate<P>>,
    ambiguous: usize,
    saved: &SavedChoice,
) -> PlayCopy<P> {
    if let Some(kept_copy) = &saved.unreadable {
        return PlayCopy::ChoicesUnreadable {
            kept_copy: kept_copy.clone(),
        };
    }
    let mut bound: Vec<Candidate<P>> = bound
        .into_iter()
        .filter(|candidate| {
            saved
                .chosen
                .as_ref()
                .is_none_or(|choice| is_chosen(choice, &candidate.program, &candidate.launch))
        })
        .collect();
    if ambiguous > 0 {
        return PlayCopy::ChooseOne {
            copies: (bound.len() + ambiguous).max(2),
        };
    }
    match bound.len() {
        1 => {
            let candidate = bound.remove(0);
            PlayCopy::Exact(
                candidate.profile,
                SameCopy {
                    folder: candidate.folder,
                    program: candidate.program,
                    launch: candidate.launch,
                    data: None,
                },
            )
        }
        0 if saved.chosen.is_some() => PlayCopy::ChosenUnusable {
            reason: chosen_reason(saved.problem.as_ref()),
        },
        0 => PlayCopy::NotFound,
        copies => PlayCopy::ChooseOne { copies },
    }
}

/// [`decide`] over each settings folder's binding answer.
pub(crate) fn decide_bound<P>(answers: Vec<Bound<P>>, saved: &SavedChoice) -> PlayCopy<P> {
    let mut bound = Vec::new();
    let mut ambiguous = 0;
    for answer in answers {
        match answer {
            Bound::One(candidate) => bound.push(candidate),
            Bound::Ambiguous => ambiguous += 1,
            Bound::Unusable => {}
        }
    }
    decide(bound, ambiguous, saved)
}

/// The sentence a writer shows when the copy changed before its write.
pub(crate) fn changed_sentence(emulator: &str) -> String {
    format!(
        "The {emulator} Play uses changed since this page was opened. Nothing was changed. Look again."
    )
}

/// Right before a write: `Ok` only when Play still uses the copy the
/// preview or plan was made for: the same settings folder, the same program
/// started the same way, and the same data folder.
pub(crate) fn still_the_copy<P>(
    emulator: &str,
    planned: &SameCopy,
    now: &PlayCopy<P>,
) -> Result<(), String> {
    match now.same_copy() {
        Some(copy) if copy == planned => Ok(()),
        _ => Err(changed_sentence(emulator)),
    }
}

/// Right before a write that was planned from a profile picked on its own
/// page (not from Play's answer): `Ok` only when that profile's settings
/// `folder` is the one Play uses `now`. Otherwise nothing may be written,
/// and the error says which copy Play uses or why there is none.
pub(crate) fn writes_into_play_copy<P>(
    emulator: &str,
    folder: &Path,
    now: &PlayCopy<P>,
) -> Result<(), String> {
    match now.same_copy() {
        Some(copy) if copy.folder == folder => Ok(()),
        Some(copy) => Err(format!(
            "Play uses the {emulator} in {}, not the one picked here, so nothing was changed. Pick that one, or choose another in Emulator Setup.",
            copy.folder.display()
        )),
        None => Err(now
            .sentence(emulator)
            .unwrap_or_else(|| changed_sentence(emulator))),
    }
}

// ---------------------------------------------------------------------
// Play's discovery roots (shared with readiness_input and the PCSX2 scan)
// ---------------------------------------------------------------------

/// EmuWiz-managed AppImages for `emulator` (catalogue display name), as
/// Play feeds them to discovery. Bounded and read-only.
/// The same list core's `installation_play_uses` feeds discovery.
pub(crate) fn managed_appimages(emulator: &str) -> Vec<PathBuf> {
    archivefs_core::launch::play_installation::managed_appimages(emulator)
}

/// PCSX2's roots as Play's launch scan builds them: core's one builder, so
/// these pages and core's `installation_play_uses` see the same copies.
pub(crate) fn pcsx2_play_roots(managed: &[PathBuf]) -> Result<Pcsx2ProfileDiscoveryRoots, String> {
    archivefs_core::launch::play_installation::pcsx2_play_roots(managed)
}

/// xemu's inputs exactly as Play builds them: the program chosen in Emulator
/// Setup, the EmuWiz-managed AppImages and the xemu Play remembers. Pages
/// that show xemu's drives use this, so they mark the copy Play starts.
// Test builds never read real drives (no test reads the owner's files).
#[cfg_attr(test, allow(dead_code))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct XemuPlayInputs {
    pub(crate) chosen: Option<PathBuf>,
    pub(crate) remembered: Option<String>,
    /// The xemu setup the saved choice for the Xbox system names.
    pub(crate) choice: Option<String>,
}

#[cfg_attr(test, allow(dead_code))]
impl XemuPlayInputs {
    /// From the same files Play's readiness reads. Worker only.
    pub(crate) fn load() -> Self {
        let chosen = EmulatorPathOverrides::load()
            .executable(OverridableEmulator::Xemu)
            .map(Path::to_path_buf);
        let remembered = archivefs_core::patch_manager::load_remembered_emulator_profiles_default()
            .ok()
            .and_then(|all| all.into_iter().find(|one| one.adapter == "xemu"))
            .map(|one| one.profile_id);
        let choice = super::readiness_input::xemu_system_choice(
            crate::launch_readiness_page::launch_choice::LaunchChoiceState::load_default().inputs(),
        );
        Self {
            chosen,
            remembered,
            choice,
        }
    }

    /// Play's xemu roots (`xemu_launch_roots` with Play's own arguments).
    /// Worker only: finds the managed AppImages on disk.
    pub(crate) fn roots(&self) -> Option<archivefs_core::patch_manager::XemuProfileDiscoveryRoots> {
        super::readiness_input::xemu_launch_roots(self.chosen.as_deref(), managed_appimages("xemu"))
    }

    /// The xemu Play starts from `roots`, or why that cannot be said.
    pub(crate) fn play_uses(
        &self,
        roots: &archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
    ) -> archivefs_core::launch::play_installation::PlayInstallation {
        archivefs_core::launch::play_installation::xemu_play_uses_with(
            roots,
            archivefs_core::launch::XemuDecisionInputs {
                choice_profile: self.choice.as_deref(),
                remembered: self.remembered.as_deref(),
            },
        )
    }
}

/// PPSSPP's roots as Play's readiness builds them: Setup's overrides plus
/// managed AppImages.
pub(crate) fn ppsspp_play_roots(
    overrides: &EmulatorPathOverrides,
    managed: &[PathBuf],
) -> Option<PpssppProfileDiscoveryRoots> {
    super::profile_resolution::ppsspp::PpssppResolutionInputs::from_environment(overrides)
        .ok()
        .map(|inputs| {
            let mut roots = inputs.roots;
            roots.explicit_executables.extend(managed.iter().cloned());
            roots
        })
}

/// RPCS3's roots as Play's launch context builds them: managed AppImages
/// and the executable chosen in Emulator Setup.
pub(crate) fn rpcs3_play_roots(
    overrides: &EmulatorPathOverrides,
    managed: &[PathBuf],
) -> Option<Rpcs3ProfileDiscoveryRoots> {
    let mut roots = Rpcs3ProfileDiscoveryRoots::from_environment().ok()?;
    roots.explicit_executables.extend(managed.iter().cloned());
    roots.selected_executable = overrides
        .executable(OverridableEmulator::Rpcs3)
        .map(Path::to_path_buf);
    Some(roots)
}

/// melonDS's roots as Play's readiness and launch context build them (the
/// one builder both call). Play adds no managed AppImages or Setup override
/// for melonDS; the saved choice is applied by its finder.
pub(crate) fn melonds_play_roots() -> Option<MelonDsProfileDiscoveryRoots> {
    MelonDsProfileDiscoveryRoots::from_environment().ok()
}

// ---------------------------------------------------------------------
// Per emulator
// ---------------------------------------------------------------------

pub(crate) fn pcsx2_play_copy(
    roots: &Pcsx2ProfileDiscoveryRoots,
    saved: &SavedChoice,
) -> PlayCopy<Pcsx2Profile> {
    let profiles = discover_pcsx2_profiles(roots)
        .map(|discovery| discovery.profiles)
        .unwrap_or_default();
    let answers = profiles
        .into_iter()
        .map(
            |profile| match resolve_pcsx2_native_launch_binding(&profile, roots) {
                Ok(binding) => Bound::One(Candidate {
                    folder: profile.configuration_path.clone(),
                    program: binding.executable,
                    launch: binding.installation,
                    profile,
                }),
                Err(blocker) if blocker.kind == Pcsx2LaunchBlockerKind::AmbiguousExecutable => {
                    Bound::Ambiguous
                }
                Err(_) => Bound::Unusable,
            },
        )
        .collect();
    decide_bound(answers, saved)
}

pub(crate) fn ppsspp_play_copy(
    roots: &PpssppProfileDiscoveryRoots,
    saved: &SavedChoice,
) -> PlayCopy<PpssppProfile> {
    let answers = discover_ppsspp_profiles(roots)
        .profiles
        .into_iter()
        .map(
            |profile| match resolve_ppsspp_native_launch_binding(&profile) {
                Ok(binding) => Bound::One(Candidate {
                    folder: profile.configuration_path.clone(),
                    program: binding.executable,
                    launch: binding.installation,
                    profile,
                }),
                Err(blocker) if blocker.kind == PpssppLaunchBlockerKind::AmbiguousExecutable => {
                    Bound::Ambiguous
                }
                Err(_) => Bound::Unusable,
            },
        )
        .collect();
    decide_bound(answers, saved)
}

pub(crate) fn rpcs3_play_copy(
    roots: &Rpcs3ProfileDiscoveryRoots,
    saved: &SavedChoice,
) -> PlayCopy<Rpcs3Profile> {
    let answers = discover_rpcs3_profiles(roots)
        .profiles
        .into_iter()
        .map(
            |profile| match resolve_rpcs3_native_launch_binding(&profile) {
                Ok(binding) => Bound::One(Candidate {
                    folder: profile.configuration_path.clone(),
                    program: binding.executable,
                    launch: binding.installation,
                    profile,
                }),
                Err(blocker) if blocker.kind == Rpcs3LaunchBlockerKind::AmbiguousExecutable => {
                    Bound::Ambiguous
                }
                Err(_) => Bound::Unusable,
            },
        )
        .collect();
    // RPCS3 keeps installed games and saves in `dev_hdd0`, which its own
    // `vfs.yml` may move: part of what makes it the same copy.
    match decide_bound(answers, saved) {
        PlayCopy::Exact(profile, mut copy) => {
            copy.data = match rpcs3_dev_hdd0_location(&profile.configuration_path) {
                Rpcs3HddLocation::Default(path) | Rpcs3HddLocation::Custom(path) => Some(path),
                Rpcs3HddLocation::Unresolved(_) => None,
            };
            PlayCopy::Exact(profile, copy)
        }
        other => other,
    }
}

/// Cemu: native programs only. Its finder keeps only the chosen program (none
/// when it has gone); [`decide`]'s own choice filter repeats that rule, so a
/// saved choice no settings folder binds to is `ChosenUnusable`.
pub(crate) fn cemu_play_copy(
    roots: &CemuProfileDiscoveryRoots,
    saved: &SavedChoice,
) -> PlayCopy<CemuProfile> {
    let answers = discover_cemu_profiles(roots)
        .profiles
        .into_iter()
        .map(
            |profile| match resolve_cemu_native_launch_binding(&profile) {
                Ok(binding) => Bound::One(Candidate {
                    folder: profile.configuration_path.clone(),
                    program: binding.executable,
                    launch: LaunchInstallation::Native,
                    profile,
                }),
                Err(blocker) if blocker.kind == CemuLaunchBlockerKind::AmbiguousExecutable => {
                    Bound::Ambiguous
                }
                Err(_) => Bound::Unusable,
            },
        )
        .collect();
    decide_bound(answers, saved)
}

/// melonDS, with Play's own binding (`resolve_melonds_native_launch_binding`,
/// which readiness uses to mark a profile Play may start).
pub(crate) fn melonds_play_copy(
    roots: &MelonDsProfileDiscoveryRoots,
    saved: &SavedChoice,
) -> PlayCopy<MelonDsProfile> {
    let answers = discover_melonds_profiles(roots)
        .profiles
        .into_iter()
        .map(
            |profile| match resolve_melonds_native_launch_binding(&profile) {
                Ok(binding) => Bound::One(Candidate {
                    folder: profile.configuration_path.clone(),
                    program: binding.executable,
                    launch: binding.installation,
                    profile,
                }),
                Err(blocker) if blocker.kind == MelonDsLaunchBlockerKind::AmbiguousExecutable => {
                    Bound::Ambiguous
                }
                Err(_) => Bound::Unusable,
            },
        )
        .collect();
    decide_bound(answers, saved)
}

/// Dolphin, with Play's own binding. The folder is the one holding
/// `GameSettings` (an AppImage's `User/` folder, which Play passes with
/// `-u`), so cheats are written only where the Dolphin Play starts reads
/// them. Play's roots follow the saved choice (`follow_choice`), so with
/// several AppImages only the chosen one binds; [`decide`] repeats that.
pub(crate) fn dolphin_play_copy(
    roots: &DolphinLocalDiscoveryRoots,
    saved: &SavedChoice,
) -> PlayCopy<DolphinLocalProfile> {
    let answers = discover_dolphin_local_profiles(roots)
        .profiles
        .into_iter()
        .filter(|profile| profile.eligible)
        .map(
            |profile| match resolve_dolphin_native_launch_binding(&profile, roots) {
                Ok(binding) => Bound::One(Candidate {
                    folder: profile.data_root.clone(),
                    program: binding.executable,
                    launch: binding.installation,
                    profile,
                }),
                Err(blocker) if blocker.kind == DolphinLaunchBlockerKind::AmbiguousExecutable => {
                    Bound::Ambiguous
                }
                Err(_) => Bound::Unusable,
            },
        )
        .collect();
    decide_bound(answers, saved)
}

/// The Dolphin Play uses now, with Play's own roots (which follow the saved
/// choice). Production only.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn dolphin_play_copy_now() -> PlayCopy<DolphinLocalProfile> {
    let saved = SavedChoice::current("dolphin");
    match DolphinLocalDiscoveryRoots::from_environment() {
        Ok(mut roots) => {
            roots.follow_choice = true;
            dolphin_play_copy(&roots, &saved)
        }
        Err(_) => decide(Vec::new(), 0, &saved),
    }
}

/// The melonDS Play uses now. Production only (tests never read the
/// player's choices, so their builds do not call it).
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn melonds_play_copy_now() -> PlayCopy<MelonDsProfile> {
    let saved = SavedChoice::current("melonds");
    match melonds_play_roots() {
        Some(roots) => melonds_play_copy(&roots, &saved),
        None => decide(Vec::new(), 0, &saved),
    }
}

/// The PCSX2 Play uses now. Production only.
pub(crate) fn pcsx2_play_copy_now() -> PlayCopy<Pcsx2Profile> {
    let saved = SavedChoice::current("pcsx2");
    match pcsx2_play_roots(&managed_appimages("PCSX2")) {
        Ok(roots) => pcsx2_play_copy(&roots, &saved),
        Err(_) => decide(Vec::new(), 0, &saved),
    }
}

/// The PPSSPP Play uses now, with Setup's `overrides`. Production only.
pub(crate) fn ppsspp_play_copy_now(overrides: &EmulatorPathOverrides) -> PlayCopy<PpssppProfile> {
    let saved = SavedChoice::current("ppsspp");
    match ppsspp_play_roots(overrides, &managed_appimages("PPSSPP")) {
        Some(roots) => ppsspp_play_copy(&roots, &saved),
        None => decide(Vec::new(), 0, &saved),
    }
}

/// The RPCS3 Play uses now, with Setup's `overrides`. Production only.
pub(crate) fn rpcs3_play_copy_now(overrides: &EmulatorPathOverrides) -> PlayCopy<Rpcs3Profile> {
    let saved = SavedChoice::current("rpcs3");
    match rpcs3_play_roots(overrides, &managed_appimages("RPCS3")) {
        Some(roots) => rpcs3_play_copy(&roots, &saved),
        None => decide(Vec::new(), 0, &saved),
    }
}

/// The Cemu Play uses now. Production only.
pub(crate) fn cemu_play_copy_now() -> PlayCopy<CemuProfile> {
    let saved = SavedChoice::current("cemu");
    match CemuProfileDiscoveryRoots::from_environment() {
        Ok(roots) => cemu_play_copy(&roots, &saved),
        Err(_) => decide(Vec::new(), 0, &saved),
    }
}

/// xemu, with Play's own binding (`resolve_xemu_native_launch_binding`).
pub(crate) fn xemu_play_copy(
    roots: &archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
    saved: &SavedChoice,
) -> PlayCopy<archivefs_core::patch_manager::XemuProfile> {
    use archivefs_core::patch_manager::{
        XEMU_FLATPAK_APP_ID, XemuInstallationType, XemuLaunchBlockerKind, discover_xemu_profiles,
        resolve_xemu_native_launch_binding,
    };
    let answers = discover_xemu_profiles(roots)
        .profiles
        .into_iter()
        .map(
            |profile| match resolve_xemu_native_launch_binding(&profile) {
                Ok(binding) => Bound::One(Candidate {
                    folder: profile.configuration_path.clone(),
                    program: binding.executable,
                    // The Flatpak is started through `flatpak run`: said so
                    // here, or a saved Flatpak choice matches no copy.
                    launch: if profile.installation_type == XemuInstallationType::FlatpakUser {
                        LaunchInstallation::Flatpak {
                            app_id: XEMU_FLATPAK_APP_ID.into(),
                        }
                    } else {
                        LaunchInstallation::Native
                    },
                    profile,
                }),
                Err(blocker) if blocker.kind == XemuLaunchBlockerKind::AmbiguousExecutable => {
                    Bound::Ambiguous
                }
                Err(_) => Bound::Unusable,
            },
        )
        .collect();
    decide_bound(answers, saved)
}

/// VICE: one answer per program Play could start. VICE keeps no settings
/// folder of its own that Play binds, so the program's folder stands in.
pub(crate) fn vice_play_copy(
    roots: &archivefs_core::patch_manager::ViceProfileDiscoveryRoots,
    saved: &SavedChoice,
) -> PlayCopy<archivefs_core::patch_manager::ViceProfile> {
    use archivefs_core::patch_manager::{
        discover_vice_profiles, one_vice_per_install, other_machine_of_same_vice,
        resolve_vice_native_launch_binding,
    };
    let answers: Vec<Bound<_>> = one_vice_per_install(discover_vice_profiles(roots))
        .profiles
        .into_iter()
        .map(
            |profile| match resolve_vice_native_launch_binding(&profile) {
                Ok(binding) => Bound::One(Candidate {
                    folder: binding
                        .executable
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_default(),
                    program: binding.executable,
                    launch: LaunchInstallation::Native,
                    profile,
                }),
                Err(_) => Bound::Unusable,
            },
        )
        .collect();
    // Another machine's program of this VICE is the saved choice (x128): the
    // choice is this VICE, started with its C64 program.
    let mut saved = saved.clone();
    if let Some(Choice::Path { path }) = &saved.chosen
        && let Some(program) = answers.iter().find_map(|answer| match answer {
            Bound::One(copy) if other_machine_of_same_vice(path, &copy.program) => {
                Some(copy.program.clone())
            }
            _ => None,
        })
    {
        saved.chosen = Some(Choice::Path { path: program });
    }
    decide_bound(answers, &saved)
}

/// DuckStation, from the one resolver Play and every page share
/// (`select_for_launch`): its authorised pair that the launch binding can
/// start is the copy; a refusal says why in words.
pub(crate) fn duckstation_play_copy(
    inputs: &super::profile_resolution::DuckStationResolutionInputs,
    saved: &SavedChoice,
) -> PlayCopy<archivefs_core::patch_manager::DuckStationProfile> {
    use super::profile_resolution::{DuckStationLaunchAuthority, select_for_launch};
    use archivefs_core::patch_manager::resolve_duckstation_native_launch_binding;
    if let Some(kept_copy) = saved.unreadable.clone() {
        return PlayCopy::ChoicesUnreadable { kept_copy };
    }
    let selection = select_for_launch(inputs);
    let mut startable = selection.discovery.profiles.iter().filter_map(|profile| {
        resolve_duckstation_native_launch_binding(profile, &selection.roots)
            .ok()
            .map(|binding| (profile, binding))
    });
    let first = startable.next();
    let many = startable.next().is_some();
    match (&selection.authority, first) {
        (DuckStationLaunchAuthority::Authorised { .. }, Some((profile, binding))) if !many => {
            PlayCopy::Exact(
                profile.clone(),
                SameCopy {
                    folder: profile.configuration_path.clone(),
                    program: binding.executable,
                    launch: binding.installation,
                    data: None,
                },
            )
        }
        (DuckStationLaunchAuthority::Authorised { .. }, Some(_)) => PlayCopy::ChooseOne {
            copies: selection.discovery.profiles.len().max(2),
        },
        (DuckStationLaunchAuthority::Refused { reason }, _) if saved.chosen.is_some() => {
            PlayCopy::ChosenUnusable {
                reason: reason.clone(),
            }
        }
        (DuckStationLaunchAuthority::Refused { .. }, _)
            if selection.discovery.profiles.len() > 1 =>
        {
            PlayCopy::ChooseOne {
                copies: selection.discovery.profiles.len(),
            }
        }
        _ => PlayCopy::NotFound,
    }
}

/// The xemu Play uses now, with Setup's `overrides`. Production only.
pub(crate) fn xemu_play_copy_now(
    overrides: &EmulatorPathOverrides,
) -> PlayCopy<archivefs_core::patch_manager::XemuProfile> {
    let saved = SavedChoice::current("xemu");
    match super::readiness_input::xemu_launch_roots(
        overrides.executable(OverridableEmulator::Xemu),
        managed_appimages("xemu"),
    ) {
        Some(roots) => xemu_play_copy(&roots, &saved),
        None => decide(Vec::new(), 0, &saved),
    }
}

/// The DuckStation Play uses now, with Setup's `overrides`. Production only.
pub(crate) fn duckstation_play_copy_now(
    overrides: &EmulatorPathOverrides,
) -> PlayCopy<archivefs_core::patch_manager::DuckStationProfile> {
    let saved = SavedChoice::current("duckstation");
    match super::profile_resolution::DuckStationResolutionInputs::from_environment(
        overrides,
        &managed_appimages("DuckStation"),
    ) {
        Ok(inputs) => duckstation_play_copy(&inputs, &saved),
        Err(_) => decide(Vec::new(), 0, &saved),
    }
}

/// The VICE Play uses now. Production only.
pub(crate) fn vice_play_copy_now() -> PlayCopy<archivefs_core::patch_manager::ViceProfile> {
    let saved = SavedChoice::current("vice");
    vice_play_copy(
        &archivefs_core::patch_manager::ViceProfileDiscoveryRoots::from_environment(),
        &saved,
    )
}

#[cfg(test)]
#[path = "play_copy/tests.rs"]
mod tests;
