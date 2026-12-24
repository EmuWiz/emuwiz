//! The one answer to "which installation does Play start for this game?".
//!
//! Every settings, cheats, mods, saves and firmware panel asks this instead
//! of finding an emulator by itself. It starts from the candidate Play
//! selected and runs the same discovery and launch binding Play runs, so it
//! cannot name a different installation than the one Play starts.
//!
//! Read-only: nothing is started, written or repaired.
//!
//! [`PlayInstallation::NotYetShared`] means this emulator is not wired yet:
//! a panel keeps working exactly as it does today. Only
//! [`PlayInstallation::Ambiguous`] and [`PlayInstallation::Gone`] mean
//! "offer no changes".

use std::path::PathBuf;

use crate::emulator_install_choice;
use crate::launch::installation::LaunchInstallation;
use crate::launch::planning::{LaunchCandidate, LaunchTarget};
use crate::patch_manager::{
    Pcsx2InstallationType, Pcsx2LaunchBlockerKind, Pcsx2ProfileDiscoveryRoots, XemuGameRequest,
    XemuInstallationType, XemuLaunchBlockerKind, XemuProfileDiscoveryRoots, XemuSystemFileKind,
    discover_pcsx2_profiles, discover_xemu_profiles, inspect_xemu_game,
    resolve_pcsx2_native_launch_binding, resolve_xemu_native_launch_binding,
};

/// What Play starts for one candidate, or why that cannot be said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayInstallation {
    /// The installation Play starts. Panels read and write here.
    Exact(Box<PlayInstallationFacts>),
    /// Play itself cannot tell which copy it would start. Offer no changes.
    Ambiguous { emulator: String, reason: String },
    /// Play itself cannot start anything for this candidate. Offer no changes.
    Gone { emulator: String, what: String },
    /// This emulator is not wired yet: panels keep working as they do today.
    NotYetShared { emulator: String },
}

/// How an installation is packaged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    Native,
    AppImage,
    Portable,
    Flatpak { app_id: String, scope: FlatpakScope },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlatpakScope {
    User,
    System,
}

/// Where this installation keeps saves. Filled in only from the profile Play
/// uses, through the save manager's own per-emulator functions; left empty
/// where none exists yet, so nobody relies on a guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveFolder {
    pub kind: SaveFolderKind,
    /// A folder, or for [`SaveFolderKind::DriveImage`] the image file.
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveFolderKind {
    /// PS1/PS2 memory cards.
    MemoryCards,
    /// PSP `SAVEDATA` and similar per-game save folders.
    SaveData,
    /// RetroArch and other cartridge battery saves.
    BatterySaves,
    SaveStates,
    /// A hard-disk image file, such as xemu's Xbox HDD.
    DriveImage,
    /// The console's EEPROM file that belongs with a drive (xemu); backed up
    /// with the drive, never edited.
    Eeprom,
}

/// How far [`PlayInstallationFacts::save_folders`] can be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveFoldersState {
    Known,
    /// Why the folders cannot be named with certainty.
    CannotTell(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayInstallationFacts {
    /// The launch adapter id, or `"retroarch"`.
    pub emulator: String,
    /// The same profile id as the candidate's [`LaunchTarget`].
    pub profile_id: String,
    /// One short name for this copy, the same on every page, such as
    /// "xemu-kvm", "xemu, Flatpak" or "PCSX2, portable (~/Games/PCSX2)".
    pub display_name: String,
    pub kind: InstallKind,
    /// The program Play runs; for a Flatpak, the `flatpak` program.
    pub program: PathBuf,
    /// Exactly how Play runs [`Self::program`].
    pub launch: LaunchInstallation,
    /// The folder holding the settings this installation reads.
    pub settings_folder: PathBuf,
    /// The exact settings file Play makes the emulator read, when there is
    /// one distinct from the emulator's own default.
    pub config_file: Option<PathBuf>,
    /// Override files Play applies on top of the settings, if any.
    pub overrides: Vec<PathBuf>,
    pub save_folders: Vec<SaveFolder>,
    /// Whether [`Self::save_folders`] is the whole truth. `Known` with an empty
    /// list means "not set"; `CannotTell` means settings EmuWiz does not read
    /// (per-game folders, sorting, saves beside the game) may put them elsewhere.
    pub save_folders_state: SaveFoldersState,
    /// RetroArch core stem.
    pub core: Option<String>,
    /// RetroArch: the core's library file Play loads (`-L`).
    pub core_library: Option<PathBuf>,
    /// Profile ids of other copies that use the same settings folder or
    /// drive (the same real path). Filled by [`installations_of`].
    pub shared_with: Vec<String>,
}

/// The installation Play starts for `candidate`, discovered from this
/// user's environment. Callers must pass the candidate Play will use for
/// the game (the one it selected after the saved choices): a tied candidate
/// is `Ambiguous`, and a RetroArch candidate Play would refuse is `Gone`. Blocking filesystem work: call from a worker thread.
#[must_use]
pub fn installation_for_play(candidate: &LaunchCandidate) -> PlayInstallation {
    if let Some(tied) = tied_candidate(candidate) {
        return tied;
    }
    match &candidate.target {
        LaunchTarget::Standalone {
            adapter_id: "pcsx2",
            profile_id,
            ..
        } => match pcsx2_roots() {
            Ok(roots) => pcsx2(profile_id, &roots),
            Err(error) => gone("pcsx2", error),
        },
        LaunchTarget::Standalone {
            adapter_id: "xemu",
            profile_id,
            ..
        } => match xemu_roots() {
            Ok(roots) => xemu(profile_id, &roots),
            Err(error) => gone("xemu", error),
        },
        LaunchTarget::Standalone {
            adapter_id: "duckstation",
            profile_id,
            ..
        } => duckstation::for_candidate(profile_id),
        LaunchTarget::Standalone { adapter_id, .. } => PlayInstallation::NotYetShared {
            emulator: (*adapter_id).to_string(),
        },
        LaunchTarget::RetroArchCore {
            profile, core_stem, ..
        } => {
            // Play refuses a candidate it would not start (a blocker, or a
            // warning other than the few it allows): so is the answer.
            if !candidate.retroarch_play_eligible() {
                return gone(
                    "retroarch",
                    candidate.blockers.first().map_or_else(
                        || "RetroArch can't start this game as it is set up".to_string(),
                        |blocker| blocker.detail.clone(),
                    ),
                );
            }
            retroarch::for_play(*profile, core_stem)
        }
    }
}

/// A candidate Play itself would not pick on its own: it is one of several
/// equally good ways to play and nothing chosen decides between them.
fn tied_candidate(candidate: &LaunchCandidate) -> Option<PlayInstallation> {
    use crate::launch::readiness::{LaunchBlockerKind, LaunchWarningKind};
    let tied = candidate
        .blockers
        .iter()
        .any(|blocker| blocker.kind == LaunchBlockerKind::AmbiguousCore)
        || candidate
            .warnings
            .iter()
            .any(|warning| warning.kind == LaunchWarningKind::MultipleEligibleProfiles);
    tied.then(|| PlayInstallation::Ambiguous {
        emulator: match &candidate.target {
            LaunchTarget::Standalone { adapter_id, .. } => (*adapter_id).to_string(),
            LaunchTarget::RetroArchCore { .. } => "retroarch".to_string(),
        },
        reason: "more than one way to play this game is set up and none is chosen; choose one in Emulator Setup"
            .into(),
    })
}

/// The discovery roots exactly as Play builds them for `emulator`.
fn pcsx2_roots() -> Result<Pcsx2ProfileDiscoveryRoots, String> {
    pcsx2_play_roots(&managed_appimages("PCSX2"))
}

/// The EmuWiz-managed AppImage of `emulator` (catalogue display name, such
/// as "PCSX2"), as Play feeds it to discovery: at most one, and none when
/// two are found or its path cannot be read exactly. Bounded and read-only.
#[must_use]
pub fn managed_appimages(emulator: &str) -> Vec<PathBuf> {
    crate::diagnostics::profiles::managed_appimage_executable_for(
        &crate::diagnostics::profiles::discover_managed_appimage_installations(),
        emulator,
    )
    .into_iter()
    .collect()
}

/// PCSX2's discovery roots as Play's launch scan builds them: the
/// environment's roots plus `managed` (EmuWiz-managed AppImages, from
/// [`managed_appimages`]) as caller-confirmed explicit programs. The one
/// builder for Play, the GUI pages and this module, so they cannot see
/// different copies. Play's PCSX2 launch scan does not add Emulator Setup's
/// PCSX2 program override, so neither does this.
pub fn pcsx2_play_roots(managed: &[PathBuf]) -> Result<Pcsx2ProfileDiscoveryRoots, String> {
    let mut roots =
        Pcsx2ProfileDiscoveryRoots::from_environment().map_err(|error| error.to_string())?;
    // A managed AppImage, like every PCSX2 AppImage, uses the ordinary
    // settings folder (see `installation_known::PCSX2`).
    roots.explicit_executables.extend(managed.iter().cloned());
    Ok(roots)
}

fn xemu_roots() -> Result<XemuProfileDiscoveryRoots, String> {
    let mut roots =
        XemuProfileDiscoveryRoots::from_environment().map_err(|error| format!("{error:?}"))?;
    roots.explicit_executables = emulator_install_choice::chosen_programs("xemu");
    Ok(roots)
}

/// One copy of `emulator` by its profile id, with the same discovery and
/// binding Play uses. For moving saves between copies and for showing a
/// copy that is not the one Play starts.
#[must_use]
pub fn installation_by_profile(emulator: &str, profile_id: &str) -> PlayInstallation {
    listed(|| answer_for_profile(emulator, profile_id))
}

/// Each copy as it is: the saved choice does not hide it from the finders.
fn listed<R>(work: impl FnOnce() -> R) -> R {
    emulator_install_choice::without_choice(work)
}

fn answer_for_profile(emulator: &str, profile_id: &str) -> PlayInstallation {
    match emulator.to_ascii_lowercase().as_str() {
        "pcsx2" => match pcsx2_roots() {
            Ok(roots) => pcsx2(profile_id, &roots),
            Err(error) => gone("pcsx2", error),
        },
        "xemu" => match xemu_roots() {
            Ok(roots) => xemu(profile_id, &roots),
            Err(error) => gone("xemu", error),
        },
        "duckstation" => duckstation::by_profile(profile_id),
        other => PlayInstallation::NotYetShared {
            emulator: other.to_string(),
        },
    }
}

/// Every copy of `emulator` EmuWiz finds, each answered exactly as
/// [`installation_by_profile`] would. Copies Play cannot start are included
/// (as [`PlayInstallation::Gone`] or `Ambiguous`), so their saves can still
/// be found. Empty for an emulator not wired yet.
#[must_use]
pub fn installations_of(emulator: &str) -> Vec<(String, PlayInstallation)> {
    let profile_ids: Vec<String> = match emulator.to_ascii_lowercase().as_str() {
        "pcsx2" => pcsx2_roots()
            .ok()
            .and_then(|roots| discover_pcsx2_profiles(&roots).ok())
            .map(|discovery| {
                discovery
                    .profiles
                    .into_iter()
                    .map(|p| p.profile_id)
                    .collect()
            })
            .unwrap_or_default(),
        "xemu" => xemu_roots()
            .map(|roots| {
                discover_xemu_profiles(&roots)
                    .profiles
                    .into_iter()
                    .map(|p| p.profile_id)
                    .collect()
            })
            .unwrap_or_default(),
        "duckstation" => duckstation::profile_ids(),
        _ => Vec::new(),
    };
    let mut answers: Vec<(String, PlayInstallation)> = profile_ids
        .into_iter()
        .map(|id| {
            let answer = installation_by_profile(emulator, &id);
            (id, answer)
        })
        .collect();
    mark_shared(&mut answers);
    answers
}

/// Fills `shared_with`: copies whose settings folder or drive is the same
/// real file or folder.
fn mark_shared(answers: &mut [(String, PlayInstallation)]) {
    let places: Vec<(String, Vec<PathBuf>)> = answers
        .iter()
        .filter_map(|(id, answer)| match answer {
            PlayInstallation::Exact(facts) => Some((
                id.clone(),
                std::iter::once(&facts.settings_folder)
                    .chain(facts.save_folders.iter().map(|folder| &folder.path))
                    .filter_map(|path| std::fs::canonicalize(path).ok())
                    .collect(),
            )),
            _ => None,
        })
        .collect();
    for (id, answer) in answers.iter_mut() {
        let PlayInstallation::Exact(facts) = answer else {
            continue;
        };
        let mine = places
            .iter()
            .find(|(other, _)| other == id)
            .map(|(_, paths)| paths.clone())
            .unwrap_or_default();
        facts.shared_with = places
            .iter()
            .filter(|(other, paths)| other != id && paths.iter().any(|path| mine.contains(path)))
            .map(|(other, _)| other.clone())
            .collect();
    }
}

/// The installation Play starts for `emulator`, for a panel that has no
/// game (and so no launch candidate): the one copy a program binds to,
/// with Play's saved-choice rules. Several copies and no choice is
/// `Ambiguous` (Play would ask); a chosen copy that cannot be used is
/// `Gone`, with the reason. Blocking filesystem work: call from a worker.
#[must_use]
pub fn installation_play_uses(emulator: &str) -> PlayInstallation {
    match emulator.to_ascii_lowercase().as_str() {
        "pcsx2" => match pcsx2_roots() {
            Ok(roots) => pcsx2_play_uses(&roots),
            Err(error) => gone("pcsx2", error),
        },
        "duckstation" => match duckstation::DuckStationPlayInputs::from_environment() {
            Ok(inputs) => duckstation::duckstation_play_uses(&inputs),
            Err(error) => gone("duckstation", error),
        },
        other => PlayInstallation::NotYetShared {
            emulator: other.to_string(),
        },
    }
}

/// The xemu Play starts, for a panel with no game: Play's own pick
/// ([`crate::launch::xemu_choice`]) from `roots` and `remembered`, which the
/// caller builds exactly as Play does (the GUI's `xemu_launch_roots` with
/// Setup's program and the managed AppImages, and Play's remembered xemu).
/// Core cannot build them itself, so `installation_play_uses("xemu")` stays
/// `NotYetShared`. Several startable copies and nothing to choose between
/// them is `Ambiguous` (Play would ask); otherwise a refusal is `Gone`, in
/// Play's own words. Blocking filesystem work: call from a worker.
#[must_use]
pub fn xemu_play_uses(
    roots: &XemuProfileDiscoveryRoots,
    remembered: Option<&str>,
) -> PlayInstallation {
    xemu_play_uses_with(
        roots,
        crate::launch::XemuDecisionInputs {
            choice_profile: None,
            remembered,
        },
    )
}

/// [`xemu_play_uses`] with the player's choice for the system.
#[must_use]
pub fn xemu_play_uses_with(
    roots: &XemuProfileDiscoveryRoots,
    inputs: crate::launch::XemuDecisionInputs<'_>,
) -> PlayInstallation {
    let remembered = inputs.remembered;
    match crate::launch::xemu_choice_with(roots, inputs) {
        Ok(choice) => xemu(&choice.profile_id, roots),
        Err(reason) => {
            let startable = discover_xemu_profiles(roots)
                .profiles
                .iter()
                .filter(|profile| resolve_xemu_native_launch_binding(profile).is_ok())
                .count();
            if remembered.is_none() && startable > 1 {
                PlayInstallation::Ambiguous {
                    emulator: "xemu".into(),
                    reason,
                }
            } else {
                gone("xemu", reason)
            }
        }
    }
}

/// The xemu settings folder Play starts when a copy is chosen in Emulator
/// Setup: exactly that copy (its settings, drive and EEPROM), for a page or
/// session that must use the same xemu as Play. `None` when nothing is
/// chosen (the caller's own rule applies); `Err` with the reason, in the
/// cards' words, when the chosen copy cannot be started. Never another
/// copy. Reads settings files only; call from a worker.
#[must_use]
pub fn xemu_chosen_copy(
    roots: &XemuProfileDiscoveryRoots,
) -> Option<Result<crate::patch_manager::XemuProfile, String>> {
    let saved = emulator_install_choice::get("xemu").is_some()
        || emulator_install_choice::choices_unreadable().is_some();
    // The programs Play was told to use (the older program setting, or an
    // EmuWiz-managed copy): a choice too when none is saved, so every route
    // gives the same answer as Play. A saved choice always wins over them.
    let pinned: &[PathBuf] = if saved {
        &[]
    } else {
        &roots.explicit_executables
    };
    if !saved && pinned.is_empty() {
        return None;
    }
    let mut bound: Vec<_> = discover_xemu_profiles(roots)
        .profiles
        .into_iter()
        .filter(|profile| {
            resolve_xemu_native_launch_binding(profile)
                .is_ok_and(|binding| pinned.is_empty() || pinned.contains(&binding.executable))
        })
        .collect();
    Some(match (bound.pop(), bound.is_empty()) {
        (Some(one), true) => Ok(one),
        (Some(_), false) => Err("more than one xemu matches the copy you chose".into()),
        (None, _) if !saved => Err("the xemu set for EmuWiz can't be started".into()),
        (None, _) => Err(why_nothing_starts("xemu")),
    })
}

pub(crate) fn pcsx2_play_uses(roots: &Pcsx2ProfileDiscoveryRoots) -> PlayInstallation {
    let Ok(discovery) = discover_pcsx2_profiles(roots) else {
        return gone("pcsx2", "PCSX2's settings could not be read");
    };
    let bound: Vec<String> = discovery
        .profiles
        .iter()
        .filter(|profile| resolve_pcsx2_native_launch_binding(profile, roots).is_ok())
        .map(|profile| profile.profile_id.clone())
        .collect();
    match bound.as_slice() {
        [one] => pcsx2(one, roots),
        [] => gone("pcsx2", why_nothing_starts("PCSX2")),
        _ => PlayInstallation::Ambiguous {
            emulator: "pcsx2".into(),
            reason: "more than one PCSX2 is set up and none is chosen in Emulator Setup".into(),
        },
    }
}

/// Why no copy of `display_name` can be started, in the words the cards use.
fn why_nothing_starts(display_name: &str) -> String {
    use crate::emulator_install_choice::ChosenCopyProblem;
    match emulator_install_choice::chosen_copy_problem(display_name) {
        Some(ChosenCopyProblem::Gone) => format!("the {display_name} you chose can't be found"),
        Some(ChosenCopyProblem::PlaceUnavailable { folder }) => format!(
            "the {display_name} you chose is in {}, which isn't available",
            folder.display()
        ),
        Some(ChosenCopyProblem::NotReady) => {
            format!("the {display_name} you chose isn't ready to play yet")
        }
        Some(ChosenCopyProblem::ChoicesUnreadable { kept_copy }) => {
            emulator_install_choice::choices_unreadable_sentence(display_name, &kept_copy)
        }
        Some(ChosenCopyProblem::FlatpakNotStartable) => {
            format!("you chose the Flatpak version of {display_name}, which EmuWiz can't start yet")
        }
        None => format!("no copy of {display_name} can be started"),
    }
}

fn gone(emulator: &str, what: impl Into<String>) -> PlayInstallation {
    PlayInstallation::Gone {
        emulator: emulator.into(),
        what: what.into(),
    }
}

/// The display name of one copy of `emulator` (its usual name, such as
/// "PCSX2"); `standard_program` is the file name its ordinary native build
/// has, so a differently named program (xemu-kvm) keeps its own name.
fn display_name(
    emulator: &str,
    standard_program: &str,
    kind: &InstallKind,
    program: &std::path::Path,
    settings_folder: &std::path::Path,
) -> String {
    let file = program
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    match kind {
        InstallKind::Flatpak {
            scope: FlatpakScope::User,
            ..
        } => format!("{emulator}, Flatpak"),
        InstallKind::Flatpak {
            scope: FlatpakScope::System,
            ..
        } => format!("{emulator}, Flatpak (system)"),
        InstallKind::AppImage => format!("{emulator}, AppImage"),
        InstallKind::Portable => format!("{emulator}, portable ({})", settings_folder.display()),
        InstallKind::Native if !file.is_empty() && file != standard_program => file,
        InstallKind::Native => emulator.to_string(),
    }
}

fn kind_of(
    launch: &LaunchInstallation,
    portable: bool,
    scope: Option<FlatpakScope>,
) -> InstallKind {
    match launch {
        LaunchInstallation::Flatpak { app_id } => InstallKind::Flatpak {
            app_id: app_id.clone(),
            scope: scope.unwrap_or(FlatpakScope::User),
        },
        _ if portable => InstallKind::Portable,
        LaunchInstallation::AppImage { .. } => InstallKind::AppImage,
        LaunchInstallation::Native => InstallKind::Native,
    }
}

/// [`pcsx2`] on a test's own roots, for the agreement tests in other crates
/// (Mr Wizzy and Saves name exactly these facts). Never reads the real
/// environment.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
#[must_use]
pub fn pcsx2_installation_on_roots(
    profile_id: &str,
    roots: &Pcsx2ProfileDiscoveryRoots,
) -> PlayInstallation {
    pcsx2(profile_id, roots)
}

/// PCSX2: the same discovery and binding as Play's PCSX2 launch
/// (`launch_readiness_page::pcsx2_launch_request` and
/// [`crate::launch::pcsx2_execution`]).
pub(crate) fn pcsx2(profile_id: &str, roots: &Pcsx2ProfileDiscoveryRoots) -> PlayInstallation {
    const EMULATOR: &str = "pcsx2";
    let discovery = match discover_pcsx2_profiles(roots) {
        Ok(discovery) => discovery,
        Err(error) => return gone(EMULATOR, error.to_string()),
    };
    let Some(profile) = discovery
        .profiles
        .iter()
        .find(|profile| profile.profile_id == profile_id)
    else {
        return gone(
            EMULATOR,
            format!("the PCSX2 settings folder {profile_id} is no longer there"),
        );
    };
    let binding = match resolve_pcsx2_native_launch_binding(profile, roots) {
        Ok(binding) => binding,
        Err(blocker) if blocker.kind == Pcsx2LaunchBlockerKind::AmbiguousExecutable => {
            return PlayInstallation::Ambiguous {
                emulator: EMULATOR.into(),
                reason: blocker.detail,
            };
        }
        Err(blocker) => return gone(EMULATOR, blocker.detail),
    };
    let scope = match profile.installation_type {
        Pcsx2InstallationType::FlatpakUser => Some(FlatpakScope::User),
        Pcsx2InstallationType::FlatpakSystem => Some(FlatpakScope::System),
        _ => None,
    };
    let portable = profile.installation_type == Pcsx2InstallationType::Portable;
    let kind = kind_of(&binding.installation, portable, scope);
    PlayInstallation::Exact(Box::new(PlayInstallationFacts {
        emulator: EMULATOR.into(),
        profile_id: profile.profile_id.clone(),
        display_name: display_name(
            "PCSX2",
            "pcsx2-qt",
            &kind,
            &binding.executable,
            &profile.configuration_path,
        ),
        kind,
        program: binding.executable,
        launch: binding.installation,
        settings_folder: profile.configuration_path.clone(),
        config_file: None,
        overrides: Vec::new(),
        save_folders: Vec::new(),
        save_folders_state: SaveFoldersState::Known,
        core: None,
        core_library: None,
        shared_with: Vec::new(),
    }))
}

const XEMU_FLATPAK: &str = "app.xemu.xemu";

/// xemu: the same discovery and binding as Play's xemu launch
/// ([`crate::launch::xemu_execution`]), with the player's chosen program
/// passed in exactly as Play passes it. Each xemu has its own virtual hard
/// drive, reported as a [`SaveFolderKind::DriveImage`] entry: Xbox saves
/// live inside it.
pub(crate) fn xemu(profile_id: &str, roots: &XemuProfileDiscoveryRoots) -> PlayInstallation {
    const EMULATOR: &str = "xemu";
    let discovery = discover_xemu_profiles(roots);
    let Some(profile) = discovery
        .profiles
        .iter()
        .find(|profile| profile.profile_id == profile_id)
    else {
        return gone(
            EMULATOR,
            format!("the xemu settings folder {profile_id} is no longer there"),
        );
    };
    let binding = match resolve_xemu_native_launch_binding(profile) {
        Ok(binding) => binding,
        Err(blocker) if blocker.kind == XemuLaunchBlockerKind::AmbiguousExecutable => {
            return PlayInstallation::Ambiguous {
                emulator: EMULATOR.into(),
                reason: blocker.detail,
            };
        }
        Err(blocker) => return gone(EMULATOR, blocker.detail),
    };
    let flatpak = profile.installation_type == XemuInstallationType::FlatpakUser;
    let launch = if flatpak {
        LaunchInstallation::Flatpak {
            app_id: XEMU_FLATPAK.into(),
        }
    } else if binding
        .executable
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("AppImage"))
    {
        LaunchInstallation::AppImage {
            extract_and_run: false,
        }
    } else {
        LaunchInstallation::Native
    };
    let kind = kind_of(
        &launch,
        profile.installation_type == XemuInstallationType::Portable,
        flatpak.then_some(FlatpakScope::User),
    );
    let save_folders: Vec<SaveFolder> = inspect_xemu_game(profile, &XemuGameRequest::default())
        .config
        .system_files
        .into_iter()
        .filter_map(|file| {
            let kind = match file.kind {
                XemuSystemFileKind::HddImage => SaveFolderKind::DriveImage,
                XemuSystemFileKind::Eeprom => SaveFolderKind::Eeprom,
                _ => return None,
            };
            Some(SaveFolder {
                kind,
                path: file.configured_path?,
            })
        })
        .collect();
    PlayInstallation::Exact(Box::new(PlayInstallationFacts {
        emulator: EMULATOR.into(),
        profile_id: profile.profile_id.clone(),
        display_name: display_name(
            "xemu",
            "xemu",
            &kind,
            &binding.executable,
            &profile.configuration_path,
        ),
        kind,
        program: binding.executable,
        launch,
        settings_folder: profile.configuration_path.clone(),
        config_file: Some(profile.config_path.clone()),
        overrides: Vec::new(),
        save_folders,
        save_folders_state: SaveFoldersState::Known,
        core: None,
        core_library: None,
        shared_with: Vec::new(),
    }))
}

#[path = "play_installation_retroarch.rs"]
mod retroarch;

#[path = "play_installation_duckstation.rs"]
pub mod duckstation;

#[cfg(test)]
#[path = "play_installation_tests.rs"]
mod tests;
