//! The launch-readiness input builder, separated from live `ArchiveFsApp`
//! state. Every read the builder makes goes through [`ReadinessSources`], so
//! the same code serves the selected game (borrowing the app) and any later
//! caller that supplies its own immutable snapshots.

use super::media_checks::{self, Checked};
use super::program_facts;
use crate::*;
use archivefs_core::launch::unverified_media::MediaSystemEvidence;

use super::controller::disc_files_diagnostic;
use super::profile_resolution::{
    DuckStationLaunchAuthority, DuckStationLaunchSelection, DuckStationResolutionInputs,
    select_for_launch,
};

/// The content refusal every standalone option gets for a game Play would
/// serve from a temporary place (a zipped cartridge, a mounted archive).
pub(crate) const ARCHIVE_NEEDS_RETROARCH: &str =
    "a game inside an archive launches through RetroArch only";

/// What the builder reads, borrowed. The app builds one from itself; nothing
/// here is mutated and nothing is launched.
pub(crate) struct ReadinessSources<'a> {
    pub(crate) readiness: &'a EmulatorReadinessState,
    pub(crate) evidence: &'a selected_evidence_page::SelectedEvidenceState,
    pub(crate) focused: Option<&'a Path>,
    pub(crate) cheat_workflow: &'a Option<CheatWorkflowState>,
    pub(crate) database_snapshot: Option<&'a CachedLibrarySnapshot>,
    pub(crate) database_generation: u64,
    pub(crate) freshness_for:
        &'a dyn Fn(&Path, Option<&LoadedData>) -> archivefs_core::launch::EvidenceFreshness,
    pub(crate) member_path: &'a dyn Fn(&ArchiveRecord) -> Option<PathBuf>,
    pub(crate) is_scummvm_folder: &'a dyn Fn(&Path) -> bool,
    pub(crate) loose_ref:
        &'a dyn Fn(&Path) -> Checked<Option<archivefs_core::launch::LaunchContentRef>>,
    /// True only for a catalogued `arcade_set_directory` at exactly this path.
    pub(crate) is_arcade_set_directory: &'a dyn Fn(&Path) -> bool,
    /// The catalogue's platform for exactly this path. The saved-library
    /// snapshot is not loaded on the v2 routes, so the live record cannot be
    /// the only source of the platform.
    pub(crate) platform_hint: &'a dyn Fn(&Path) -> Option<String>,
    /// How the catalogue's platform for exactly this path was set
    /// (`platform_assignments.source`: "manual", "folder_alias", ...).
    pub(crate) platform_source: &'a dyn Fn(&Path) -> Option<String>,
    /// The system a current verified catalogue match gives exactly this
    /// unchanged file (see `unverified_media::Established`).
    pub(crate) verified_system: &'a dyn Fn(&Path) -> Checked<Option<&'static str>>,
    /// The system exactly this path was verified as, when the file has
    /// plainly been changed since (`VerifiedSystem::changed_since_verified`).
    /// Only words the refusal; it never allows a launch.
    pub(crate) verified_then_changed: &'a dyn Fn(&Path) -> Checked<Option<&'static str>>,
    /// A one-launch "Try anyway" system for exactly this path (in memory
    /// only; see `unverified_media`). Background workers never have one.
    pub(crate) system_trial: &'a dyn Fn(&Path) -> Option<&'static str>,
    /// The person's saved "Remember this launch choice" for this unchanged
    /// file, if any (see `archivefs_core::launch::remembered_launch_system`).
    pub(crate) remembered_system: &'a dyn Fn(&Path) -> Option<&'static str>,
    /// The catalogue row for this file is known and records no system at all
    /// (distinct from "not loaded yet").
    pub(crate) system_unknown: &'a dyn Fn(&Path) -> bool,
    /// How fresh the PCSX2 and Flycast BIOS answers must be. Only the drawn
    /// readiness card may ask for `Shown`; everything that can lead to a
    /// launch asks for `Fresh` (see `firmware_answers`).
    pub(crate) firmware_use: super::firmware_answers::FirmwareUse,
}

/// The PSP emulator a zipped PSP disc is started with: the one profile of the
/// scanned setup that can be started, never a guess between two.
fn psp_zip_setup(
    readiness: &crate::emulator_readiness_state::EmulatorReadinessState,
) -> Option<launch_readiness_page::disc_zip::PspZipSetup> {
    let managed =
        managed_appimage_explicit_executables(&discover_managed_appimage_installations(), "PPSSPP");
    let roots = super::play_copy::ppsspp_play_roots(&readiness.emulator_setup_overrides, &managed)?;
    let discovery = archivefs_core::patch_manager::discover_ppsspp_profiles(&roots);
    let mut startable = discovery.profiles.iter().filter(|profile| {
        archivefs_core::patch_manager::resolve_ppsspp_native_launch_binding(profile).is_ok()
    });
    let profile = startable.next()?.clone();
    if startable.next().is_some() {
        return None;
    }
    Some(launch_readiness_page::disc_zip::PspZipSetup {
        roots,
        profile,
        known_disc_id: None,
    })
}

/// The DuckStation a zipped PlayStation disc is started with: the one the
/// shared resolver authorises (the same answer Play and every page use), and
/// only when exactly one of its profiles can be started. Never a guess between
/// two; `None` then, and the Launch page says what to choose.
fn ps1_zip_setup(
    readiness: &crate::emulator_readiness_state::EmulatorReadinessState,
) -> Option<launch_readiness_page::disc_zip::Ps1ZipSetup> {
    let managed = managed_appimage_explicit_executables(
        &discover_managed_appimage_installations(),
        "DuckStation",
    );
    let inputs = DuckStationResolutionInputs::from_environment(
        &readiness.emulator_setup_overrides,
        &managed,
    )
    .ok()?;
    let selection = select_for_launch(&inputs);
    if matches!(
        selection.authority,
        DuckStationLaunchAuthority::Refused { .. }
    ) {
        return None;
    }
    let mut startable = selection.discovery.profiles.iter().filter(|profile| {
        archivefs_core::patch_manager::resolve_duckstation_native_launch_binding(
            profile,
            &selection.roots,
        )
        .is_ok()
    });
    let profile = startable.next()?.clone();
    if startable.next().is_some() {
        return None;
    }
    let firmware_evidence = match &readiness.pcsx2_firmware_evidence {
        Pcsx2FirmwareEvidenceState::Ready(evidence) => evidence.clone(),
        _ => Vec::new(),
    };
    Some(launch_readiness_page::disc_zip::Ps1ZipSetup {
        roots: selection.roots,
        profile,
        firmware_evidence,
        known_serial: None,
    })
}

/// The PCSX2 a zipped PlayStation 2 disc is started with: the one profile of the
/// scanned PCSX2 setup that can be started. Never a guess between two.
fn ps2_zip_setup(
    readiness: &crate::emulator_readiness_state::EmulatorReadinessState,
) -> Option<launch_readiness_page::disc_zip::Ps2ZipSetup> {
    let Pcsx2LaunchProfilesState::Ready(ready) = &readiness.pcsx2_launch_profiles else {
        return None;
    };
    let mut startable = ready.discovery.profiles.iter().filter(|profile| {
        archivefs_core::patch_manager::resolve_pcsx2_native_launch_binding(profile, &ready.roots)
            .is_ok()
    });
    let profile = startable.next()?.clone();
    if startable.next().is_some() {
        return None;
    }
    let firmware_evidence = match &readiness.pcsx2_firmware_evidence {
        Pcsx2FirmwareEvidenceState::Ready(evidence) => evidence.clone(),
        _ => Vec::new(),
    };
    Some(launch_readiness_page::disc_zip::Ps2ZipSetup {
        roots: ready.roots.clone(),
        profile,
        firmware_evidence,
        expected_firmware: archivefs_core::launch::Pcsx2ExpectedFirmware::Verified,
        known_serial: None,
    })
}

/// Where to look for the emulator that plays a zipped disc, for `system`
/// ("Xbox", "Xbox360" or "PSX"). The same places the Launch page looks.
pub(crate) fn disc_zip_roots(
    readiness: &crate::emulator_readiness_state::EmulatorReadinessState,
    system: &str,
) -> Option<launch_readiness_page::disc_zip::DiscZipRoots> {
    use launch_readiness_page::disc_zip::DiscZipRoots;
    if system.eq_ignore_ascii_case("Xbox360") {
        let (roots, _) = xenia_launch_discovery(
            &readiness.xenia_profiles,
            readiness
                .emulator_setup_overrides
                .program_in_force(crate::emulator_setup_overrides::OverridableEmulator::Xenia)
                .as_deref(),
            archivefs_core::patch_manager::xenia_data_home_from_environment().as_deref(),
        );
        return Some(DiscZipRoots::Xbox360(roots));
    }
    if system.eq_ignore_ascii_case("Xbox") {
        return xemu_launch_roots(
            readiness
                .emulator_setup_overrides
                .executable(crate::emulator_setup_overrides::OverridableEmulator::Xemu),
            managed_appimage_explicit_executables(
                &discover_managed_appimage_installations(),
                "xemu",
            ),
        )
        .map(|mut roots| {
            roots.once = readiness.xemu_once.clone();
            let remembered = readiness
                .remembered_emulator_profiles
                .iter()
                .find(|profile| profile.adapter == "xemu")
                .map(|profile| profile.profile_id.clone());
            // The player's choice for the system (a ZIP's game is not known
            // before it is unpacked), so a ZIP starts what the .iso would.
            let choice = launch_readiness_page::disc_zip::XemuZipChoices::of(
                readiness.launch_choices.inputs(),
            );
            DiscZipRoots::Xbox(Box::new(roots), remembered, Box::new(choice))
        });
    }
    if system.eq_ignore_ascii_case(archivefs_core::launch::DUCKSTATION_SUPPORTED_PLATFORM_ID) {
        return ps1_zip_setup(readiness).map(|setup| DiscZipRoots::Ps1(Box::new(setup)));
    }
    if system
        .eq_ignore_ascii_case(archivefs_core::launch::pcsx2_command::PCSX2_SUPPORTED_PLATFORM_ID)
    {
        return ps2_zip_setup(readiness).map(|setup| DiscZipRoots::Ps2(Box::new(setup)));
    }
    if system
        .eq_ignore_ascii_case(archivefs_core::launch::ppsspp_command::PPSSPP_SUPPORTED_PLATFORM_ID)
    {
        return psp_zip_setup(readiness).map(|setup| DiscZipRoots::Psp(Box::new(setup)));
    }
    if system.eq_ignore_ascii_case(archivefs_core::launch::DOLPHIN_SUPPORTED_PLATFORM_ID)
        || system.eq_ignore_ascii_case("Wii")
    {
        return dolphin_archive_setup(readiness, system, None)
            .ok()
            .map(|setup| DiscZipRoots::Dolphin(Box::new(setup)));
    }
    None
}

/// The Dolphin a disc in an archive is started with: the already scanned
/// profile the player's saved choice names (for the game, when `game_key` is
/// known, else for the system), or with nothing chosen the only one that can
/// be started. Never a guess between two, and never another one in place of
/// the chosen one; `Err` says why, and nothing is unpacked.
pub(crate) fn dolphin_archive_setup(
    readiness: &crate::emulator_readiness_state::EmulatorReadinessState,
    system: &str,
    game_key: Option<&str>,
) -> Result<launch_readiness_page::disc_zip::DolphinZipSetup, NoArchiveDolphin> {
    use crate::emulator_setup::state::DolphinLocalProfilesState as Found;
    let ready = match &readiness.dolphin_local_profiles {
        Found::Ready(ready) => ready,
        Found::NotScanned | Found::Scanning { .. } => {
            return Err(NoArchiveDolphin::because(
                "EmuWiz is still looking for your Dolphin. Press Play again in a moment. Nothing was unpacked.",
            ));
        }
        Found::Error(why) => {
            return Err(NoArchiveDolphin::because(format!(
                "EmuWiz could not look for your Dolphin ({why}). Press Choose the emulator, then Check again. Nothing was unpacked."
            )));
        }
    };
    let startable: Vec<_> = ready
        .discovery
        .profiles
        .iter()
        .filter(|profile| {
            archivefs_core::patch_manager::resolve_dolphin_native_launch_binding(
                profile,
                &ready.roots,
            )
            .is_ok()
        })
        .collect();
    let choice = archivefs_core::launch::launch_choice::effective_choice(
        if system.eq_ignore_ascii_case("Wii") {
            "Wii"
        } else {
            archivefs_core::launch::DOLPHIN_SUPPORTED_PLATFORM_ID
        },
        game_key,
        readiness.launch_choices.inputs(),
    )
    .map(|choice| choice.map(|(_, option)| option));
    let ids: Vec<&str> = startable
        .iter()
        .map(|profile| profile.profile_id.as_str())
        .collect();
    let at = dolphin_for_archive(&ids, choice)?;
    Ok(launch_readiness_page::disc_zip::DolphinZipSetup {
        roots: ready.roots.clone(),
        profile: startable[at].clone(),
        known_game_id: None,
    })
}

/// Why no Dolphin is started on a disc in an archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NoArchiveDolphin {
    pub(crate) why: String,
    /// The one Dolphin that could, where something else is the saved choice:
    /// offered as "Play once", as the option a one-time choice names.
    pub(crate) play_once: Option<String>,
}

impl NoArchiveDolphin {
    fn because(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            play_once: None,
        }
    }
}

pub(crate) const NO_DOLPHIN_READY: &str = "No Dolphin is ready to start yet. A new Dolphin has to be started once by itself first. Then press Choose the emulator, Check again, and play the game again. Nothing was unpacked.";

pub(crate) const SEVERAL_DOLPHINS: &str = "More than one Dolphin could start this disc, and EmuWiz does not pick one for you. Choose one in Emulator Setup, then press Play again. Nothing was unpacked.";

/// Which of the `startable` Dolphin profiles plays a disc in an archive.
fn dolphin_for_archive(
    startable: &[&str],
    choice: Result<Option<&str>, String>,
) -> Result<usize, NoArchiveDolphin> {
    let choice = choice.map_err(|why| {
        NoArchiveDolphin::because(format!(
            "EmuWiz could not read your saved emulator choices ({why}), so it will not guess which Dolphin to start. Nothing was unpacked."
        ))
    })?;
    match choice {
        Some(option) => startable
            .iter()
            .position(|id| option.strip_prefix("standalone/dolphin/") == Some(*id))
            .ok_or_else(|| NoArchiveDolphin {
                why: format!(
                    "You chose {} for this game or its system, and it cannot start a game from an archive now. EmuWiz starts no other emulator in its place by itself. Nothing was unpacked, and your choice stays as it is.",
                    archivefs_core::launch::launch_choice::describe_option_id(option)
                ),
                play_once: match startable {
                    [one] => Some(format!("standalone/dolphin/{one}")),
                    _ => None,
                },
            }),
        None if startable.len() == 1 => Ok(0),
        None if startable.is_empty() => Err(NoArchiveDolphin::because(NO_DOLPHIN_READY)),
        None => Err(NoArchiveDolphin::because(SEVERAL_DOLPHINS)),
    }
}

#[cfg(test)]
mod dolphin_archive_choice_tests {
    use super::{NO_DOLPHIN_READY, SEVERAL_DOLPHINS, dolphin_for_archive};

    const TWO: [&str; 2] = ["dolphin:/home/user/a/User", "dolphin:/home/user/b/User"];

    #[test]
    fn with_nothing_chosen_only_a_single_dolphin_is_started() {
        assert_eq!(dolphin_for_archive(&TWO[..1], Ok(None)), Ok(0));
        for (startable, why) in [(&TWO[..0], NO_DOLPHIN_READY), (&TWO[..], SEVERAL_DOLPHINS)] {
            assert_eq!(
                dolphin_for_archive(startable, Ok(None)),
                Err(super::NoArchiveDolphin::because(why))
            );
        }
    }

    #[test]
    fn the_chosen_dolphin_is_started_and_no_other_in_its_place() {
        let second = format!("standalone/dolphin/{}", TWO[1]);
        assert_eq!(dolphin_for_archive(&TWO, Ok(Some(&second))), Ok(1));
        // The chosen one is not ready: the only other one is not taken.
        let refused = dolphin_for_archive(&TWO[..1], Ok(Some(&second))).unwrap_err();
        assert!(refused.why.contains("/home/user/b/User"), "{refused:?}");
        let first = format!("standalone/dolphin/{}", TWO[0]);
        assert_eq!(refused.play_once, Some(first), "offered, not taken");
        let core = "retroarch/native/user/dolphin_libretro";
        let refused = dolphin_for_archive(&TWO[..1], Ok(Some(core))).unwrap_err();
        assert!(refused.why.contains("RetroArch core"), "{refused:?}");
        // Two could: no "Play once" that would have to guess.
        let refused = dolphin_for_archive(&TWO, Ok(Some(core))).unwrap_err();
        assert_eq!(refused.play_once, None);
        assert!(dolphin_for_archive(&TWO[..1], Err("damaged".into())).is_err());
    }
}

/// The xemu setup the player's saved choice for the Xbox system names (a
/// game's own choice is only known where its key is: the card).
pub(crate) fn xemu_system_choice(
    inputs: archivefs_core::launch::launch_choice::LaunchChoiceInputs<'_>,
) -> Option<String> {
    xemu_choice_for(inputs, None)
}

/// The xemu setup chosen for one game (`Some(key)`) or for the system.
pub(crate) fn xemu_choice_for(
    inputs: archivefs_core::launch::launch_choice::LaunchChoiceInputs<'_>,
    game_key: Option<&str>,
) -> Option<String> {
    archivefs_core::launch::launch_choice::effective_choice(
        archivefs_core::launch::XEMU_SUPPORTED_PLATFORM_ID,
        game_key,
        inputs,
    )
    .ok()
    .flatten()
    .and_then(|(_, option)| option.strip_prefix("standalone/xemu/").map(str::to_owned))
}

/// With a remembered xemu setup that is no longer there, no other one is
/// offered or taken in its place.
fn xemu_gone_remembered_holds(
    inputs: &mut [archivefs_core::launch::StandaloneProfileInput],
    default_profile: &mut Option<String>,
    remembered: Option<&str>,
) -> Option<String> {
    let remembered = remembered?;
    if inputs.iter().any(|input| input.profile_id == remembered) {
        return None;
    }
    for input in inputs.iter_mut() {
        input.eligible = false;
    }
    *default_profile = None;
    // The settings folder that was remembered, for the card's sentence.
    Some(
        remembered
            .strip_prefix("xemu:")
            .unwrap_or(remembered)
            .to_string(),
    )
}

/// The xemu setups Play may use, and which one it takes when the player has
/// saved none: the chosen program's, or else the only one there is.
#[cfg(test)]
fn xemu_profile_inputs(
    roots: &archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
    chosen: Option<&std::path::Path>,
) -> (
    Vec<archivefs_core::launch::StandaloneProfileInput>,
    Option<String>,
) {
    let mut roots = roots.clone();
    if let Some(chosen) = chosen
        && !roots.explicit_executables.iter().any(|one| one == chosen)
    {
        roots.explicit_executables.push(chosen.to_path_buf());
    }
    let decision = archivefs_core::launch::decide_xemu(&roots, Default::default());
    let discovery = archivefs_core::patch_manager::discover_xemu_profiles(
        &archivefs_core::launch::roots_for_decided(&roots, &decision),
    );
    xemu_profile_inputs_for(&discovery, &decision, false)
}

/// A decision's reason as a sentence of the card ("The xemu you chose can't
/// be found." ...), the form the held card recognises as its own.
fn xemu_card_words(reason: &str) -> String {
    let mut words = reason.trim().to_owned();
    if let Some(first) = words.get(..1) {
        words.replace_range(..1, &first.to_uppercase());
    }
    if !words.ends_with(['.', '?', '!']) {
        words.push('.');
    }
    words
}

/// Directly before a start, on the worker that starts: the xemu decided from
/// what is stored NOW must still be the one the card was drawn for. If the
/// choice, the older setting, the remembered setup or the xemus installed
/// have changed since, nothing is started and the reason is said. A start the
/// player asked for once ("Play once", "Use once") is its own decision and is
/// not checked against what is stored; it also never changes it.
///
/// # Errors
/// The reason nothing is started.
pub(crate) fn xemu_still_decided_with(
    request: &archivefs_core::launch::XemuLaunchRequest,
    base: &archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
    remembered: Option<&str>,
    saved: Result<&[archivefs_core::launch::launch_choice::LaunchPreference], &str>,
    once_by_player: bool,
) -> Result<(), String> {
    if once_by_player {
        return Ok(());
    }
    if let Err(why) = saved {
        return Err(format!(
            "EmuWiz could not read your saved emulator choices ({why}), so it will not guess \
             which xemu to start. Nothing was started."
        ));
    }
    let own = xemu_choice_for(
        archivefs_core::launch::launch_choice::LaunchChoiceInputs {
            once: None,
            preferences: saved,
        },
        Some(&request.expected_game_key),
    );
    match archivefs_core::launch::decide_xemu(
        base,
        archivefs_core::launch::XemuDecisionInputs {
            choice_profile: own.as_deref(),
            remembered,
        },
    ) {
        archivefs_core::launch::XemuDecision::Start {
            profile_id,
            program,
        } if profile_id == request.profile_id
            && archivefs_core::emulator_install_choice::same_program(
                &program,
                &request.expected_executable,
            ) =>
        {
            Ok(())
        }
        _ => Err(
            "Your xemu choice or the xemus installed changed while the game was \
             being started. Nothing was started; press Play again."
                .into(),
        ),
    }
}

#[cfg(test)]
thread_local! {
    /// Tests only: the saved choices "stored now" at the start.
    pub(crate) static XEMU_TEST_SAVED: std::cell::RefCell<
        Option<Result<Vec<archivefs_core::launch::launch_choice::LaunchPreference>, String>>,
    > = const { std::cell::RefCell::new(None) };
}

/// [`xemu_still_decided_with`] on what is stored on this computer now (in a
/// test: what the test stored; nothing stored means nothing to compare).
#[cfg(test)]
pub(crate) fn xemu_still_decided(
    request: &archivefs_core::launch::XemuLaunchRequest,
    once_by_player: bool,
) -> Result<(), String> {
    let (Some(base), Some(saved)) = (
        XEMU_TEST_ROOTS.with(|cell| cell.borrow().clone()),
        XEMU_TEST_SAVED.with(|cell| cell.borrow().clone()),
    ) else {
        return Ok(());
    };
    xemu_still_decided_with(
        request,
        &base,
        None,
        saved.as_deref().map_err(String::as_str),
        once_by_player,
    )
}

/// [`xemu_still_decided_with`] on what is stored on this computer now.
#[cfg(not(test))]
pub(crate) fn xemu_still_decided(
    request: &archivefs_core::launch::XemuLaunchRequest,
    once_by_player: bool,
) -> Result<(), String> {
    let inputs = super::play_copy::XemuPlayInputs::load();
    let choices = crate::launch_readiness_page::launch_choice::LaunchChoiceState::load_default();
    let Some(base) = inputs.roots() else {
        return Err("EmuWiz could not work out where xemu keeps its settings".into());
    };
    xemu_still_decided_with(
        request,
        &base,
        inputs.remembered.as_deref(),
        choices.inputs().preferences,
        once_by_player,
    )
}

/// Other copies of xemu on this computer (Use ... instead). Reads the real
/// installations, so a test gets none.
fn xemu_other_copies() -> Vec<std::path::PathBuf> {
    #[cfg(not(test))]
    return crate::emulator_setup::chosen_copy::other_copies("xemu");
    #[cfg(test)]
    Vec::new()
}

/// What is wrong with the xemu chosen in Emulator Setup (a saved choice, or
/// else nothing here: the older program setting is judged by the card).
fn xemu_chosen_problem(
    older_setting: Option<&std::path::Path>,
) -> Option<archivefs_core::emulator_install_choice::ChosenCopyProblem> {
    if archivefs_core::emulator_install_choice::get("xemu").is_some()
        || archivefs_core::emulator_install_choice::choices_unreadable().is_some()
    {
        return archivefs_core::emulator_install_choice::chosen_copy_problem("xemu");
    }
    // The older program setting is a choice too.
    older_setting.map(archivefs_core::emulator_install_choice::program_problem)
}

/// What a worker works out about xemu for one Xbox game: the one decision,
/// the settings folders it allows and, for every other xemu that can be
/// chosen, what starting exactly it would need. Reads the disk; never on the
/// window.
pub(crate) fn xemu_look(
    roots: &archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
    choice_profile: Option<&str>,
    remembered: Option<&str>,
    older_setting: Option<&std::path::Path>,
) -> program_facts::XemuLook {
    fn inputs_of<'a>(
        choice_profile: Option<&'a str>,
        remembered: Option<&'a str>,
    ) -> archivefs_core::launch::XemuDecisionInputs<'a> {
        archivefs_core::launch::XemuDecisionInputs {
            choice_profile,
            remembered,
        }
    }
    let decision =
        archivefs_core::launch::decide_xemu(roots, inputs_of(choice_profile, remembered));
    // The decided xemu is carried into discovery as a one-time choice is, so
    // the installation choice cannot refuse a game's or the system's own.
    let decided = archivefs_core::launch::roots_for_decided(roots, &decision);
    let discovery = archivefs_core::patch_manager::discover_xemu_profiles(&decided);
    let (inputs, default_profile) =
        xemu_profile_inputs_for(&discovery, &decision, choice_profile.is_some());
    // Another xemu that could be chosen for this one game: what starting
    // exactly it needs (never automatic: the decision alone decides).
    let mut alternatives = Vec::new();
    {
        let decided_profile = match &decision {
            archivefs_core::launch::XemuDecision::Start { profile_id, .. } => Some(profile_id),
            _ => None,
        };
        for profile in discovery
            .profiles
            .iter()
            .filter(|profile| profile.eligible && Some(&profile.profile_id) != decided_profile)
        {
            let other = archivefs_core::launch::decide_xemu(
                roots,
                inputs_of(Some(&profile.profile_id), remembered),
            );
            if let archivefs_core::launch::XemuDecision::Start { profile_id: id, .. } = &other
                && *id == profile.profile_id
            {
                let other_roots = archivefs_core::launch::roots_for_decided(roots, &other);
                let other_discovery =
                    archivefs_core::patch_manager::discover_xemu_profiles(&other_roots);
                alternatives.push(program_facts::XemuAlternative {
                    profile_id: id.clone(),
                    discovery: other_discovery,
                    roots: other_roots,
                });
            }
        }
    }
    program_facts::XemuLook {
        decision,
        inputs,
        default_profile,
        roots: decided,
        discovery,
        alternatives,
        chosen_problem: xemu_chosen_problem(older_setting),
        other_copies: xemu_other_copies(),
    }
}

/// The settings folders Play may use, from the one decision (`decide_xemu`).
/// A decision that starts one xemu leaves every xemu that can start choosable
/// (for one game, say) and names that one as the default: only the decision
/// starts anything. A question or a refusal makes none eligible, unless the
/// player chose an xemu for this game or system (`own_choice`): then the ones
/// that can start stay choosable (Play once, another choice) while the card
/// is held (`hold_for_new_choice`).
fn xemu_profile_inputs_for(
    discovery: &archivefs_core::patch_manager::XemuProfileDiscovery,
    decision: &archivefs_core::launch::XemuDecision,
    own_choice: bool,
) -> (
    Vec<archivefs_core::launch::StandaloneProfileInput>,
    Option<String>,
) {
    let allowed = match decision {
        archivefs_core::launch::XemuDecision::Start { profile_id, .. } => Some(profile_id.clone()),
        _ => None,
    };
    let inputs = discovery
        .profiles
        .iter()
        .map(|profile| archivefs_core::launch::StandaloneProfileInput {
            adapter_id: "xemu",
            profile_id: profile.profile_id.clone(),
            profile_path: Some(profile.configuration_path.clone()),
            eligible: profile.eligible && (allowed.is_some() || own_choice),
            // xemu's command planner performs its own MCPX/BIOS/EEPROM/HDD
            // health validation during preflight.
            firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
        })
        .collect();
    (inputs, allowed)
}

/// The xemu program Play starts: the installation chosen in Emulator Setup
/// (none for a chosen Flatpak), else the program setting `setting` that was
/// set before choices were shared.
pub(crate) fn xemu_play_program(setting: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    use archivefs_core::emulator_install_choice::{Choice, get};
    match get("xemu") {
        Some(Choice::Path { path }) => Some(path),
        Some(Choice::Flatpak { .. }) => None,
        None => setting.map(std::path::Path::to_path_buf),
    }
}

/// Where Play looks for xemu. A program chosen in Emulator Setup is the only
/// executable considered, so a PATH or managed copy cannot make it ambiguous;
/// the finder itself keeps only the chosen copy (a chosen Flatpak keeps no
/// program). `setting` is the program setting, used only with no choice.
pub(crate) fn xemu_launch_roots(
    setting: Option<&std::path::Path>,
    managed: Vec<std::path::PathBuf>,
) -> Option<archivefs_core::patch_manager::XemuProfileDiscoveryRoots> {
    xemu_roots_for_program(xemu_play_program(setting).as_deref(), managed)
}

#[cfg(test)]
thread_local! {
    /// Tests only: the xemu roots the builder uses instead of the real home.
    pub(crate) static XEMU_TEST_ROOTS: std::cell::RefCell<
        Option<archivefs_core::patch_manager::XemuProfileDiscoveryRoots>,
    > = const { std::cell::RefCell::new(None) };
}

/// [`xemu_launch_roots`] for exactly `program`, whatever is chosen.
pub(crate) fn xemu_roots_for_program(
    program: Option<&std::path::Path>,
    managed: Vec<std::path::PathBuf>,
) -> Option<archivefs_core::patch_manager::XemuProfileDiscoveryRoots> {
    // Tests only: a home folder of the test's own instead of the real one
    // (no EmuWiz-managed copies of the machine are added either).
    #[cfg(test)]
    if let Some(roots) = XEMU_TEST_ROOTS.with(|cell| cell.borrow().clone()) {
        return Some(xemu_roots_on(roots, program, Vec::new()));
    }
    let roots =
        archivefs_core::patch_manager::XemuProfileDiscoveryRoots::from_environment().ok()?;
    Some(xemu_roots_on(roots, program, managed))
}

/// What the shared resolver lets Play use for DuckStation, as the window may
/// ask for it: held, never worked out here. `Err` says why nothing is known
/// yet ("checking", or the drive that holds a copy does not answer), and
/// nothing may start meanwhile. Tests work it out at once, on their own
/// thread, unless one asks for the held route ([`HOLD_DUCKSTATION`]).
pub(crate) fn held_duckstation_selection(
    stores: &'static program_facts::Stores,
    inputs: DuckStationResolutionInputs,
) -> Result<DuckStationLaunchSelection, crate::emulator_setup::chosen_copy::Wait> {
    held_duckstation_selection_with(stores, inputs, |inputs| select_for_launch(&inputs))
}

/// [`held_duckstation_selection`] with the look given (a stand-in for a drive
/// that does not answer, in a test).
pub(crate) fn held_duckstation_selection_with(
    stores: &'static program_facts::Stores,
    inputs: DuckStationResolutionInputs,
    look: impl FnOnce(DuckStationResolutionInputs) -> DuckStationLaunchSelection + Send + 'static,
) -> Result<DuckStationLaunchSelection, crate::emulator_setup::chosen_copy::Wait> {
    use crate::emulator_setup::chosen_copy::Wait;
    use crate::emulator_setup::program_facts::{FactKind, Facts, ProgramFacts, Subject};
    #[cfg(test)]
    if !HOLD_DUCKSTATION.get() {
        return Ok(look(inputs));
    }
    let folders = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{inputs:?}").hash(&mut hasher);
        hasher.finish()
    };
    let subject = Subject::now(FactKind::DuckStation, "DuckStation", "", folders, 0);
    match program_facts::facts(stores, &subject, move || {
        ProgramFacts::DuckStation(Box::new(program_facts::HeldSelection(look(inputs))))
    }) {
        Facts::Known(found) => match &*found {
            ProgramFacts::DuckStation(held) => Ok(held.0.clone()),
            _ => Err(Wait::BrokeOff),
        },
        Facts::Checking => Err(Wait::Checking),
        Facts::NotAnswering => Err(Wait::NotAnswering),
        Facts::BrokeOff => Err(Wait::BrokeOff),
    }
}

// A test that wants the held route (the answer comes from a thread of its
// own) sets this; every other test works the answer out at once.
#[cfg(test)]
thread_local! {
    pub(crate) static HOLD_DUCKSTATION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// [`xemu_roots_for_program`] on `roots` instead of the real home folder.
pub(crate) fn xemu_roots_on(
    mut roots: archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
    program: Option<&std::path::Path>,
    managed: Vec<std::path::PathBuf>,
) -> archivefs_core::patch_manager::XemuProfileDiscoveryRoots {
    if let Some(chosen) = program {
        // The finder searches nowhere else while a program is set; PATH and
        // the home folders stay in the roots so the xemus that could play
        // once are still found.
        roots.explicit_executables = vec![chosen.to_path_buf()];
    } else {
        // A copy EmuWiz downloaded is one candidate more, never the person's choice.
        roots.candidate_executables.extend(managed);
    }
    roots
}

/// Shown on a GameCube or Wii route while the disc's header has not been
/// read yet, or its storage is not answering.
const NKIT_NOT_CHECKED_YET: &str = "EmuWiz has not been able to check this disc's format yet. Launch is offered once its storage has answered.";

/// The file's own bytes could not be checked: nothing is started on that.
fn not_checked(why: &'static str) -> launch_readiness_page::LaunchReadinessInput {
    launch_readiness_page::LaunchReadinessInput::IdentityUnknown(
        launch_readiness_page::IdentityUnknownReason::FileNotChecked(why),
    )
}

impl ReadinessSources<'_> {
    pub(crate) fn build(
        &self,
        live: Option<&LoadedData>,
    ) -> launch_readiness_page::LaunchReadinessInput {
        use launch_readiness_page::LaunchReadinessInput;

        if let Some(path) = self.focused {
            crate::storage_gate::readiness_begins(path);
        }
        if !matches!(
            self.evidence,
            selected_evidence_page::SelectedEvidenceState::Ready { .. }
        ) {
            return LaunchReadinessInput::EvidenceNotLoaded;
        }
        let retroarch_scanned = matches!(
            self.readiness.retroarch_profiles,
            RetroArchProfilesState::Ready(_)
        );
        let empty_retroarch =
            archivefs_core::emulator_environment::retroarch::RetroArchEnvironmentReport {
                format_version: 2,
                profiles: Vec::new(),
                diagnostics: Vec::new(),
            };
        let retroarch_environment = match &self.readiness.retroarch_profiles {
            RetroArchProfilesState::Ready(discovery) => &discovery.environment,
            RetroArchProfilesState::NotScanned
            | RetroArchProfilesState::Scanning { .. }
            | RetroArchProfilesState::Error(_) => &empty_retroarch,
        };

        let focused = self.focused;
        // Everything below may ask what kind of file this is. While drawing
        // that comes from a background worker, and no plan exists before it.
        if let Some(path) = focused {
            match media_checks::facts(path) {
                Checked::Known(_) => {}
                Checked::Checking => return LaunchReadinessInput::EvidenceNotLoaded,
                Checked::Failed(why) => return not_checked(why),
            }
        }
        let selected_game_identity_report = focused.and_then(|focused| match &self.evidence {
            selected_evidence_page::SelectedEvidenceState::Ready { report, .. }
                if report.path == focused =>
            {
                Some(&report.game_identity_report)
            }
            _ => None,
        });
        // Keep older in-process test/compatibility fixtures usable when they
        // have not yet been given the new selected-evidence report. A real
        // selected game always takes the evidence-worker report above, so
        // opening Cheats & Mods is no longer required for launch planning.
        let game_identity_report = selected_game_identity_report
            .filter(|report| {
                !matches!(
                    archivefs_core::launch::canonical_identity_from_game_report(report).0,
                    archivefs_core::launch::CanonicalIdentityStatus::Unknown
                )
            })
            .or_else(|| {
                focused
                    .and_then(|focused| {
                        self.cheat_workflow
                            .as_ref()
                            .filter(|workflow| workflow.archive_path == focused)
                    })
                    .and_then(ready_game_identity)
            });

        // A saved report from a scan whose inspection did not finish may not
        // authorise a launch; independent evidence below still can.
        let evidence_freshness = focused
            .map_or(archivefs_core::launch::EvidenceFreshness::Current, |path| {
                (self.freshness_for)(path, live)
            });
        let (identity_status, verified_facts) = match game_identity_report {
            Some(report) => archivefs_core::launch::canonical_identity_for_saved_report(
                report,
                evidence_freshness,
            ),
            None => (
                archivefs_core::launch::CanonicalIdentityStatus::Unknown,
                Vec::new(),
            ),
        };
        // PCSX2's `Pcsx2LaunchRequest` needs a genuinely verified PS2
        // serial specifically - never `plan.game_key` alone, which for PS2
        // may instead be a verified executable CRC (see
        // `evidence_bridge::resolved_identity_for_platform`'s `Ps2Serial`/
        // `Pcsx2ExecutableCrc` handling) when no serial was verified.
        let verified_ps2_serial = verified_facts.iter().find_map(|fact| match fact {
            archivefs_core::launch::VerifiedIdentityFact::Ps2Serial(serial) => Some(serial.clone()),
            _ => None,
        });

        // Arcade directory archives are logical MAME sets, not ordinary
        // files, so their identity comes from the persisted, SHA-bound MAME
        // join. This is the narrow projection bridge that keeps raw members
        // (for example ru_04b.img) out of launch identity.
        let focused_record = live.and_then(|data| {
            focused.and_then(|path| {
                data.records
                    .iter()
                    .find(|record| record.mount_plan.archive.path == path)
            })
        });
        let mut identity_status = identity_status;
        if matches!(
            identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Unknown
        ) && let Some(path) = focused
            && let selected_evidence_page::SelectedEvidenceState::Ready { report, .. } =
                &self.evidence
            && let Some(identity) = crate::launch_readiness_page::desmume::selected_identity(
                path,
                report,
                evidence_freshness,
            )
        {
            identity_status = identity;
        }
        let mut mame_set_resolutions = Vec::new();
        // A ZIP arcade set the DAT engine audited as complete is played by
        // MAME in place from its ROM path.
        if let Some(focused) = focused
            && let Ok(database_path) = archivefs_core::default_database_path()
            && let Ok(database) = archivefs_core::Database::open_read_only(database_path)
            && let Ok(Some(resolution)) = database.mame_zip_set_resolution_for_archive_path(focused)
        {
            identity_status = archivefs_core::launch::CanonicalIdentityStatus::Resolved(
                archivefs_core::launch::ResolvedIdentity {
                    platform_id: "Arcade".to_string(),
                    game_key: resolution.identity.game_name.clone(),
                },
            );
            mame_set_resolutions.push(resolution);
        }
        if mame_set_resolutions.is_empty()
            && let Some(focused) = focused
            && let Ok(database_path) = archivefs_core::default_database_path()
            && let Ok(database) = archivefs_core::Database::open_read_only(database_path)
            && let Ok(Some(evidence)) = database.mame_arcade_join_for_archive_path(
                archivefs_core::dat::mame_arcade_join::MAME_0174_SHA256,
                focused,
            )
            && let Some(resolution) =
                archivefs_core::dat::mame_arcade_join::launch_resolution_for_join(
                    &evidence, focused,
                )
        {
            identity_status = archivefs_core::launch::CanonicalIdentityStatus::Resolved(
                archivefs_core::launch::ResolvedIdentity {
                    platform_id: "Arcade".to_string(),
                    game_key: resolution.identity.game_name.clone(),
                },
            );
            mame_set_resolutions.push(resolution);
        }
        // An extracted Arcade set folder is routed by the installed MAME's own
        // per-set data (driver status, ROM verify incl. extra read-only
        // rompaths), not by the old DAT join. No category is a gate.
        let mame_program = self
            .readiness
            .emulator_setup_overrides
            .program_in_force(crate::emulator_setup_overrides::OverridableEmulator::Mame);
        let mame_executable = mame_program.as_deref();
        // Only a catalogued Arcade set folder is ever handed to MAME here; any
        // other game (ScummVM, DOS, PS3 ...) never reaches the probe and its
        // identity is left exactly as the other routes resolved it.
        // ZIP sets of the Arcade system are judged by the installed MAME too:
        // the catalogue says which game a set is, not whether this MAME runs it.
        let is_arcade_set = |path: &Path| {
            is_arcade_set_path(path, self.is_arcade_set_directory, self.platform_hint)
        };
        let arcade_target = arcade_probe_target(focused, &is_arcade_set, mame_executable);
        let catalogue_state = mame_set_resolutions.first().map(|r| r.state.clone());
        // A file name is a hint: it never replaces what the catalogue verified.
        let renamed = arcade_target.and_then(|(path, _)| {
            crate::arcade_mame_probe::renamed_set(
                path,
                mame_set_resolutions
                    .first()
                    .map(|r| r.identity.game_name.as_str()),
            )
        });
        let arcade_target = arcade_target.filter(|_| renamed.is_none());
        // Selection moved on: stop foreground probes for any other folder.
        crate::arcade_mame_probe::cancel_foreground_except(arcade_target.map(|(path, _)| path));
        let mut arcade_probe = None;
        if let Some((path, executable)) = arcade_target {
            match crate::arcade_mame_probe::lookup(executable, path) {
                Some(crate::arcade_mame_probe::Lookup::Checking) => {
                    // Neither Ready nor Blocked: shown as "checking" and
                    // re-polled when the background probe wakes the UI.
                    return LaunchReadinessInput::EvidenceNotLoaded;
                }
                Some(crate::arcade_mame_probe::Lookup::Done(probe)) => arcade_probe = Some(probe),
                None => {}
            }
        }
        if let Some(probe) = &arcade_probe {
            identity_status = archivefs_core::launch::CanonicalIdentityStatus::Resolved(
                archivefs_core::launch::ResolvedIdentity {
                    platform_id: "Arcade".to_string(),
                    game_key: probe.set.clone(),
                },
            );
            // A check with no answer leaves the catalogue's own state as it is.
            if let Some(resolution) = &probe.resolution {
                mame_set_resolutions = vec![resolution.clone()];
            }
        }

        // A loose ADF has no header identity; its only launch identity is a
        // current DAT match that also proves a single-disk game.
        let amiga_adf = matches!(
            identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Unknown
        )
        .then(|| {
            focused.and_then(|path| {
                use crate::emulator_setup::amiga_adf;
                match focused_record {
                    Some(record) => amiga_adf::launch_inputs(
                        path,
                        record.mount_plan.archive.identity.platform.as_deref(),
                    ),
                    // Blue has no live record, only the library row's system.
                    // Where that gives FS-UAE nothing to start, "Try anyway"
                    // below stays as it is.
                    None => amiga_adf::launch_inputs(path, (self.platform_hint)(path).as_deref())
                        .filter(|inputs| {
                            !inputs.requests.is_empty()
                                || !amiga_adf::is_local_media(&inputs.identity)
                        }),
                }
            })
        })
        .flatten();
        if let Some(inputs) = &amiga_adf {
            identity_status = inputs.identity.clone();
        }

        // A Nintendo Switch game file cannot be read without the console's
        // keys, which EmuWiz never touches, so no route above can resolve it.
        // Ryujinx starts the file as it is; the snapshot carries the answer.
        if matches!(
            identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Unknown
        ) && let Some(path) = focused
            && crate::emulator_setup::ryujinx::applies(
                path,
                (self.platform_hint)(path).as_deref(),
                selected_game_identity_report.is_some_and(|r| {
                    r.platform == archivefs_core::game_identity::IdentityPlatform::Switch
                }),
            )
        {
            // It only words the note beside Play, so Play never waits for it.
            let verified = (self.verified_system)(path)
                == Checked::Known(Some(archivefs_core::launch::ryujinx::PLATFORM_ID));
            return LaunchReadinessInput::Switch(
                crate::emulator_setup::ryujinx::Controller::snapshot(
                    &self.readiness.ryujinx,
                    path.into(),
                    verified,
                ),
            );
        }

        // An Atari ST disk with an exact TOSEC match proving a single-medium
        // game takes the planner lane: the identity (AtariST + AtariStTitle)
        // comes only from that catalogue match, and Hatari is a planner
        // candidate whose Play request re-derives it at click time.
        let hatari_dat = matches!(
            identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Unknown
        )
        .then(|| {
            focused.and_then(|path| {
                crate::emulator_setup::hatari_dat::launch_inputs(
                    path,
                    focused_record.and_then(|r| r.mount_plan.archive.identity.platform.as_deref()),
                )
            })
        })
        .flatten();
        if let Some(inputs) = &hatari_dat {
            identity_status = inputs.identity.clone();
        }

        // An Amstrad CPC disk or tape with an exact TOSEC single-medium match
        // is a catalogue-verified game. Without one, nothing changes here and
        // RetroArch's cap32 route keeps its own labelled launch-only key.
        if matches!(
            identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Unknown
        ) && let Some(identity) = focused.and_then(|path| {
            crate::emulator_setup::amstrad_cpc::launch_identity(
                path,
                focused_record.and_then(|r| r.mount_plan.archive.identity.platform.as_deref()),
            )
        }) {
            identity_status = identity;
        }

        // Otherwise the local Atari ST media route (labelled unverified, its
        // own snapshot and typed request). Preserve stronger/conflicting
        // identities; the snapshot itself refuses when the catalogue holds
        // evidence about this disk that is not a verified game.
        if matches!(
            identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Unknown
        ) && let Some(path) = focused
            && (path
                .extension()
                .and_then(|x| x.to_str())
                // `.msa` keeps main's route (the unverified-media lane, where
                // RetroArch's hatari core may already play it): #753 review.
                .is_some_and(|x| matches!(x.to_ascii_lowercase().as_str(), "st" | "stx"))
                || selected_game_identity_report.is_some_and(|r| {
                    r.platform == archivefs_core::game_identity::IdentityPlatform::AtariST
                }))
        {
            return LaunchReadinessInput::AtariSt(
                crate::emulator_setup::hatari::Controller::snapshot(
                    &self.readiness.hatari,
                    crate::emulator_setup::hatari::Selection {
                        path: path.into(),
                        source_root: focused_record
                            .map(|r| r.mount_plan.archive.identity.source_root.clone())
                            .filter(|p| !p.as_os_str().is_empty())
                            .unwrap_or_else(|| path.parent().unwrap_or(path).into()),
                        platform: focused_record
                            .and_then(|r| r.mount_plan.archive.identity.platform.clone()),
                    },
                ),
            );
        }

        // A phone game or Palm program names its system in its own content,
        // which the snapshot reads again; a ZIP needs the recorded system.
        if let Some(path) = focused {
            let hint = (self.platform_hint)(path);
            let recorded = focused_record
                .and_then(|record| record.mount_plan.archive.identity.platform.as_deref())
                .or(hint.as_deref());
            if let Some(system) =
                archivefs_core::launch::pocket::PocketSystem::for_library_file(path, recorded)
            {
                return LaunchReadinessInput::Pocket(
                    crate::emulator_setup::pocket::Controller::snapshot(
                        &self.readiness.pocket,
                        system,
                        path.into(),
                    ),
                );
            }
        }

        let flycast_context = self.readiness.flycast_gdi.context(focused);
        let flycast_inputs = flycast_context
            .as_ref()
            .and_then(|c| c.inputs(&identity_status));
        if let Some((identity, _)) = &flycast_inputs {
            identity_status = identity.clone();
        }
        let vice_context = self.readiness.vice.context(focused);
        let vice_inputs = vice_context
            .as_ref()
            .and_then(|c| c.inputs(&identity_status));
        if let Some((identity, _)) = &vice_inputs {
            identity_status = identity.clone();
        }
        let azahar_context = self.readiness.azahar_homebrew.context(focused);
        // Never impose Nintendo 3DS on a file that other evidence places on
        // another platform.
        let azahar_inputs = azahar_context
            .as_ref()
            .filter(|_| {
                selected_game_identity_report.is_none_or(|r| {
                    matches!(
                        r.platform,
                        archivefs_core::game_identity::IdentityPlatform::ThreeDS
                            | archivefs_core::game_identity::IdentityPlatform::Other
                    )
                }) && crate::launch_readiness_page::azahar::platform_allows(
                    focused_record.and_then(|r| r.mount_plan.archive.identity.platform.as_deref()),
                )
            })
            .and_then(|c| c.inputs(&identity_status));
        if let Some((identity, _)) = &azahar_inputs {
            identity_status = identity.clone();
        }
        let vita3k_context = self.readiness.vita3k_library.context(focused);
        // Never impose PlayStation Vita on a file other evidence places elsewhere.
        let vita3k_inputs = vita3k_context
            .as_ref()
            .filter(|_| {
                selected_game_identity_report.is_none_or(|r| {
                    matches!(
                        r.platform,
                        archivefs_core::game_identity::IdentityPlatform::Other
                    )
                }) && crate::launch_readiness_page::vita3k::platform_allows(
                    focused_record.and_then(|r| r.mount_plan.archive.identity.platform.as_deref()),
                )
            })
            .and_then(|c| c.inputs(&identity_status));
        if let Some((identity, _)) = &vita3k_inputs {
            identity_status = identity.clone();
        }
        let xroar_context = self.readiness.xroar_cassette.context(focused);
        let xroar_inputs = xroar_context
            .as_ref()
            .and_then(|context| context.inputs(&identity_status));
        if let Some((identity, _)) = &xroar_inputs {
            identity_status = identity.clone();
        }
        let cemu_context = self.readiness.cemu.launch_context(focused);
        let cemu_inputs = cemu_context
            .as_ref()
            .filter(|_| {
                selected_game_identity_report.is_none_or(|r| {
                    matches!(
                        r.platform,
                        archivefs_core::game_identity::IdentityPlatform::WiiU
                            | archivefs_core::game_identity::IdentityPlatform::Other
                    )
                }) && focused_record.is_none_or(|r| {
                    r.mount_plan
                        .archive
                        .identity
                        .platform
                        .as_deref()
                        .is_none_or(|p| {
                            archivefs_core::canonical_platform_for_alias(p) == Some("WiiU")
                        })
                })
            })
            .and_then(|context| context.inputs(&identity_status));
        if let Some((identity, _)) = &cemu_inputs {
            identity_status = identity.clone();
        }

        // The snapshot adapter is shared with canonical preflight. It can
        // only mint authority from current DAT evidence and matching bytes.
        if matches!(
            identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Unknown
        ) && let Some(path) = focused
            && let Some(evidence) = crate::emulator_setup::zx_snapshot::readiness(path)
        {
            identity_status = evidence.identity();
        }
        // Owner-approved controlled path (ZX tapes 2026-11-07, every system
        // 2026-11-09, see `unverified_media`): a single-file game whose system
        // is established by its own media or the person's choice may launch
        // with a visible "game not identified" warning instead of requiring
        // DAT or header identity. A folder-only system must be confirmed
        // first, and content naming another system is refused.
        let mut identity_unverified = None;
        // Reported in place of the generic reason, after the disc-file and
        // DOS checks below have had their say.
        let mut lane_reason = None;
        let mut prepared_copy = None;
        if matches!(
            identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Unknown
        ) && !evidence_freshness.is_incomplete()
            && let Some(path) = focused
        {
            let catalogued = (self.platform_hint)(path);
            let hint = focused_record
                .and_then(|record| record.mount_plan.archive.identity.platform.clone())
                .or_else(|| catalogued.clone());
            // A disc the recovery engine prepared a verified copy of is
            // judged by that copy: its files are what would be started, so
            // the lane's format, content and system checks read them. The
            // copy confers no system or identity; a folder-only system still
            // needs the person's confirmation below.
            prepared_copy = crate::emulator_setup::prepared_media::for_game(path, hint.as_deref());
            // The reasons below depend on what the archive holds.
            if let Some(system) = hint
                .as_deref()
                .and_then(archivefs_core::canonical_platform_for_alias)
            {
                match media_checks::mounted(path, system) {
                    Checked::Known(_) => {}
                    Checked::Checking => return LaunchReadinessInput::EvidenceNotLoaded,
                    Checked::Failed(why) => return not_checked(why),
                }
            }
            // A format EmuWiz explicitly does not start from here (Amiga HDF
            // and IPF, unsupported archives, cartridge formats the system's
            // check does not read) stays unsupported: the unverified lane
            // never manufactures launch support (owner rule 7, 2026-11-09).
            let format_unsupported = prepared_copy.is_none()
                && matches!(
                    identity_unknown_reason(
                        focused,
                        selected_game_identity_report,
                        Some(hint.as_deref()),
                    ),
                    launch_readiness_page::IdentityUnknownReason::AmigaHardDisk
                        | launch_readiness_page::IdentityUnknownReason::AmigaIpf
                        | launch_readiness_page::IdentityUnknownReason::UnsupportedArchive
                        | launch_readiness_page::IdentityUnknownReason::UnsupportedFormat(_)
                );
            // No system recorded at all (owner decision 2026-11-10): the same
            // lane, with no recorded system to confirm - the person picks one
            // for a try or remembers it; nothing is saved as the system.
            let system_unknown = hint.is_none() && (self.system_unknown)(path);
            let lane_hint = hint.clone().or_else(|| system_unknown.then(String::new));
            if let Some(hint) = lane_hint.filter(|_| !format_unsupported) {
                // The recorded source only describes the catalogue's own value.
                let source = (catalogued.as_deref() == Some(hint.as_str()))
                    .then(|| (self.platform_source)(path))
                    .flatten();
                use crate::emulator_setup::unverified_media::{self, Outcome};
                // The try and the remembered choice belong to the library
                // file; for a prepared copy only its own system applies.
                let own_system = |system: Option<&'static str>| {
                    system.filter(|system| {
                        prepared_copy
                            .as_ref()
                            .is_none_or(|copy| copy.platform_id == *system)
                    })
                };
                // A verified match is about the library's own file, never
                // about a prepared copy of it.
                let verified_system = if prepared_copy.is_none() {
                    (self.verified_system)(path)
                } else {
                    Checked::Known(None)
                };
                let not_known = match verified_system {
                    Checked::Failed(why) => Some(why),
                    _ => None,
                };
                match crate::emulator_setup::unverified_media::resolve(
                    prepared_copy
                        .as_ref()
                        .map_or(path, |copy| copy.launch_path.as_path()),
                    &hint,
                    source.as_deref(),
                    selected_game_identity_report.map(|report| report.platform),
                    own_system((self.system_trial)(path)),
                    own_system((self.remembered_system)(path)),
                    crate::emulator_setup::unverified_media::Established {
                        verified_system,
                        member_shows_system: prepared_copy.is_none()
                            && archivefs_core::canonical_platform_for_alias(&hint).is_some_and(
                                |platform| {
                                    crate::emulator_setup::archive_member::shows_system(
                                        path, platform,
                                    )
                                },
                            ),
                    },
                ) {
                    Outcome::Allowed(resolved, basis) => {
                        identity_status =
                            archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved);
                        identity_unverified = Some(basis);
                    }
                    Outcome::NeedsConfirmation(platform) => {
                        use launch_readiness_page::IdentityUnknownReason as Reason;
                        // The same refusal, said as what happened: this is
                        // not the file that was verified any more.
                        let changed = prepared_copy.is_none()
                            && not_known.is_none()
                            && match (self.verified_then_changed)(path) {
                                Checked::Known(system) => system == Some(platform),
                                Checked::Checking => {
                                    crate::storage_gate::holds_play(path);
                                    return LaunchReadinessInput::EvidenceNotLoaded;
                                }
                                Checked::Failed(_) => false,
                            };
                        let name = archivefs_core::platform::display_name_for(platform);
                        // "Try anyway" is promised only where something
                        // installed can give it: the same list the Launch
                        // page offers from. Undecided until RetroArch's
                        // cores have been looked at.
                        let scanned = matches!(
                            self.readiness.retroarch_profiles,
                            RetroArchProfilesState::Ready(_)
                        );
                        // A prepared copy is tried as its own system only;
                        // that lane is unchanged here.
                        let tryable = changed
                            || !scanned
                            || prepared_copy.is_some()
                            || match unverified_media::checked_trial_systems(
                                path,
                                Some(platform),
                                &|system| {
                                    crate::emulator_setup::beebjit::has_route(path, system)
                                        || crate::emulator_setup::amiga_adf::has_route(path, system)
                                        || archivefs_core::launch::planning::retroarch_core_installed_for(
                                            system,
                                            retroarch_environment,
                                        )
                                },
                            ) {
                                Ok(systems) => !systems.is_empty(),
                                // This game has been waited for already: that
                                // is said now, and Try once is offered as soon
                                // as what could be tried is known.
                                Err(_) if not_known.is_some() => false,
                                Err(Outcome::NotChecked(why)) => return not_checked(why),
                                Err(_) => return LaunchReadinessInput::EvidenceNotLoaded,
                            };
                        lane_reason = Some(if changed {
                            Reason::ChangedSinceVerified(name)
                        } else if let Some(why) = not_known {
                            Reason::NotLookedAt {
                                system: name,
                                tryable,
                                by_match: why == crate::storage_gate::MATCH_NOT_CHECKED,
                            }
                        } else if tryable {
                            Reason::FolderOnly(name)
                        } else {
                            Reason::FolderOnlyNoRoute(name)
                        });
                    }
                    Outcome::Contradicted { recorded, content } => {
                        lane_reason = Some(
                            launch_readiness_page::IdentityUnknownReason::MediaConflict {
                                recorded: archivefs_core::platform::display_name_for(recorded),
                                content: archivefs_core::platform::display_name_for(content),
                            },
                        );
                    }
                    Outcome::Checking => return LaunchReadinessInput::EvidenceNotLoaded,
                    Outcome::AwaitingVerification => {
                        crate::storage_gate::holds_play(path);
                        return LaunchReadinessInput::EvidenceNotLoaded;
                    }
                    Outcome::NotChecked(why) => return not_checked(why),
                    Outcome::NotApplicable if system_unknown => {
                        let offered = match unverified_media::checked_trial_systems(
                            path,
                            None,
                            &|system| {
                                crate::emulator_setup::beebjit::has_route(path, system)
                                    || crate::emulator_setup::amiga_adf::has_route(path, system)
                                    || archivefs_core::launch::planning::retroarch_core_installed_for(
                                        system,
                                        retroarch_environment,
                                    )
                            },
                        ) {
                            Ok(systems) => !systems.is_empty(),
                            Err(Outcome::NotChecked(why)) => return not_checked(why),
                            Err(_) => return LaunchReadinessInput::EvidenceNotLoaded,
                        };
                        let pico = archivefs_core::launch::unverified_media::SEGA_PICO_PLATFORM;
                        if offered {
                            lane_reason =
                                Some(launch_readiness_page::IdentityUnknownReason::SystemUnknown);
                        } else if match media_checks::system(path, pico) {
                            Checked::Known(media) => media == MediaSystemEvidence::Agrees,
                            Checked::Checking => return LaunchReadinessInput::EvidenceNotLoaded,
                            Checked::Failed(why) => return not_checked(why),
                        } {
                            // The header names the Pico and rules out every
                            // other system: say so instead of a generic
                            // "choose a system" (owner ruling 2026-11-10).
                            lane_reason = Some(
                                launch_readiness_page::IdentityUnknownReason::NoLaunchRoute(pico),
                            );
                        }
                    }
                    Outcome::NotApplicable => {}
                }
            }
        }
        // Whatever route resolved it, a plain file whose own header names a
        // different system is refused (owner policy 2026-11-09), e.g. an NES
        // ROM renamed into the SNES collection.
        if let archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved) =
            &identity_status
            && let Some(path) = focused
            && matches!(media_checks::facts(path), Checked::Known(Some(facts)) if facts.is_file)
            && let Some(recorded) =
                archivefs_core::canonical_platform_for_alias(&resolved.platform_id)
        {
            match media_checks::system(path, recorded) {
                Checked::Known(MediaSystemEvidence::Contradicts(content)) => {
                    return LaunchReadinessInput::IdentityUnknown(
                        launch_readiness_page::IdentityUnknownReason::MediaConflict {
                            recorded: archivefs_core::platform::display_name_for(recorded),
                            content: archivefs_core::platform::display_name_for(content),
                        },
                    );
                }
                Checked::Known(_) => {}
                Checked::Checking => return LaunchReadinessInput::EvidenceNotLoaded,
                Checked::Failed(why) => return not_checked(why),
            }
        }
        // BBC Micro discs start in beebjit whenever the system is settled: a
        // canonical identity from the game's identity report, or the lane
        // above (a verified match, the person's choice, or a one-time try).
        // A folder name alone never reaches this (the Electron shares DFS).
        if let Some(path) = focused
            && let Some(basis) = bbc_route_basis(identity_unverified, &identity_status, path)
        {
            return LaunchReadinessInput::Bbc(
                crate::emulator_setup::beebjit::Controller::snapshot(
                    &self.readiness.beebjit,
                    path.into(),
                    basis,
                ),
            );
        }
        match identity_status {
            archivefs_core::launch::CanonicalIdentityStatus::Unknown => {
                // The worker's own report already says which track of a CUE
                // disc could not be resolved; carry it instead of hiding it.
                if let Some(detail) = selected_game_identity_report
                    .and_then(|report| disc_files_diagnostic(report, focused))
                {
                    return LaunchReadinessInput::DiscFilesUnresolved(detail);
                }
                return if !evidence_freshness.is_incomplete()
                    && focused.is_some_and(crate::emulator_setup::dosbox_folder::has_one)
                {
                    LaunchReadinessInput::DosBoxReview
                } else if evidence_freshness.is_incomplete() {
                    LaunchReadinessInput::InspectionIncomplete
                } else {
                    // Blue has no live record; the catalogue row's system is
                    // what the lane above used, so the reason uses it too.
                    let catalogued = focused.and_then(|p| (self.platform_hint)(p));
                    LaunchReadinessInput::IdentityUnknown(lane_reason.unwrap_or_else(|| {
                        identity_unknown_reason(
                            focused,
                            selected_game_identity_report,
                            focused_record
                                .map(|r| r.mount_plan.archive.identity.platform.as_deref())
                                .or_else(|| catalogued.as_deref().map(Some))
                                // Blue knows when the catalogue row has no
                                // system at all.
                                .or_else(|| {
                                    focused
                                        .is_some_and(|p| (self.system_unknown)(p))
                                        .then_some(None)
                                }),
                        )
                    }))
                };
            }
            archivefs_core::launch::CanonicalIdentityStatus::Conflicting => {
                return LaunchReadinessInput::IdentityConflicting;
            }
            archivefs_core::launch::CanonicalIdentityStatus::Resolved(_) => {}
        }

        // Archive safety: only the transient, selection-bound preparation
        // state may provide an inner member. The bridge still refuses it
        // unless the record is genuinely mounted.
        let loose = match focused {
            Some(path) if focused_record.is_none() && !(self.is_scummvm_folder)(path) => {
                match (self.loose_ref)(path) {
                    Checked::Known(content) => content,
                    Checked::Checking => return LaunchReadinessInput::EvidenceNotLoaded,
                    Checked::Failed(why) => return not_checked(why),
                }
            }
            _ => None,
        };
        let mut content = match focused_record {
            Some(record) => {
                let member = (self.member_path)(record);
                archivefs_core::launch::launch_content_ref_from_archive_record(
                    record,
                    member.as_deref(),
                )
            }
            // Live library data isn't loaded, so content cannot be honestly
            // classified either way - this reads exactly like an
            // unresolved bridge result, never a fabricated "found" or a
            // misleading reuse of the evidence-not-loaded message (evidence
            // genuinely was loaded; only the live library data was not).
            // A ScummVM game folder is catalogued by the scan's detector and
            // has no live archive record: its own path is the runnable
            // content, exactly as for any other loose, directly launched item.
            None if focused.is_some_and(|path| (self.is_scummvm_folder)(path)) => {
                archivefs_core::launch::LaunchContentRef {
                    kind: None,
                    container: Some(archivefs_core::launch::LaunchContainerKind::PlainFile),
                    resolved_path: focused.map(Path::to_path_buf),
                    requires_mount: false,
                    provenance: "extracted ScummVM game folder from the persisted catalogue"
                        .to_string(),
                }
            }
            // Blue does not load live library data. The page's persisted
            // row for this exact path is plain loose content, which core's
            // bridge would resolve to its own path; a vanished or replaced
            // file is still refused by launch preflight.
            None if let Some(content) = loose => content,
            None => archivefs_core::launch::LaunchContentRef {
                kind: None,
                container: None,
                resolved_path: None,
                requires_mount: false,
                provenance: "live library data is not loaded; content readiness cannot be \
                             checked"
                    .to_string(),
            },
        };
        if !mame_set_resolutions.is_empty() {
            apply_mame_set_content(&mut content, focused);
        }

        // A ZIP holding exactly one verified cartridge ROM is launchable
        // through RetroArch by extracting that member at Play time. Blue
        // loads no live record, so its content is unresolved rather than
        // "requires mount"; the report for this exact path (complete, exactly
        // one verified ROM) is what authorises the substitution either way.
        // Before 2026-11-09 every zipped cartridge in Blue stopped at "No
        // runnable game file has been resolved".
        if let Some(copy) = prepared_copy
            .as_ref()
            .filter(|_| identity_unverified.is_some())
        {
            // Planned as the direct file it is. Launch preflight re-checks the
            // copy against its receipt and re-derives the same unverified key
            // from the cue sheet before anything is started.
            content = archivefs_core::launch::LaunchContentRef {
                kind: Some(archivefs_core::launch::LaunchContentKind::OpticalDisc),
                container: Some(archivefs_core::launch::LaunchContainerKind::PlainFile),
                resolved_path: Some(copy.launch_path.clone()),
                requires_mount: false,
                provenance: crate::emulator_setup::prepared_media::PREPARED_COPY_PROVENANCE
                    .to_string(),
            };
        } else if (content.requires_mount || content.resolved_path.is_none())
            && let Some(zipped) = selected_game_identity_report
                .filter(|report| focused.is_some_and(|path| report.archive_path == path))
                .and_then(archivefs_core::launch::launch_content_ref_for_zipped_cartridge)
        {
            content = zipped;
        } else if (content.requires_mount || content.resolved_path.is_none())
            && identity_unverified.is_some()
            && let archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved) =
                &identity_status
            && let Some(path) = focused
            && media_checks::cartridge_may_fit(path, &resolved.platform_id) == Checked::Known(true)
        {
            // The same extraction for a zipped cartridge the unverified lane
            // resolved (a try, a remembered or a saved choice): staging still
            // demands one complete member this system's check accepts, and
            // the extracted file passes the click-time header re-check.
            content = archivefs_core::launch::LaunchContentRef {
                kind: Some(archivefs_core::launch::LaunchContentKind::Cartridge),
                container: Some(archivefs_core::launch::LaunchContainerKind::PlainFile),
                resolved_path: Some(path.to_path_buf()),
                requires_mount: false,
                provenance: archivefs_core::launch::ZIPPED_CARTRIDGE_PROVENANCE.to_string(),
            };
        } else if (content.requires_mount || content.resolved_path.is_none())
            && identity_unverified.is_some()
            && let archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved) =
                &identity_status
            && let Some(path) = focused
            && media_checks::mounted(path, &resolved.platform_id) == Checked::Known(Some(true))
        {
            // Not extracted at all: Play mounts the archive read-only for as
            // long as the emulator runs, with the same click-time checks.
            content = archivefs_core::launch::launch_content_ref_for_mounted_archive(path);
        }

        // MAME opens the ZIP of one of its own machines itself; that it holds
        // one game for that machine is part of the key the lane resolved.
        if (content.requires_mount || content.resolved_path.is_none())
            && identity_unverified.is_some()
            && let archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved) =
                &identity_status
            && archivefs_core::launch::mame_software::machine_for_platform(&resolved.platform_id)
                .is_some()
            && let Some(path) = focused
            && path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
        {
            content = archivefs_core::launch::LaunchContentRef {
                kind: None,
                container: Some(archivefs_core::launch::LaunchContainerKind::PlainFile),
                resolved_path: Some(path.to_path_buf()),
                requires_mount: false,
                provenance: "zipped game: MAME opens the ZIP itself".to_string(),
            };
        }

        // Whether an archive's game can be staged or mounted decides what
        // would be started; until that is known there is no plan to show.
        if (content.requires_mount || content.resolved_path.is_none())
            && identity_unverified.is_some()
            && let archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved) =
                &identity_status
            && let Some(path) = focused
        {
            for asked in [
                media_checks::cartridge(path, &resolved.platform_id),
                media_checks::mounted(path, &resolved.platform_id),
            ] {
                match asked {
                    Checked::Known(_) => {}
                    Checked::Checking => return LaunchReadinessInput::EvidenceNotLoaded,
                    Checked::Failed(why) => return not_checked(why),
                }
            }
        }

        if let Some((_, selected_content)) = flycast_inputs {
            content = selected_content;
        }
        if let Some((_, selected_content)) = cemu_inputs {
            content = selected_content;
        }
        if let Some((_, selected_content)) = vice_inputs {
            content = selected_content;
        }
        if let Some((_, selected_content)) = xroar_inputs {
            content = selected_content;
        }
        if let Some((_, selected_content)) = azahar_inputs {
            content = selected_content;
        }
        if let Some((_, selected_content)) = vita3k_inputs.as_ref() {
            content = selected_content.clone();
        }

        // WHDLoad is an additive, content-bound launch seam.  The package
        // and slave are accepted only after the existing bounded LHA
        // inspector found exactly one valid slave; ADF/HDF and arbitrary
        // paths never enter this branch. The package is the selected game's
        // own path: Blue loads no live record of it.
        let mut amiga_whdload_profiles = Vec::new();
        let mut amiga_whdload_requests = Vec::new();
        let mut verified_whdload_content = None;
        if let Some(package) = focused
            && let archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved) =
                &identity_status
            && resolved.platform_id == "Amiga"
        {
            // Until the package has answered there is no plan, so "no
            // emulator" is never said of a game nobody has looked at.
            let found = match media_checks::whdload(package) {
                Checked::Known(found) => found,
                Checked::Checking => return LaunchReadinessInput::EvidenceNotLoaded,
                Checked::Failed(why) => return not_checked(why),
            };
            if let Some(candidate) = found {
                let mut artifact = candidate.artifact.clone();
                artifact.path = package.to_path_buf();
                let selected_name = Path::new(&candidate.member_path)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned);
                if let Some(selected_name) = selected_name {
                    artifact.name = selected_name.clone();
                    let target = archivefs_core::launch::VerifiedWHDLoadTarget {
                        package_path: package.to_path_buf(),
                        format: archivefs_core::launch::WhdloadPackageFormat::Lha,
                    };
                    let selected_slave = archivefs_core::launch::SelectedWHDLoadSlave {
                        sha256: artifact.hashes.sha256.clone(),
                        artifact_path: package.to_path_buf(),
                        name: selected_name.clone(),
                        parsed: artifact.parsed.clone(),
                    };
                    verified_whdload_content =
                        Some(archivefs_core::launch::VerifiedWHDLoadContent {
                            target: target.clone(),
                            selected_slave: selected_slave.clone(),
                        });
                    let setups = match launch_readiness_page::amiga_boot::setups(
                        &resolved.game_key,
                        &artifact,
                    ) {
                        Checked::Known(setups) => setups,
                        Checked::Checking => return LaunchReadinessInput::EvidenceNotLoaded,
                        Checked::Failed(why) => return not_checked(why),
                    };
                    for profile in setups {
                        let emulator = profile.emulator;
                        let mut request = archivefs_core::launch::WHDLoadLaunchInput {
                            #[cfg(target_os = "linux")]
                            boot: Err(
                                "No authorized WHDLoad boot template has been inspected.".into()
                            ),
                            identity: identity_status.clone(),
                            target: Some(target.clone()),
                            slave: Some(selected_slave.clone()),
                            profile: profile.clone(),
                        };
                        #[cfg(target_os = "linux")]
                        if emulator == archivefs_core::patch_manager::AmigaEmulatorKind::FsUae {
                            request.boot = launch_readiness_page::amiga_boot::boot_set(&request);
                        }
                        let adapter_id = match emulator {
                            archivefs_core::patch_manager::AmigaEmulatorKind::Amiberry => {
                                "amiberry"
                            }
                            archivefs_core::patch_manager::AmigaEmulatorKind::FsUae => "fsuae",
                        };
                        amiga_whdload_profiles.push(
                            archivefs_core::launch::StandaloneProfileInput {
                                adapter_id,
                                profile_id: profile.profile_id.clone(),
                                profile_path: profile.configuration.clone(),
                                eligible: profile.eligible
                                    && !launch_readiness_page::amiga_boot::chosen_program_is_out(
                                        &profile,
                                    ),
                                firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                            },
                        );
                        amiga_whdload_requests.push((
                            adapter_id.to_string(),
                            profile.profile_id.clone(),
                            request,
                        ));
                    }
                }
            }
        }
        #[cfg(target_os = "linux")]
        #[allow(unused_mut)]
        let mut amiberry_adf_requests = amiga_adf
            .as_ref()
            .map(|inputs| inputs.amiberry.clone())
            .unwrap_or_default();
        #[cfg(target_os = "linux")]
        #[allow(unused_mut)]
        let mut amiberry_refusals = amiga_adf
            .as_ref()
            .map(|inputs| inputs.amiberry_refusals.clone())
            .unwrap_or_default();
        let (mut amiga_adf_profiles, amiga_adf_requests, mut amiga_adf_scanned) = match amiga_adf {
            Some(inputs) => (inputs.profiles, inputs.requests, true),
            None => (Vec::new(), Vec::new(), false),
        };
        // A zipped Amiga IPF disk set the unverified lane settled as Amiga
        // under its own content key: FS-UAE is offered beside RetroArch PUAE
        // as a per-game alternative (owner decision 2026-12-02).
        let amiga_ipf_zip_requests = match (&identity_status, focused) {
            (archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved), Some(path))
                if identity_unverified.is_some() && resolved.platform_id == "Amiga" =>
            {
                crate::emulator_setup::amiga_adf::ipf_zip_inputs(path, &resolved.game_key)
            }
            _ => None,
        }
        .map(|inputs| {
            amiga_adf_profiles.extend(inputs.profiles);
            amiga_adf_scanned = true;
            inputs.requests
        })
        .unwrap_or_default();
        // "Try anyway" on an unidentified ADF the unverified lane settled as
        // Amiga (the person confirmed the system): native Amiberry beside
        // RetroArch PUAE, bound to the file's own content key and re-derived
        // at the click; it carries the "game not identified" warning and
        // records nothing (owner batch #753).
        #[cfg(target_os = "linux")]
        let amiberry_trial_routes: Vec<(String, String)> = match (&identity_status, focused) {
            (archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved), Some(path))
                if identity_unverified.is_some() && resolved.platform_id == "Amiga" =>
            {
                crate::emulator_setup::amiga_adf::unverified_amiberry_inputs(
                    path,
                    &resolved.game_key,
                )
            }
            _ => None,
        }
        .map(|(profiles, requests, refusals)| {
            amiberry_refusals.extend(refusals);
            amiga_adf_profiles.extend(profiles);
            amiga_adf_scanned = true;
            let routes = requests
                .iter()
                .map(|(adapter, profile, _)| (adapter.clone(), profile.clone()))
                .collect();
            amiberry_adf_requests.extend(requests);
            routes
        })
        .unwrap_or_default();
        #[cfg(not(target_os = "linux"))]
        let amiberry_trial_routes: Vec<(String, String)> = Vec::new();
        #[cfg(target_os = "linux")]
        let has_amiberry_adf = !amiberry_adf_requests.is_empty();
        #[cfg(not(target_os = "linux"))]
        let has_amiberry_adf = false;
        let amiga_whdload_context = (!amiga_whdload_requests.is_empty()
            || !amiga_adf_requests.is_empty()
            || !amiga_ipf_zip_requests.is_empty()
            || has_amiberry_adf)
            .then_some(launch_readiness_page::AmigaWHDLoadLaunchContext {
                requests: amiga_whdload_requests,
                adf: amiga_adf_requests,
                ipf_zip: amiga_ipf_zip_requests,
                #[cfg(target_os = "linux")]
                amiberry_adf: amiberry_adf_requests,
            });
        if let Some(binding) = verified_whdload_content {
            content.kind = Some(archivefs_core::launch::LaunchContentKind::Whdload(binding));
        }

        // Real, already-discovered Dolphin profiles only - never a
        // fabricated `StandaloneProfileInput`. `DolphinLocalProfilesState`
        // starting `NotScanned`/`Scanning`/`Error` simply contributes no
        // Dolphin candidate yet (the same honest, fail-closed shape as an
        // empty slice), rather than blocking the whole panel the way a
        // missing RetroArch scan does - Dolphin readiness is additive here.
        let dolphin_context = match &self.readiness.dolphin_local_profiles {
            DolphinLocalProfilesState::Ready(ready) => {
                Some(launch_readiness_page::DolphinLaunchContext {
                    discovery: ready.discovery.clone(),
                    roots: ready.roots.clone(),
                })
            }
            DolphinLocalProfilesState::NotScanned
            | DolphinLocalProfilesState::Scanning { .. }
            | DolphinLocalProfilesState::Error(_) => None,
        };
        // A Dolphin profile is a launch option only when a launch binding can
        // be proven for it now; otherwise it is blocked with that reason and
        // never ties with an option that can actually start.
        let dolphin_launch_profiles = dolphin_context.as_ref().map(|context| {
            archivefs_core::launch::dolphin_binding_readiness::dolphin_launch_profiles(
                &context.discovery,
                &context.roots,
            )
        });
        let dolphin_standalone_profiles: Vec<archivefs_core::launch::StandaloneProfileInput> =
            dolphin_launch_profiles
                .as_ref()
                .map(|profiles| profiles.inputs.clone())
                .unwrap_or_default();

        // Real, already-discovered PCSX2 profiles and already-resolved PS2
        // firmware evidence only - never fabricated. Both
        // `Pcsx2LaunchProfilesState` and `Pcsx2FirmwareEvidenceState`
        // starting anything other than `Ready` simply contribute no PCSX2
        // candidate yet, the same additive-not-blocking shape as `dolphin`
        // above - a missing/incomplete DAT scan never widens readiness, it
        // only means no PCSX2 candidate is offered until it completes.
        let pcsx2_firmware_evidence: &[archivefs_core::dat::firmware_evidence::FirmwareIdentityRecord] =
            match &self.readiness.pcsx2_firmware_evidence {
                Pcsx2FirmwareEvidenceState::Ready(evidence) => evidence,
                Pcsx2FirmwareEvidenceState::NotLoaded
                | Pcsx2FirmwareEvidenceState::Loading { .. }
                | Pcsx2FirmwareEvidenceState::Error(_) => &[],
            };
        let mut pcsx2_context = match &self.readiness.pcsx2_launch_profiles {
            Pcsx2LaunchProfilesState::Ready(ready) => {
                Some(launch_readiness_page::Pcsx2LaunchContext {
                    discovery: ready.discovery.clone(),
                    roots: ready.roots.clone(),
                    firmware_evidence: pcsx2_firmware_evidence.to_vec(),
                    verified_ps2_serial: verified_ps2_serial.clone(),
                    choice_notes: Default::default(),
                })
            }
            Pcsx2LaunchProfilesState::NotScanned
            | Pcsx2LaunchProfilesState::Scanning { .. }
            | Pcsx2LaunchProfilesState::Error(_) => None,
        };
        // A profile's BIOS readiness never depends on the currently
        // selected game - `resolve_pcsx2_bios`/`inspect_pcsx2_bios` only
        // ever read the profile's own global config and `bios/` directory
        // - so an all-`None` `Pcsx2GameRequest` here is a genuine,
        // honest inspection, not a placeholder.
        // Per profile: the words for "PCSX2 will choose a BIOS itself", put on
        // the card's note below.
        let mut pcsx2_choice_words: std::collections::HashMap<String, (String, String)> =
            std::collections::HashMap::new();
        // Reached only once the game's system is resolved (an unknown one
        // returned above). Whether it is PS2 is read from what the card goes
        // by: the resolved identity, the report's platform, or the system
        // the folder or catalogue says.
        let is_ps2_game = is_ps2_game(
            &identity_status,
            selected_game_identity_report.map(|report| report.platform),
            focused
                .and_then(|path| (self.platform_hint)(path))
                .as_deref(),
            focused_record.and_then(|r| r.mount_plan.archive.identity.platform.as_deref()),
        );
        let pcsx2_standalone_profiles: Vec<archivefs_core::launch::StandaloneProfileInput> =
            pcsx2_context
                .as_ref()
                .map(|context| {
                    let watched_profiles = context.discovery.profiles.clone();
                    // PCSX2's BIOS folder is looked at only for a PS2 game: a game
                    // of another system never makes this page touch it.
                    let verifications = if is_ps2_game {
                        self.readiness.pcsx2_bios_cache.answers(
                            self.firmware_use,
                            &(&context.discovery.profiles, &context.firmware_evidence),
                            std::time::Instant::now(),
                            move |index| {
                                archivefs_core::patch_manager::pcsx2_profile_bios_inputs(
                                    &watched_profiles[index],
                                )
                            },
                            || {
                                let profiles = context.discovery.profiles.clone();
                                let evidence = context.firmware_evidence.clone();
                                move |index: usize| {
                                    archivefs_core::patch_manager::pcsx2_profile_bios_answer(
                                        &profiles[index],
                                        &evidence,
                                    )
                                }
                            },
                        )
                    } else {
                        Vec::new()
                    };
                    context
                        .discovery
                        .profiles
                        .iter()
                        .enumerate()
                        .map(|(index, profile)| {
                            // Not answered yet: the BIOS is being checked on
                            // another thread. Unknown, never a refusal.
                            let answer = verifications.get(index);
                            let verification = answer.map(|answer| answer.state);
                            if let Some(words) = answer.and_then(|answer| answer.words.clone()) {
                                pcsx2_choice_words.insert(profile.profile_id.clone(), words);
                            }
                            archivefs_core::launch::StandaloneProfileInput {
                                adapter_id: "pcsx2",
                                profile_id: profile.profile_id.clone(),
                                profile_path: Some(profile.configuration_path.clone()),
                                // Offered only when Play can bind a program to
                                // it: a settings folder whose program is not
                                // the chosen installation is never offered.
                                eligible: archivefs_core::patch_manager::resolve_pcsx2_native_launch_binding(
                                    profile,
                                    &context.roots,
                                )
                                .is_ok(),
                                firmware: verification.map_or(
                                    archivefs_core::launch::FirmwareReadiness::Unknown,
                                    archivefs_core::launch::pcsx2_firmware_readiness,
                                ),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();

        if let Some(context) = pcsx2_context.as_mut() {
            context.choice_notes = pcsx2_choice_words;
        }

        // Flycast is additive to the existing readiness view. Its adapter
        // already owns configuration, executable and firmware inspection;
        // this page only projects those read-only results into the shared
        // launch planner. A binding is resolved here solely so a missing,
        // unsafe or ambiguous executable is shown as blocked rather than
        // advertised as launch-ready. Core preflight repeats the same check.
        // Only the profile's Dreamcast BIOS state is used here; it never
        // depends on the game, so it is kept like the PCSX2 answers (see
        // `firmware_answers`) instead of a full game inspection on every build.
        let flycast_standalone_profiles: Vec<archivefs_core::launch::StandaloneProfileInput> =
            match &self.readiness.flycast_profiles {
                FlycastProfilesState::Ready(ready) => {
                    let profiles = &ready.discovery.profiles;
                    let watched_profiles = profiles.clone();
                    let bios = self.readiness.flycast_bios_cache.answers(
                        self.firmware_use,
                        profiles,
                        std::time::Instant::now(),
                        move |index| {
                            archivefs_core::patch_manager::flycast_profile_dreamcast_bios_inputs(
                                &watched_profiles[index],
                            )
                        },
                        || {
                            let profiles = profiles.clone();
                            move |index: usize| {
                                archivefs_core::patch_manager::flycast_profile_dreamcast_bios(
                                    &profiles[index],
                                )
                            }
                        },
                    );
                    profiles
                        .iter()
                        .enumerate()
                        .map(|(index, profile)| {
                            let dreamcast_bios = bios.get(index).cloned();
                            archivefs_core::launch::StandaloneProfileInput {
                                adapter_id: "flycast",
                                profile_id: profile.profile_id.clone(),
                                profile_path: Some(profile.configuration_path.clone()),
                                eligible: profile.eligible
                                    && archivefs_core::patch_manager::resolve_flycast_native_launch_binding(
                                        profile,
                                    )
                                    .is_ok(),
                                firmware: dreamcast_bios.map_or(
                                    archivefs_core::launch::FirmwareReadiness::Unknown,
                                    archivefs_core::launch::flycast_firmware_readiness,
                                ),
                            }
                        })
                        .collect()
                }
                FlycastProfilesState::NotScanned
                | FlycastProfilesState::Scanning { .. }
                | FlycastProfilesState::Error(_) => Vec::new(),
            };

        let mut standalone_profiles: Vec<archivefs_core::launch::StandaloneProfileInput> =
            dolphin_standalone_profiles
                .into_iter()
                .chain(pcsx2_standalone_profiles)
                .chain(flycast_standalone_profiles)
                .chain(amiga_whdload_profiles)
                .chain(amiga_adf_profiles)
                .chain(hatari_dat.iter().flat_map(|inputs| inputs.profiles.clone()))
                .collect();

        if let Some(context) = &vice_context {
            standalone_profiles.extend(context.profiles());
        }

        // Read-only openMSX discovery contributes only real executable
        // bindings. Core's launch planner selects the explicit C-BIOS machine
        // and refuses unsupported MSX media and identity.
        let openmsx_roots =
            archivefs_core::patch_manager::OpenMsxProfileDiscoveryRoots::from_environment();
        let openmsx_discovery =
            archivefs_core::patch_manager::discover_openmsx_profiles(&openmsx_roots);
        standalone_profiles.extend(openmsx_discovery.profiles.iter().map(|profile| {
            archivefs_core::launch::StandaloneProfileInput {
                adapter_id: "openmsx",
                profile_id: profile.profile_id.clone(),
                profile_path: Some(profile.executable.path.clone()),
                eligible: profile.eligible,
                firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
            }
        }));

        // MAME has no profile directory; its lifecycle binding is the exact
        // executable selected through Emulator Setup, while its game
        // eligibility comes only from the persisted MAME join above.
        if let Some(executable) = self
            .readiness
            .emulator_setup_overrides
            .program_in_force(crate::emulator_setup_overrides::OverridableEmulator::Mame)
            .as_deref()
            // A set MAME gave no answer for (took too long, could not start)
            // keeps its MAME candidate: the verdict then marks it with the
            // real reason, and a remembered choice of MAME is not dropped for
            // another emulator.
            && (!mame_set_resolutions.is_empty() || arcade_probe.is_some())
        {
            standalone_profiles.push(archivefs_core::launch::StandaloneProfileInput {
                adapter_id: "mame",
                profile_id: format!("mame:{}", executable.display()),
                profile_path: Some(executable.to_path_buf()),
                eligible: true,
                firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
            });
        }

        // Acorn Archimedes, Acorn Electron and Casio Loopy play through MAME's
        // machines. The route exists once MAME is found; Play stays blocked
        // (naming the missing ROM zip) until the system's zip is in a ROM
        // folder. The check is the cached background one, never a scan here.
        if let archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved) =
            &identity_status
            && let Some(answer) = crate::gui_v2::mame_software_setup::setup(&resolved.platform_id)
            && let Some(executable) = crate::gui_v2::one_per_game::mame_program()
        {
            use archivefs_core::launch::mame_software::SoftwareSetup;
            let firmware = match answer {
                Some(SoftwareSetup::Ready) => {
                    archivefs_core::launch::FirmwareReadiness::NotRequired
                }
                Some(SoftwareSetup::BiosMissing(_)) => {
                    archivefs_core::launch::FirmwareReadiness::Missing
                }
                // Still checking, or MAME missing: no route yet.
                _ => archivefs_core::launch::FirmwareReadiness::Unknown,
            };
            if matches!(
                answer,
                Some(SoftwareSetup::Ready | SoftwareSetup::BiosMissing(_))
            ) {
                standalone_profiles.push(archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "mame_software",
                    profile_id: format!("mame_software:{}", executable.display()),
                    profile_path: Some(executable),
                    eligible: true,
                    firmware,
                });
            }
        }

        // Fuse is a narrow, read-only ZX Spectrum adapter.  Discovery is
        // additive: no executable means no Fuse candidate, and the generic
        // planner still requires an independently resolved ZX Spectrum
        // identity plus a supported direct content path.
        let fuse_roots =
            archivefs_core::patch_manager::FuseProfileDiscoveryRoots::from_environment();
        let fuse_discovery = archivefs_core::patch_manager::discover_fuse_profiles(&fuse_roots);
        standalone_profiles.extend(fuse_discovery.profiles.iter().map(|profile| {
            archivefs_core::launch::StandaloneProfileInput {
                adapter_id: "fuse",
                profile_id: profile.profile_id.clone(),
                profile_path: Some(profile.executable.clone()),
                eligible: profile.eligible,
                firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
            }
        }));

        // Tsugaru is an additive FM Towns candidate.  Its discovery remains
        // read-only and only becomes launchable when an explicit ROM
        // directory is configured; the shared planner still requires a
        // separately resolved FM Towns identity.
        let tsugaru_roots =
            archivefs_core::patch_manager::TsugaruProfileDiscoveryRoots::from_environment();
        let tsugaru_discovery =
            archivefs_core::patch_manager::discover_tsugaru_profiles(&tsugaru_roots);
        standalone_profiles.extend(tsugaru_discovery.profiles.iter().map(|profile| {
            archivefs_core::launch::StandaloneProfileInput {
                adapter_id: "tsugaru",
                profile_id: profile.profile_id.clone(),
                profile_path: Some(profile.executable.path.clone()),
                eligible: profile.eligible,
                firmware: match profile.firmware {
                    archivefs_core::patch_manager::TsugaruFirmwareState::Verified => {
                        archivefs_core::launch::FirmwareReadiness::Verified
                    }
                    archivefs_core::patch_manager::TsugaruFirmwareState::PresentUnverified => {
                        archivefs_core::launch::FirmwareReadiness::PresentUnverified
                    }
                    archivefs_core::patch_manager::TsugaruFirmwareState::Missing => {
                        archivefs_core::launch::FirmwareReadiness::Missing
                    }
                    archivefs_core::patch_manager::TsugaruFirmwareState::Unknown => {
                        archivefs_core::launch::FirmwareReadiness::Unknown
                    }
                },
            }
        }));

        let xroar_roots =
            archivefs_core::patch_manager::XRoarProfileDiscoveryRoots::from_environment();
        let xroar_discovery = archivefs_core::patch_manager::discover_xroar_profiles(&xroar_roots);
        standalone_profiles.extend(
            xroar_discovery
                .profiles
                .iter()
                .filter(|profile| {
                    xroar_context
                        .as_ref()
                        .and_then(|context| context.result.as_ref().ok())
                        .is_some_and(|evidence| evidence.supports_machine(profile.machine))
                })
                .map(|profile| archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "xroar",
                    profile_id: profile.profile_id.clone(),
                    profile_path: Some(profile.executable.path.clone()),
                    eligible: profile.eligible,
                    firmware: match profile.firmware {
                        archivefs_core::patch_manager::XRoarFirmwareState::Verified => {
                            archivefs_core::launch::FirmwareReadiness::Verified
                        }
                        archivefs_core::patch_manager::XRoarFirmwareState::PresentUnverified => {
                            archivefs_core::launch::FirmwareReadiness::PresentUnverified
                        }
                        archivefs_core::patch_manager::XRoarFirmwareState::Missing => {
                            archivefs_core::launch::FirmwareReadiness::Missing
                        }
                        archivefs_core::patch_manager::XRoarFirmwareState::Unknown => {
                            archivefs_core::launch::FirmwareReadiness::Unknown
                        }
                    },
                }),
        );

        // The remaining native adapters are additive inputs to the same
        // shared planner. Discovery and inspection are kept read-only and
        // bounded by their existing adapters; this block does not rebuild a
        // command, infer identity, or turn an executable's presence into a
        // Ready result. A later launch click still invokes that adapter's
        // own preflight and execution path.
        // Already-validated EmuWiz-managed AppImages (if any) - caller-
        // confirmed explicit executables fed into the *existing* per-adapter
        // discovery. The `install.json`-backed managed slice is swept once
        // here (bounded, read-only, no shell) and each adapter's executable
        // is projected from it by exact catalogue display name. Empty on any
        // machine without a managed install, so launch readiness there is
        // byte-for-byte unchanged. This adds no app-level state - it is
        // derived here, exactly like every other discovery call in this
        // function.
        let managed_appimage_installs = discover_managed_appimage_installations();
        let managed_ppsspp_appimages: Vec<PathBuf> =
            managed_appimage_explicit_executables(&managed_appimage_installs, "PPSSPP");
        let managed_rpcs3_appimages: Vec<PathBuf> =
            managed_appimage_explicit_executables(&managed_appimage_installs, "RPCS3");
        let managed_duckstation_appimages: Vec<PathBuf> =
            managed_appimage_explicit_executables(&managed_appimage_installs, "DuckStation");
        let managed_xemu_appimages: Vec<PathBuf> =
            managed_appimage_explicit_executables(&managed_appimage_installs, "xemu");
        // The same roots every page uses to find the PPSSPP Play starts.
        let ppsspp_launch_roots = super::play_copy::ppsspp_play_roots(
            &self.readiness.emulator_setup_overrides,
            &managed_ppsspp_appimages,
        );
        // Launch consumes the shared resolver's answer for DuckStation: only
        // the pair it authorises is offered, and a refusal blocks DuckStation
        // outright instead of falling back to a separate discovery.
        // Held, never read here: the resolver looks at the copies on a thread
        // of its own, and the card says "Checking…" until it has answered.
        let mut duckstation_wait: Option<crate::emulator_setup::chosen_copy::Wait> = None;
        let duckstation_selection: Option<DuckStationLaunchSelection> =
            DuckStationResolutionInputs::from_environment(
                &self.readiness.emulator_setup_overrides,
                &managed_duckstation_appimages,
            )
            .ok()
            .and_then(|inputs| {
                match held_duckstation_selection(program_facts::shared(), inputs) {
                    Ok(selection) => Some(selection),
                    Err(wait) => {
                        duckstation_wait = Some(wait);
                        None
                    }
                }
            });
        if let Some(selection) = &duckstation_selection {
            let discovery = &selection.discovery;
            let request = archivefs_core::patch_manager::DuckStationGameRequest {
                verified_ps1_serial: verified_facts.iter().find_map(|fact| match fact {
                    archivefs_core::launch::VerifiedIdentityFact::Ps1Serial(serial) => {
                        Some(serial.clone())
                    }
                    _ => None,
                }),
                ..Default::default()
            };
            standalone_profiles.extend(discovery.profiles.iter().map(|profile| {
                let inspection =
                    archivefs_core::patch_manager::inspect_duckstation_game_with_firmware_evidence(
                        profile,
                        &request,
                        pcsx2_firmware_evidence,
                    );
                archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "duckstation",
                    profile_id: profile.profile_id.clone(),
                    profile_path: Some(profile.configuration_path.clone()),
                    eligible:
                        archivefs_core::patch_manager::resolve_duckstation_native_launch_binding(
                            profile,
                            &selection.roots,
                        )
                        .is_ok(),
                    firmware: archivefs_core::launch::duckstation_firmware_readiness(
                        inspection.inspection.health.bios,
                    ),
                }
            }));
            if matches!(
                selection.authority,
                DuckStationLaunchAuthority::Refused { .. }
            ) {
                // A visible, ineligible DuckStation entry: Launch is blocked
                // by the resolver's decision, not "no emulator found".
                standalone_profiles.push(archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "duckstation",
                    profile_id: "duckstation:shared-resolver-refused".to_string(),
                    profile_path: None,
                    eligible: false,
                    firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                });
            }
        }
        if let Some(roots) = ppsspp_launch_roots.as_ref() {
            let discovery = archivefs_core::patch_manager::discover_ppsspp_profiles(roots);
            standalone_profiles.extend(discovery.profiles.iter().map(|profile| {
                archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "ppsspp",
                    profile_id: profile.profile_id.clone(),
                    profile_path: Some(profile.configuration_path.clone()),
                    eligible: archivefs_core::patch_manager::resolve_ppsspp_native_launch_binding(
                        profile,
                    )
                    .is_ok(),
                    firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                }
            }));
        }
        // The same roots Play's RPCS3 launch context and every page use.
        if let Some(roots) = super::play_copy::rpcs3_play_roots(
            &self.readiness.emulator_setup_overrides,
            &managed_rpcs3_appimages,
        ) {
            let discovery = archivefs_core::patch_manager::discover_rpcs3_profiles(&roots);
            let request = archivefs_core::patch_manager::Rpcs3GameRequest {
                verified_ps3_title_id: verified_facts.iter().find_map(|fact| match fact {
                    archivefs_core::launch::VerifiedIdentityFact::Ps3TitleId(id) => {
                        Some(id.clone())
                    }
                    _ => None,
                }),
                ..Default::default()
            };
            standalone_profiles.extend(discovery.profiles.iter().map(|profile| {
                let inspection =
                    archivefs_core::patch_manager::inspect_rpcs3_game(profile, &request);
                archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "rpcs3",
                    profile_id: profile.profile_id.clone(),
                    profile_path: Some(profile.configuration_path.clone()),
                    eligible: archivefs_core::patch_manager::resolve_rpcs3_native_launch_binding(
                        profile,
                    )
                    .is_ok(),
                    firmware: archivefs_core::launch::rpcs3_firmware_readiness(
                        &inspection.health.firmware,
                    ),
                }
            }));
        }
        // The program chosen in Emulator Setup decides which xemu Play uses.
        // With nothing chosen, the one xemu there is is used; with more than
        // one Play asks (owner rule 2026-12-22: no preference for the
        // Flatpak). Nothing is written to any configuration.
        let mut xemu_default_profile: Option<String> = None;
        let mut xemu_remembered_gone: Option<String> = None;
        let mut xemu_decided: Option<(
            archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
            archivefs_core::patch_manager::XemuProfileDiscovery,
            Vec<program_facts::XemuAlternative>,
        )> = None;
        let mut xemu_chosen_problem: Option<
            archivefs_core::emulator_install_choice::ChosenCopyProblem,
        > = None;
        let mut xemu_other_copies_found: Vec<PathBuf> = Vec::new();
        let mut xemu_asks: Option<String> = None;
        let mut xemu_cannot: Option<String> = None;
        let mut xemu_others: Vec<archivefs_core::patch_manager::XemuOnce> = Vec::new();
        let chosen_xemu = self
            .readiness
            .emulator_setup_overrides
            .executable(crate::emulator_setup_overrides::OverridableEmulator::Xemu);
        let is_xbox = matches!(
            &identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Resolved(identity)
                if identity.platform_id == archivefs_core::launch::XEMU_SUPPORTED_PLATFORM_ID
        );
        if let Some(mut roots) =
            xemu_launch_roots(chosen_xemu, managed_xemu_appimages.clone()).filter(|_| is_xbox)
        {
            roots.once = self.readiness.xemu_once.clone();
            let remembered_xemu = self
                .readiness
                .remembered_emulator_profiles
                .iter()
                .find(|profile| profile.adapter == "xemu")
                .map(|profile| profile.profile_id.as_str())
                // A one-time choice for this start is not held back by it, and
                // the older program setting or a saved choice stands above it.
                .filter(|_| roots.once.is_none());
            let remembered_holds_unless_chosen = remembered_xemu.filter(|_| {
                chosen_xemu.is_none()
                    && archivefs_core::emulator_install_choice::get("xemu").is_none()
            });
            // The emulator choice for this game or its system, when it names
            // an xemu setup.
            let choice_profile = match &identity_status {
                archivefs_core::launch::CanonicalIdentityStatus::Resolved(identity) => {
                    archivefs_core::launch::launch_choice::effective_choice(
                        &identity.platform_id,
                        Some(&identity.game_key),
                        self.readiness.launch_choices.inputs(),
                    )
                    .ok()
                    .flatten()
                    .and_then(|(_, option)| {
                        option.strip_prefix("standalone/xemu/").map(str::to_owned)
                    })
                }
                _ => None,
            };
            // A valid choice for THIS game (or its system) is not held back by
            // a remembered folder that is gone; a choice for another game
            // changes nothing here.
            let remembered_holds =
                remembered_holds_unless_chosen.filter(|_| choice_profile.is_none());
            // ONE decision for every route: Play, the card, ZIP, saves,
            // Cheat Finder and Mr Wizzy all read this answer. Working it out
            // reads the disk, so it is a worker's job: the card says
            // "Checking" meanwhile and nothing starts. Only an Xbox game
            // needs it.
            let program = xemu_play_program(chosen_xemu);
            let owned_remembered = remembered_xemu.map(str::to_owned);
            let subject = {
                use std::hash::{Hash, Hasher};
                let hash = |text: String| {
                    let mut hasher = std::collections::hash_map::DefaultHasher::new();
                    text.hash(&mut hasher);
                    hasher.finish()
                };
                program_facts::Subject::now(
                    program_facts::FactKind::Xemu,
                    "xemu",
                    archivefs_core::launch::XEMU_SUPPORTED_PLATFORM_ID,
                    hash(format!(
                        "{:?}|{:?}|{:?}|{:?}",
                        roots.home,
                        roots.explicit_executables,
                        roots.candidate_executables,
                        roots.appimage_directory
                    )),
                    hash(format!(
                        "{choice_profile:?}|{owned_remembered:?}|{:?}|{program:?}",
                        roots.once
                    )),
                )
            };
            let worked_out = {
                let (roots, choice_profile, owned_remembered, program) = (
                    roots.clone(),
                    choice_profile.clone(),
                    owned_remembered.clone(),
                    program.clone(),
                );
                move || {
                    program_facts::ProgramFacts::Xemu(Box::new(xemu_look(
                        &roots,
                        choice_profile.as_deref(),
                        owned_remembered.as_deref(),
                        program.as_deref(),
                    )))
                }
            };
            // Tests ask the worker's question on the spot: they change what is
            // on disk between two questions.
            #[cfg(test)]
            let found = program_facts::Facts::Known(std::sync::Arc::new(worked_out()));
            #[cfg(not(test))]
            let found = program_facts::facts(program_facts::shared(), &subject, worked_out);
            let _ = &subject;
            let look = match found.known() {
                Some(program_facts::ProgramFacts::Xemu(look)) => look.clone(),
                Some(_) => return LaunchReadinessInput::EvidenceNotLoaded,
                None if found == program_facts::Facts::Checking => {
                    return LaunchReadinessInput::EvidenceNotLoaded;
                }
                None => return not_checked("the xemu installations could not be looked at"),
            };
            xemu_decided = Some((look.roots, look.discovery, look.alternatives));
            xemu_chosen_problem = look.chosen_problem;
            xemu_other_copies_found = look.other_copies;
            let decision = look.decision;
            let (mut inputs, default_profile) = (look.inputs, look.default_profile);
            xemu_default_profile = default_profile;
            // A remembered xemu whose settings folder is gone is never
            // replaced by another one in ordinary Play (Play from a ZIP
            // refuses the same way): reviewer A R4.
            xemu_remembered_gone = xemu_gone_remembered_holds(
                &mut inputs,
                &mut xemu_default_profile,
                remembered_holds,
            );
            match &decision {
                archivefs_core::launch::XemuDecision::Ask(question) if roots.once.is_none() => {
                    xemu_default_profile = None;
                    xemu_asks = Some(question.clone());
                }
                archivefs_core::launch::XemuDecision::CannotStart { reason, others } => {
                    xemu_others = others.clone();
                    xemu_cannot = Some(reason.clone());
                }
                _ => {}
            }
            standalone_profiles.extend(inputs);
        }
        if let Some(inspection) = self.readiness.cemu.inspection_for(focused) {
            standalone_profiles.extend(inspection.profiles.iter().map(|profile| {
                archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "cemu",
                    profile_id: profile.profile_id.clone(),
                    profile_path: Some(profile.profile_path.clone()),
                    eligible: profile.command.is_some()
                        && cemu_context
                            .as_ref()
                            .is_some_and(|context| context.profile_is_bound(profile)),
                    firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                }
            }));
        }
        if let Some(roots) = crate::emulator_setup::play_copy::melonds_play_roots() {
            let discovery = archivefs_core::patch_manager::discover_melonds_profiles(&roots);
            standalone_profiles.extend(discovery.profiles.iter().map(|profile| {
                archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "melonds",
                    profile_id: profile.profile_id.clone(),
                    profile_path: Some(profile.configuration_path.clone()),
                    eligible: archivefs_core::patch_manager::resolve_melonds_native_launch_binding(
                        profile,
                    )
                    .is_ok(),
                    firmware: archivefs_core::launch::melonds_firmware_readiness(&profile.firmware),
                }
            }));
        }
        if let Ok(roots) =
            archivefs_core::patch_manager::MgbaProfileDiscoveryRoots::from_environment()
        {
            let discovery = archivefs_core::patch_manager::discover_mgba_profiles(&roots);
            standalone_profiles.extend(discovery.profiles.iter().map(|profile| {
                archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "mgba",
                    profile_id: profile.profile_id.clone(),
                    profile_path: profile.config_path.clone(),
                    eligible: archivefs_core::patch_manager::resolve_mgba_native_launch_binding(
                        profile,
                    )
                    .is_ok(),
                    // A BIOS is optional for ordinary GBA/GB/GBC launch;
                    // mGBA's own preflight retains any configured BIOS
                    // evidence without turning absence into a blocker.
                    firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                }
            }));
        }
        let desmume_roots =
            archivefs_core::launch::DesmumeProfileDiscoveryRoots::from_environment();
        standalone_profiles.extend(
            archivefs_core::launch::discover_desmume_profiles(&desmume_roots)
                .profiles
                .iter()
                .map(|profile| archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "desmume",
                    profile_id: profile.profile_id.clone(),
                    profile_path: profile
                        .executable
                        .as_ref()
                        .map(|executable| executable.path.clone()),
                    eligible: archivefs_core::launch::resolve_desmume_native_launch_binding(
                        profile,
                    )
                    .is_ok(),
                    firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                }),
        );
        let rmg_roots = archivefs_core::patch_manager::RmgProfileDiscoveryRoots::from_environment();
        standalone_profiles.extend(
            archivefs_core::patch_manager::discover_rmg_profiles(&rmg_roots)
                .profiles
                .iter()
                .map(|profile| archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "rmg",
                    profile_id: profile.profile_id.clone(),
                    profile_path: None,
                    eligible: archivefs_core::patch_manager::resolve_rmg_native_launch_binding(
                        profile,
                    )
                    .is_ok(),
                    firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                }),
        );
        let mut stella_roots =
            archivefs_core::patch_manager::StellaProfileDiscoveryRoots::from_environment();
        // A remembered "Use this installation" choice is evidence for
        // discovery; the native preflight still checks the same exact path.
        if let Some(executable) = self
            .readiness
            .emulator_setup_overrides
            .program_in_force(crate::emulator_setup_overrides::OverridableEmulator::Stella)
            .as_deref()
        {
            stella_roots
                .explicit_executables
                .push(executable.to_path_buf());
        }
        standalone_profiles.extend(
            archivefs_core::patch_manager::discover_stella_profiles(&stella_roots)
                .profiles
                .iter()
                // No Stella program found is "no emulator", not an emulator
                // that is "found but incomplete": only a usable one is offered.
                .filter(|profile| {
                    archivefs_core::patch_manager::resolve_stella_native_launch_binding(profile)
                        .is_ok()
                })
                .map(|profile| archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "stella",
                    profile_id: profile.profile_id.clone(),
                    profile_path: None,
                    eligible: archivefs_core::patch_manager::resolve_stella_native_launch_binding(
                        profile,
                    )
                    .is_ok(),
                    firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                }),
        );
        // Native Atari800: a candidate only when the program exists; its
        // eligibility and firmware state come from the user's own setup.
        #[cfg(target_os = "linux")]
        standalone_profiles
            .extend(crate::launch_readiness_page::atari800::standalone_profile_input());
        // Native Caprice32: the same, from the user's own Caprice32 setup.
        #[cfg(target_os = "linux")]
        standalone_profiles
            .extend(crate::launch_readiness_page::caprice32::standalone_profile_input());
        let snes9x_roots =
            archivefs_core::patch_manager::Snes9xProfileDiscoveryRoots::from_environment();
        standalone_profiles.extend(
            archivefs_core::patch_manager::discover_snes9x_profiles(&snes9x_roots)
                .profiles
                .iter()
                .map(|profile| archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "snes9x",
                    profile_id: profile.profile_id.clone(),
                    profile_path: None,
                    eligible: archivefs_core::patch_manager::resolve_snes9x_native_launch_binding(
                        profile,
                    )
                    .is_ok(),
                    firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                }),
        );
        if let Ok(roots) =
            archivefs_core::patch_manager::SameBoyProfileDiscoveryRoots::from_environment()
        {
            standalone_profiles.extend(
                archivefs_core::patch_manager::discover_sameboy_profiles(&roots)
                    .profiles
                    .iter()
                    .map(|profile| archivefs_core::launch::StandaloneProfileInput {
                        adapter_id: "sameboy",
                        profile_id: profile.profile_id.clone(),
                        profile_path: Some(profile.configuration_path.clone()),
                        eligible:
                            archivefs_core::patch_manager::resolve_sameboy_native_launch_binding(
                                profile,
                            )
                            .is_ok(),
                        firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                    }),
            );
        }
        if let Some(home) = std::env::var_os("HOME") {
            let roots = archivefs_core::patch_manager::AzaharDiscoveryRoots {
                explicit_executable: crate::emulator_install_choice::chosen_program("Azahar"),
                path: std::env::var_os("PATH"),
                config_root: Some(PathBuf::from(home).join(".config/azahar")),
            };
            if let Some(executable) =
                archivefs_core::patch_manager::discover_azahar_executable(&roots)
            {
                let profile =
                    archivefs_core::patch_manager::discover_azahar_profile(&roots, executable);
                standalone_profiles.push(archivefs_core::launch::StandaloneProfileInput {
                    adapter_id: "azahar",
                    profile_id: format!("azahar:{}", profile.executable.display()),
                    profile_path: profile.config.clone(),
                    eligible: archivefs_core::launch::azahar_profile_eligible(&profile),
                    firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
                });
            }
        }
        // The installation comes from the worker's own scan of Vita3K (the
        // very entry Play will recheck), only when the identity was supplied.
        if vita3k_inputs.is_some()
            && let Some(profile) = vita3k_context.as_ref().and_then(|c| c.profile_input())
        {
            standalone_profiles.push(profile);
        }
        // Xenia is found without a scan: its standard profile folder (when
        // Xenia has made it), any folder already named in Cheats & Mods, and
        // the program chosen in Set up emulator. Metadata of those few local
        // paths only; nothing is searched for.
        let (xenia_roots, xenia_discovery) = xenia_launch_discovery(
            &self.readiness.xenia_profiles,
            self.readiness
                .emulator_setup_overrides
                .program_in_force(crate::emulator_setup_overrides::OverridableEmulator::Xenia)
                .as_deref(),
            archivefs_core::patch_manager::xenia_data_home_from_environment().as_deref(),
        );
        standalone_profiles.extend(xenia_discovery.profiles.iter().map(|profile| {
            archivefs_core::launch::StandaloneProfileInput {
                adapter_id: "xenia",
                profile_id: profile.profile_id.clone(),
                profile_path: Some(profile.configuration_path.clone()),
                eligible: profile.eligible,
                firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
            }
        }));

        // The focused game's verified media set(s), from the cached library
        // snapshot, for the shared multi-disc launch decision.
        let multidisc = focused.and_then(|path| {
            crate::multidisc_launch_view::launch_context(
                self.database_snapshot,
                self.database_generation,
                path,
            )
        });
        let duckstation_context = duckstation_selection.map(|selection| {
            launch_readiness_page::DuckStationLaunchContext {
                multidisc: multidisc.clone(),
                discovery: selection.discovery,
                roots: selection.roots,
                firmware_evidence: pcsx2_firmware_evidence.to_vec(),
                authority: selection.authority,
                verified_ps1_serial: verified_facts.iter().find_map(|fact| match fact {
                    archivefs_core::launch::VerifiedIdentityFact::Ps1Serial(serial) => {
                        Some(serial.clone())
                    }
                    _ => None,
                }),
            }
        });
        let ppsspp_context =
            ppsspp_launch_roots.map(|roots| launch_readiness_page::PpssppLaunchContext {
                discovery: archivefs_core::patch_manager::discover_ppsspp_profiles(&roots),
                roots,
                verified_psp_disc_id: verified_facts.iter().find_map(|fact| match fact {
                    archivefs_core::launch::VerifiedIdentityFact::PspDiscId(id) => Some(id.clone()),
                    _ => None,
                }),
                verified_standalone_pbp_sha256: verified_facts.iter().find_map(|fact| match fact {
                    archivefs_core::launch::VerifiedIdentityFact::PspStandalonePbpSha256(hash) => {
                        Some(hash.clone())
                    }
                    _ => None,
                }),
            });
        let rpcs3_context = super::play_copy::rpcs3_play_roots(
            &self.readiness.emulator_setup_overrides,
            &managed_rpcs3_appimages,
        )
        .map(|roots| launch_readiness_page::Rpcs3LaunchContext {
            discovery: archivefs_core::patch_manager::discover_rpcs3_profiles(&roots),
            roots,
            verified_ps3_title_id: verified_facts.iter().find_map(|fact| match fact {
                archivefs_core::launch::VerifiedIdentityFact::Ps3TitleId(id) => Some(id.clone()),
                _ => None,
            }),
        });
        // The chosen program, else an already-validated EmuWiz-managed
        // AppImage. MCPX/BIOS/EEPROM/HDD readiness stays separate: the xemu
        // command planner checks it at preflight.
        // Worked out by the worker with the decision (only for an Xbox game):
        // never discovered here while the window is drawn.
        // "Use once" on the Launch page keeps its choice in the launch
        // choices, not in `xemu_once`: it is just as much the player's own
        // one-time decision for this start.
        let once_for_this_game = matches!(
            &identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Resolved(identity)
                if archivefs_core::launch::launch_choice::effective_choice(
                    &identity.platform_id,
                    Some(&identity.game_key),
                    self.readiness.launch_choices.inputs(),
                )
                .ok()
                .flatten()
                .is_some_and(|(source, _)| source
                    == archivefs_core::launch::launch_choice::LaunchChoiceSource::Once)
        );
        let xemu_context = xemu_decided.take().map(|(roots, discovery, alternatives)| {
            launch_readiness_page::XemuLaunchContext {
                discovery,
                roots,
                alternatives,
                once_by_player: self.readiness.xemu_once.is_some() || once_for_this_game,
                verified_xbox_title_id: verified_facts.iter().find_map(|fact| match fact {
                    archivefs_core::launch::VerifiedIdentityFact::XboxTitleId(id) => {
                        Some(id.clone())
                    }
                    _ => None,
                }),
            }
        });
        let melonds_context = crate::emulator_setup::play_copy::melonds_play_roots().map(|roots| {
            launch_readiness_page::MelonDsLaunchContext {
                discovery: archivefs_core::patch_manager::discover_melonds_profiles(&roots),
                roots,
                verified_game_key: verified_facts.iter().find_map(|fact| match fact {
                    archivefs_core::launch::VerifiedIdentityFact::NintendoDsGameKey(key) => {
                        Some(key.clone())
                    }
                    _ => None,
                }),
            }
        });
        let xenia_context =
            game_identity_report.map(|report| launch_readiness_page::XeniaLaunchContext {
                discovery: xenia_discovery,
                roots: xenia_roots,
                verified_xex_title_id: report.verified_xex_title_id().map(str::to_owned),
                verified_xex_media_id: report.verified_xex_media_id().map(str::to_owned),
            });

        let standalone_scans_complete = match &identity_status {
            archivefs_core::launch::CanonicalIdentityStatus::Resolved(identity) => {
                match identity.platform_id.as_str() {
                    "GameCube" | "Wii" => {
                        matches!(
                            self.readiness.dolphin_local_profiles,
                            DolphinLocalProfilesState::Ready(_)
                        )
                    }
                    "PS2" => matches!(
                        self.readiness.pcsx2_launch_profiles,
                        Pcsx2LaunchProfilesState::Ready(_)
                    ),
                    // These lanes are already discovered synchronously by
                    // this read-only input builder using their existing
                    // adapter roots.
                    "PSX" | "PSP" | "PS3" | "Xbox" | "Xbox360" => true,
                    "Amiga" => amiga_whdload_context.is_some() || amiga_adf_scanned,
                    _ => true,
                }
            }
            archivefs_core::launch::CanonicalIdentityStatus::Unknown
            | archivefs_core::launch::CanonicalIdentityStatus::Conflicting => false,
        };

        let own_search_running = match &identity_status {
            archivefs_core::launch::CanonicalIdentityStatus::Resolved(identity) => {
                match identity.platform_id.as_str() {
                    "GameCube" | "Wii" => matches!(
                        self.readiness.dolphin_local_profiles,
                        DolphinLocalProfilesState::Scanning { .. }
                    ),
                    "PS2" => matches!(
                        self.readiness.pcsx2_launch_profiles,
                        Pcsx2LaunchProfilesState::Scanning { .. }
                    ),
                    _ => false,
                }
            }
            _ => false,
        };

        let mut remembered: Vec<archivefs_core::launch::RememberedPreference> = self
            .readiness
            .remembered_emulator_profiles
            .iter()
            .map(|profile| archivefs_core::launch::RememberedPreference {
                adapter_id: profile.adapter.clone(),
                profile_id: profile.profile_id.clone(),
            })
            .collect();
        // The decided xemu is the default and replaces an older remembered
        // one; the others stay choosable but never start by themselves.
        if let Some(profile_id) = xemu_default_profile {
            remembered.retain(|entry| entry.adapter_id != "xemu");
            remembered.push(archivefs_core::launch::RememberedPreference {
                adapter_id: "xemu".into(),
                profile_id,
            });
        }
        #[cfg(target_os = "linux")]
        let shadps4_context = if matches!(&identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Resolved(identity) if identity.platform_id == "PS4")
        {
            focused.map(|path| {
                crate::emulator_setup::shadps4::Controller::snapshot(
                    &self.readiness.shadps4,
                    crate::emulator_setup::shadps4::Selection {
                        path: path.to_path_buf(),
                        identity: identity_status.clone(),
                    },
                )
            })
        } else {
            None
        };
        // ScummVM has no profile directory: the candidate is the one safe native
        // executable the detector already resolves, offered only for a resolved
        // ScummVM identity. Core re-detects and re-checks it at launch.
        if matches!(&identity_status,
            archivefs_core::launch::CanonicalIdentityStatus::Resolved(identity) if identity.platform_id == "ScummVM")
            // The same verified engine:game gate the shared integration uses.
            && matches!(
                archivefs_core::launch::project_scummvm_launch_input(&verified_facts),
                archivefs_core::launch::LaunchInputProjection::Authorized(_)
            )
            && let Some(executable) =
                archivefs_core::scummvm_detection::resolve_scummvm_executable()
        {
            standalone_profiles.push(archivefs_core::launch::StandaloneProfileInput {
                adapter_id: "scummvm",
                profile_id: format!("scummvm:{}", executable.display()),
                profile_path: Some(executable),
                eligible: true,
                firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
            });
        }
        let mesen_context = match (&identity_status, focused) {
            (archivefs_core::launch::CanonicalIdentityStatus::Resolved(identity), Some(path))
                if identity.platform_id == "NES" =>
            {
                let verified = (self.verified_system)(path);
                let snapshot = crate::emulator_setup::mesen::Controller::snapshot(
                    &self.readiness.mesen,
                    crate::emulator_setup::mesen::Selection {
                        path: path.into(),
                        identity: identity_status.clone(),
                        verified: verified == Checked::Known(Some("NES")),
                    },
                );
                // Other emulators, and games Mesen takes as they are, do not
                // wait for it.
                let snapshot = match verified {
                    Checked::Known(_) => snapshot,
                    Checked::Checking => snapshot.without_a_verification_answer(
                        "EmuWiz is still checking whether this game is verified; Mesen can only start it if it is.",
                    ),
                    Checked::Failed(_) => snapshot.without_a_verification_answer(
                        "EmuWiz could not look at this file just now, so it cannot say whether this game is verified; Mesen can only start it if it is. Choose RetroArch, or press Retry readiness check.",
                    ),
                };
                standalone_profiles.extend(snapshot.inputs());
                Some(snapshot)
            }
            _ => None,
        };
        // Emulators the player registered themselves: one more candidate each
        // for the systems and file types they named. Never picked
        // automatically; a program that is gone is blocked, not replaced.
        if let (archivefs_core::launch::CanonicalIdentityStatus::Resolved(identity), Some(path)) =
            (&identity_status, focused)
            && let Some(extension) = path.extension().and_then(|e| e.to_str())
            && let Ok(registered) = archivefs_core::custom_emulator::list()
        {
            standalone_profiles.extend(archivefs_core::custom_emulator::profile_inputs_for(
                &registered,
                &identity.platform_id,
                extension,
                |emulator| match &emulator.program {
                    archivefs_core::custom_emulator::Program::Executable { path } => {
                        archivefs_core::custom_emulator::is_runnable_program(path)
                    }
                    archivefs_core::custom_emulator::Program::Flatpak { .. } => true,
                },
            ));
        }
        // Only the emulators the builder offers for this game's system are
        // asked about their chosen copy, and only for them is another copy
        // searched for.
        let chosen_platform = match &identity_status {
            archivefs_core::launch::CanonicalIdentityStatus::Resolved(identity) => {
                Some(identity.platform_id.clone())
            }
            _ => None,
        };
        let offered_here = |choice_id: &str| {
            chosen_platform.as_deref().is_some_and(|platform| {
                crate::emulator_setup::chosen_copy::offered_for(choice_id, platform)
            })
        };
        let xemu_older_setting = xemu_play_program(chosen_xemu);
        // Whether the chosen copy is still there, and the other copies, are
        // read from the disk by a worker; the window is handed what is known.
        let platform_id = chosen_platform.clone().unwrap_or_default();
        let still_looking = std::cell::RefCell::new(
            duckstation_wait
                .map(|wait| ("DuckStation".to_owned(), wait))
                .into_iter()
                .collect::<Vec<(String, crate::emulator_setup::chosen_copy::Wait)>>(),
        );
        let known = |choice_id: &str| {
            use crate::emulator_setup::chosen_copy::Wait;
            use crate::emulator_setup::program_facts::Facts;
            let wait =
                match crate::emulator_setup::chosen_copy::copies_known(choice_id, &platform_id) {
                    Facts::Known(found) => return Some(found),
                    Facts::Checking => Wait::Checking,
                    Facts::NotAnswering => Wait::NotAnswering,
                    Facts::BrokeOff => Wait::BrokeOff,
                };
            still_looking
                .borrow_mut()
                .push((choice_id.to_owned(), wait));
            None
        };
        let mut chosen_unusable = crate::emulator_setup::chosen_copy::unusable(
            &standalone_profiles,
            |choice_id| {
                if !offered_here(choice_id) {
                    return None;
                }
                // The older xemu program setting is a choice too: when it
                // cannot be started the card says so (reviewer A R2).
                if choice_id == "xemu"
                    && archivefs_core::emulator_install_choice::get("xemu").is_none()
                    && archivefs_core::emulator_install_choice::choices_unreadable().is_none()
                    && xemu_older_setting.is_some()
                {
                    // Worked out by the worker's look; never read here.
                    return xemu_chosen_problem.clone();
                }
                // A remembered xemu whose settings folder is gone, nothing
                // else chosen: the same words as a chosen copy that is gone.
                if choice_id == "xemu"
                    && xemu_remembered_gone.is_some()
                    && archivefs_core::emulator_install_choice::get("xemu").is_none()
                {
                    return Some(archivefs_core::emulator_install_choice::ChosenCopyProblem::Gone);
                }
                // xemu's one decision (worked out with the xemu look) names
                // what is wrong; it never waits on a second look.
                if choice_id == "xemu" {
                    return xemu_chosen_problem.clone();
                }
                match known(choice_id)?.as_ref() {
                    crate::emulator_setup::program_facts::ProgramFacts::Copies {
                        problem, ..
                    } => problem.clone(),
                    crate::emulator_setup::program_facts::ProgramFacts::Xemu(_)
                    | crate::emulator_setup::program_facts::ProgramFacts::DuckStation(_) => None,
                }
            },
            |choice_id| {
                if choice_id == "xemu"
                    && xemu_remembered_gone.is_some()
                    && archivefs_core::emulator_install_choice::get("xemu").is_none()
                    && xemu_older_setting.is_none()
                {
                    return xemu_remembered_gone.clone();
                }
                if choice_id == "xemu"
                    && archivefs_core::emulator_install_choice::get("xemu").is_none()
                    && let Some(program) = xemu_older_setting.as_deref()
                {
                    return Some(program.display().to_string());
                }
                crate::emulator_setup::chosen_copy::chosen_copy_named(choice_id)
            },
            |choice_id| {
                if choice_id == "xemu" {
                    return xemu_other_copies_found.clone();
                }
                if !offered_here(choice_id) {
                    return Vec::new();
                }
                match known(choice_id).as_deref() {
                    Some(crate::emulator_setup::program_facts::ProgramFacts::Copies {
                        others,
                        ..
                    }) => others.clone(),
                    Some(
                        crate::emulator_setup::program_facts::ProgramFacts::Xemu(_)
                        | crate::emulator_setup::program_facts::ProgramFacts::DuckStation(_),
                    )
                    | None => Vec::new(),
                }
            },
        );
        let waiting = still_looking.into_inner();
        chosen_unusable.extend(crate::emulator_setup::chosen_copy::still_checking(
            &standalone_profiles,
            &waiting,
            crate::emulator_setup::chosen_copy::chosen_copy_named,
        ));
        // xemu: the question when more than one is there and none is chosen;
        // else, when the chosen/remembered one cannot start, the one other
        // xemu that can be played once (with its drive named).
        if let Some(question) = xemu_asks.clone()
            && offered_here("xemu")
            && !chosen_unusable
                .iter()
                .any(|entry| entry.adapter_id == "xemu")
        {
            chosen_unusable.push(crate::emulator_setup::chosen_copy::Unusable {
                adapter_id: "xemu",
                sentence: question,
                choice_id: "xemu",
                display_name: "xemu",
                problem: None,
                chosen: None,
            });
        }
        // The decision's own reason when nothing above named one (a choice for
        // this game, a remembered setup): the card says why, never a silence.
        if let Some(reason) = xemu_cannot.clone()
            && offered_here("xemu")
            && !chosen_unusable
                .iter()
                .any(|entry| entry.adapter_id == "xemu")
        {
            chosen_unusable.push(crate::emulator_setup::chosen_copy::Unusable {
                adapter_id: "xemu",
                sentence: reason,
                choice_id: "xemu",
                display_name: "xemu",
                problem: None,
                chosen: None,
            });
        }
        if let Some(entry) = chosen_unusable.iter_mut().find(|entry| {
            entry.adapter_id == "xemu"
                && !entry
                    .sentence
                    .starts_with(crate::emulator_setup::chosen_copy::XEMU_ASK_START)
        }) {
            let chosen_flatpak = matches!(
                archivefs_core::emulator_install_choice::get("xemu"),
                Some(archivefs_core::emulator_install_choice::Choice::Flatpak { .. })
            );
            entry
                .sentence
                .push_str(&crate::emulator_setup::chosen_copy::xemu_once_sentence(
                    &xemu_others,
                    chosen_flatpak,
                ));
        }
        crate::emulator_setup::chosen_copy::keep_true_for_content(&mut chosen_unusable, &content);
        crate::emulator_setup::chosen_copy::add_missing_entries(
            &mut standalone_profiles,
            &chosen_unusable,
        );
        let mut plan = archivefs_core::launch::build_launch_plan(
            &identity_status,
            &content,
            &standalone_profiles,
            retroarch_environment,
            &remembered,
        );
        if let (Some(inputs), Some(path)) = (&hatari_dat, focused) {
            use crate::emulator_setup::hatari_dat;
            hatari_dat::let_emutos_stand_in(path, inputs, &mut plan, |hatari| {
                standalone_profiles.retain(|profile| profile.adapter_id != "hatari");
                standalone_profiles.extend(hatari);
                archivefs_core::launch::build_launch_plan(
                    &identity_status,
                    &content,
                    &standalone_profiles,
                    retroarch_environment,
                    &remembered,
                )
            });
            hatari_dat::say_how_it_starts(path, &mut plan);
        }
        // The emulators whose unusable chosen copy holds this game's other
        // routes: only one that would have been its automatic route with a
        // working copy, or the one the player's saved or one-time emulator
        // choice for this game or system names.
        let chosen_option: Option<String> = plan.platform_id.as_deref().and_then(|platform| {
            archivefs_core::launch::launch_choice::effective_choice(
                platform,
                plan.game_key.as_deref(),
                self.readiness.launch_choices.inputs(),
            )
            .ok()
            .flatten()
            .map(|(_, option_id)| option_id.to_owned())
        });
        let chosen_leads: Vec<&'static str> = chosen_unusable
            .iter()
            .map(|entry| entry.adapter_id)
            .filter(|&adapter_id| {
                chosen_option.as_deref().is_some_and(|option_id| {
                    option_id.starts_with(&format!("standalone/{adapter_id}/"))
                }) || crate::emulator_setup::chosen_copy::would_lead(
                    &identity_status,
                    &content,
                    &standalone_profiles,
                    retroarch_environment,
                    &remembered,
                    adapter_id,
                )
            })
            .collect();
        // Only RetroArch can launch a zipped cartridge; a standalone emulator
        // would be handed the ZIP itself, which its preflight refuses. Mesen
        // is the one exception, for a zipped NES cartridge: its Play extracts
        // the member and prepares it (`launch::mesen_nes_zip`).
        if archivefs_core::launch::is_staged_provenance(&content.provenance) {
            let mesen_zip = crate::emulator_setup::mesen::stages_zipped_nes(
                &identity_status,
                &content,
                focused,
            );
            // Stella opens a ZIP holding one Atari 2600 cartridge as it is
            // (its Play re-checks the member first), so it is the second
            // standalone exception.
            let stella_zip = crate::emulator_setup::stella_zip::stages_zipped_atari_2600(
                &identity_status,
                &content,
                focused,
            );
            // openMSX likewise opens a one-cartridge MSX or MSX2 ZIP as it is.
            let openmsx_zip = crate::emulator_setup::openmsx_zip::stages_zipped_msx_cartridge(
                &identity_status,
                &content,
                focused,
            );
            for candidate in &mut plan.candidates {
                if matches!(
                    candidate.target,
                    archivefs_core::launch::LaunchTarget::Standalone { .. }
                ) && !(openmsx_zip
                    && matches!(
                        candidate.target,
                        archivefs_core::launch::LaunchTarget::Standalone {
                            adapter_id: "openmsx",
                            ..
                        }
                    ))
                    && !(mesen_zip
                        && matches!(
                            candidate.target,
                            archivefs_core::launch::LaunchTarget::Standalone {
                                adapter_id: "mesen",
                                ..
                            }
                        ))
                    && !(stella_zip
                        && matches!(
                            candidate.target,
                            archivefs_core::launch::LaunchTarget::Standalone {
                                adapter_id: "stella",
                                ..
                            }
                        ))
                {
                    candidate.readiness = archivefs_core::launch::LaunchReadiness::Blocked;
                    candidate
                        .blockers
                        .push(archivefs_core::launch::LaunchBlocker::new(
                            archivefs_core::launch::LaunchBlockerKind::ContentNotResolved,
                            ARCHIVE_NEEDS_RETROARCH,
                        ));
                }
            }
        }
        launch_readiness_page::saturn_core::apply(&mut plan, retroarch_environment);
        if let Some(profiles) = &dolphin_launch_profiles {
            archivefs_core::launch::dolphin_binding_readiness::apply(&mut plan, profiles);
        }
        // The disc's header is read once for an unchanged disc (held by the
        // shared storage watch against its size, time and, on local disks,
        // inode), and by the child reader, not this process, unless the
        // disc is on this computer's own disks. Until it is known the
        // route stays blocked.
        archivefs_core::launch::nkit_readiness::apply_with(&mut plan, |platform, path| {
            match crate::storage_gate::job("nkit", &[platform], path) {
                Some(answer) => (*answer).clone().map(|_| ()),
                None => Err(NKIT_NOT_CHECKED_YET.into()),
            }
        });
        // A zipped cartridge's launch is refused when RetroArch's save setup
        // would lose saves; show that same refusal here, before Play.
        // The findings were computed once on the RetroArch scan thread; this
        // is a lookup, never a file read, so it is safe on every frame.
        if let RetroArchProfilesState::Ready(discovery) = &self.readiness.retroarch_profiles {
            archivefs_core::launch::apply_zipped_cartridge_save_safety(
                &mut plan,
                &discovery.zipped_save_findings,
                selected_game_identity_report.and_then(archivefs_core::launch::zipped_member_name),
            );
        }
        // A Satellaview broadcast needs the player's own BIOS. The file is read
        // once, off this thread unless it is local.
        if let Some(broadcast) = focused
            .filter(|_| plan.platform_id.as_deref() == Some(archivefs_core::satellaview::PLATFORM))
            .and_then(|path| {
                crate::storage_gate::found(
                    "satellaview",
                    path,
                    0,
                    archivefs_core::satellaview::inspect,
                )
            })
            .and_then(|found| *found)
        {
            archivefs_core::satellaview::apply(
                &mut plan,
                retroarch_environment,
                broadcast,
                crate::storage_gate::size_followed,
            );
        }
        archivefs_core::launch::cemu_readiness::apply_cemu_readiness(
            &mut plan,
            self.readiness.cemu.inspection_for(focused),
        );
        if let Some(context) = &flycast_context {
            context.apply(&mut plan);
        }
        if let Some(context) = &vice_context {
            context.apply(&mut plan);
        }
        if let Some(context) = &cemu_context {
            context.apply(&mut plan);
        }
        if let Some(context) = &amiga_whdload_context {
            launch_readiness_page::amiga_boot::apply(&mut plan, context);
        }
        launch_readiness_page::apply_mame_strict_preflight(&mut plan);
        if let Some(basis) = identity_unverified {
            let ipf_zip_routes: Vec<(&str, &str)> = amiga_whdload_context
                .iter()
                .flat_map(|context| context.ipf_zip.iter())
                .map(|(adapter, profile, _)| (adapter.as_str(), profile.as_str()))
                .collect();
            crate::emulator_setup::unverified_media::apply_warning_except(
                &mut plan,
                basis,
                focused,
                &|candidate| match &candidate.target {
                    archivefs_core::launch::LaunchTarget::Standalone {
                        adapter_id,
                        profile_id,
                        ..
                    } => {
                        crate::emulator_setup::unverified_media::rechecks_key_at_play(candidate)
                            || ipf_zip_routes.contains(&(*adapter_id, profile_id.as_str()))
                            || amiberry_trial_routes.iter().any(|(adapter, profile)| {
                                adapter == adapter_id && profile == profile_id
                            })
                    }
                    _ => false,
                },
            );
        }
        // A chosen installation that has gone: say so, never "not eligible".
        crate::emulator_setup::chosen_copy::explain(&mut plan, &chosen_unusable, |adapter_id| {
            chosen_leads.contains(&adapter_id)
        });
        // xemu asked or refused: every xemu that could start waits for the
        // person (Fix, Play once or Choose another); none starts by itself.
        if self.readiness.xemu_once.is_none()
            && let Some(words) = xemu_asks.as_deref().or(xemu_cannot.as_deref())
        {
            // The words are the decision's own, whatever its source; a
            // refusal also names the one other xemu that can play once.
            let chosen_flatpak = matches!(
                archivefs_core::emulator_install_choice::get("xemu"),
                Some(archivefs_core::emulator_install_choice::Choice::Flatpak { .. })
            );
            let once_words = if xemu_cannot.is_some() {
                crate::emulator_setup::chosen_copy::xemu_once_sentence(&xemu_others, chosen_flatpak)
            } else {
                String::new()
            };
            archivefs_core::launch::launch_choice::hold_for_new_choice(
                &mut plan,
                &format!("{}{once_words}", xemu_card_words(words)),
            );
        }
        // After the unverified lane's own warning step: an Amiberry try on
        // the library-platform local route gets its "game not identified"
        // warning here, and a refused Amiberry shows its own reason.
        #[cfg(target_os = "linux")]
        crate::emulator_setup::amiga_adf::warn_unidentified_tries(
            &mut plan,
            amiga_whdload_context
                .as_ref()
                .map_or(&[][..], |context| context.amiberry_adf.as_slice()),
            &amiberry_refusals,
        );
        if let Some(probe) = &arcade_probe {
            crate::arcade_mame_probe::apply_verdict(&mut plan, probe, catalogue_state);
        }
        if let Some(blocker) = renamed {
            crate::arcade_mame_probe::refuse(&mut plan, blocker);
        }
        refine_arcade_set_blocker(
            &mut plan,
            self.readiness
                .emulator_setup_overrides
                .program_in_force(crate::emulator_setup_overrides::OverridableEmulator::Mame)
                .is_some(),
            self.readiness
                .emulator_setup_overrides
                .program(crate::emulator_setup_overrides::OverridableEmulator::Mame)
                .hold_words("MAME")
                .as_deref(),
        );
        if let Some(snapshot) = &mesen_context {
            snapshot.apply(&mut plan);
        }
        #[cfg(target_os = "linux")]
        if let Some(snapshot) = &shadps4_context {
            snapshot.apply(&mut plan, &content);
        }
        // Dreamcast: an installed standalone Flycast is the automatic route;
        // a RetroArch Flycast core needs an explicit emulator choice.
        let flycast_reasons: Vec<(String, String)> = match &self.readiness.flycast_profiles {
            FlycastProfilesState::Ready(ready) => ready
                .discovery
                .profiles
                .iter()
                .filter_map(|profile| {
                    let reason = match &profile.blocker {
                        Some(blocker) => blocker.clone(),
                        None => {
                            archivefs_core::patch_manager::resolve_flycast_native_launch_binding(
                                profile,
                            )
                            .err()?
                            .detail
                        }
                    };
                    Some((profile.profile_id.clone(), reason))
                })
                .collect(),
            _ => Vec::new(),
        };
        launch_readiness_page::flycast::prefer_standalone(&mut plan, &flycast_reasons);
        // Last: an explicit emulator choice only resolves what every check
        // above left usable, and never unblocks anything.
        // A one-time xemu ("Play once") is the choice for this start: a saved
        // choice for the game or system does not undo it.
        // And never when the xemu decision refused or asked: `apply` would
        // find the chosen settings "usable" and lift the hold that decision
        // set, so the card would read ready with nothing to start.
        let xemu_held = xemu_asks.is_some() || xemu_cannot.is_some();
        if self.readiness.xemu_once.is_none() && !xemu_held {
            archivefs_core::launch::launch_choice::apply(
                &mut plan,
                self.readiness.launch_choices.inputs(),
            );
        }
        #[cfg(target_os = "linux")]
        let standalone_scans_complete = shadps4_context
            .as_ref()
            .map_or(standalone_scans_complete, |snapshot| {
                snapshot.inspection.is_some() || snapshot.error.is_some()
            });
        // What Play shows a Flatpak RetroArch because of where it keeps
        // saves, found off the GUI thread for the launch command preview.
        let flatpak_save_grants = match &self.readiness.retroarch_profiles {
            RetroArchProfilesState::Ready(discovery) => launch_readiness_page::flatpak_save_grants(
                &self.readiness.flatpak_save_grants,
                &plan,
                &discovery.environment,
                focused,
            ),
            _ => Default::default(),
        };
        LaunchReadinessInput::Plan {
            plan,
            retroarch: match &self.readiness.retroarch_profiles {
                RetroArchProfilesState::Ready(discovery) => Some(
                    launch_readiness_page::retroarch_launch_context(&discovery.environment)
                        .with_multidisc(multidisc.clone())
                        .with_flatpak_save_grants(flatpak_save_grants),
                ),
                RetroArchProfilesState::NotScanned
                | RetroArchProfilesState::Scanning { .. }
                | RetroArchProfilesState::Error(_) => None,
            },
            retroarch_scanned,
            standalone_scans_complete,
            own_search_running,
            dolphin: dolphin_context,
            pcsx2: pcsx2_context,
            duckstation: duckstation_context,
            ppsspp: ppsspp_context,
            rpcs3: rpcs3_context,
            xemu: xemu_context,
            xenia: xenia_context,
            melonds: melonds_context,
            cemu: cemu_context,
            flycast: flycast_context,
            xroar: xroar_context,
            azahar: azahar_context,
            vita3k: vita3k_context,
            vice: vice_context,
            amiga_whdload: amiga_whdload_context,
            #[cfg(target_os = "linux")]
            shadps4: shadps4_context,
        }
    }
}

/// Archive container extensions EmuWiz may meet but has no identity route for.
fn is_archive_container(path: &std::path::Path) -> bool {
    path.extension().and_then(|x| x.to_str()).is_some_and(|x| {
        matches!(
            x.to_ascii_lowercase().as_str(),
            "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst"
        )
    })
}

/// Platforms (canonical ids) whose identity is resolved by a route other than
/// the shared identity inspection, before the "unknown" outcome is reached
/// (MAME arcade join, DeSmuME, DOSBox, Vita3K, tape/disc adapters and the ZX
/// `.z80` snapshot adapter). They must never be reported as having no
/// identity check, even though they have no `IdentityPlatform`. Platforms
/// that do have an `IdentityPlatform` never reach this check.
fn has_other_identity_route(id: &str, extension: &str) -> bool {
    match id {
        "ZX Spectrum" => extension == "z80",
        "NeoGeo"
        | "NeoGeo64"
        | "Nintendo DS"
        | "DOS"
        | "PC"
        | "PlayStation Vita"
        | "Dragon / Tandy CoCo"
        | "FM Towns"
        | "AmigaCD32"
        | "Commodore CDTV" => true,
        _ => false,
    }
}

/// True for platforms whose shared identity check reads only loose ROM files
/// (cartridge families), derived from `supported_loose_rom_format` itself so a
/// newly supported platform or extension is picked up automatically.
fn is_loose_rom_platform(platform: archivefs_core::game_identity::IdentityPlatform) -> bool {
    // Generous list of ROM/cartridge extensions; the test
    // `loose_rom_probe_covers_every_accepted_extension` brute-forces all
    // 1-3 character extensions against `supported_loose_rom_format`, so a
    // platform or extension added there without a probe entry fails loudly.
    const PROBE: &[&str] = &[
        "md", "gen", "smd", "bin", "sfc", "smc", "bs", "nes", "fds", "unf", "gb", "gbc", "gba",
        "vb", "vboy", "min", "sv", "z64", "v64", "n64", "a26", "a52", "a78", "atr", "atx", "xex",
        "xfd", "lnx", "lyx", "j64", "jag", "ngp", "ngc", "pce", "sms", "gg", "32x", "col", "cv",
        "sg", "rom",
    ];
    PROBE.iter().any(|ext| {
        archivefs_core::game_identity::supported_loose_rom_format(
            std::path::Path::new(&format!("x.{ext}")),
            platform,
        )
        .is_some()
    })
}

/// Why identity is unknown, from existing evidence only.
///
/// `recorded_platform` is the live library record's platform hint, if the
/// record exists at all (`None` outer = no live record, so "no system" cannot
/// be claimed). "System not chosen" means no platform hint is recorded and
/// none was identified; it is a reading of that evidence, not a trust grant.
/// A ZIP is never called unsupported (it is native content on many systems);
/// a ZIP with no platform is a missing system because choosing one makes it
/// inspectable, otherwise it stays "not confirmed". Only other containers
/// (7z, rar, ...) have no identity route.
pub(crate) fn identity_unknown_reason(
    focused: Option<&std::path::Path>,
    report: Option<&archivefs_core::game_identity::GameIdentityReport>,
    recorded_platform: Option<Option<&str>>,
) -> crate::launch_readiness_page::IdentityUnknownReason {
    use crate::launch_readiness_page::IdentityUnknownReason as Reason;
    use archivefs_core::game_identity::{IdentityImageFormat, IdentityPlatform};
    let hint = recorded_platform.flatten();
    let platform = match report.map(|r| r.platform) {
        Some(p) if p != IdentityPlatform::Other => p,
        _ => IdentityPlatform::from_catalogue(hint),
    };
    let platform_known = platform != IdentityPlatform::Other
        || hint.is_some_and(|p| archivefs_core::canonical_platform_for_alias(p).is_some());
    let system_missing = if recorded_platform.is_some() && !platform_known {
        Reason::SystemNotChosen
    } else {
        Reason::NotConfirmed
    };
    // Blocker-specific reasons come first and are derived from facts only:
    // the platform, the file extension and the container kind. When no
    // identity route exists, extracting an archive or opening Verify identity
    // cannot help, so the truthful reason must win.
    let extension = focused
        .and_then(|p| p.extension())
        .and_then(|x| x.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let archive = focused.is_some_and(is_archive_container);
    // An archive Play can mount for the recorded system is not an unsupported
    // one: whether the system is confirmed is the only question left.
    if let (Some(path), Some(system)) = (
        focused,
        hint.and_then(archivefs_core::canonical_platform_for_alias),
    ) && super::media_checks::mounted(path, system) == Checked::Known(Some(true))
    {
        return Reason::NotConfirmed;
    }
    // Amiga hard-disk images (`.hdf`, started from EmuWiz's private working
    // copy: launch::amiga_hdf_working_copy) and IPF floppies (started when
    // the CAPS/SPS plugin is present: launch::amiga_caps_plugin) both take
    // the ordinary unverified route through RetroArch's PUAE core.
    // A known system with no IdentityPlatform (so no shared identity check and
    // no launch platform id) and no other identity route.
    if platform == IdentityPlatform::Other
        && let Some(system) = hint.and_then(archivefs_core::canonical_platform_for_alias)
        && !has_other_identity_route(system, &extension)
    {
        return Reason::NoIdentityCheck(system);
    }
    // The system has an identity check but it reads only loose ROM files and
    // this loose file is not one it reads. Archives keep the archive advice.
    if platform != IdentityPlatform::Other
        && !archive
        && is_loose_rom_platform(platform)
        && report.is_some_and(|r| r.format == IdentityImageFormat::Unsupported)
        && let Some(path) = focused
        && archivefs_core::game_identity::supported_loose_rom_format(path, platform).is_none()
    {
        return Reason::UnsupportedFormat(platform.label());
    }
    if let (Some(path), Some(report)) = (focused, report)
        && report.format == IdentityImageFormat::Unsupported
        && is_archive_container(path)
    {
        // A ZIP is native content on many systems (arcade sets must stay
        // zipped), so it is never "unsupported"; it falls through to the
        // system / not-confirmed reasons below.
        let is_zip = path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| x.eq_ignore_ascii_case("zip"));
        if !is_zip {
            return Reason::UnsupportedArchive;
        }
    }
    // A recorded system that does not use this file's format at all (a ZIP of
    // BBC disk images, an Atari 5200 `.a52` filed under Game Gear) cannot be
    // started as it is stored. Saying "cannot tell which game" would send the
    // person to identity review for nothing (census 2026-11-10).
    if let Some(system) = hint.and_then(archivefs_core::canonical_platform_for_alias)
        && !extension.is_empty()
        && !focused.is_some_and(|path| {
            // A ZIP of one BBC disc is what beebjit's route starts.
            crate::emulator_setup::archive_member::is_bbc_disc(path, system)
        })
        && !archivefs_core::launch::unverified_media::platform_lists_extension(system, &extension)
        && !has_other_identity_route(system, &extension)
        && report.is_none_or(|r| r.format == IdentityImageFormat::Unsupported)
    {
        return if archive {
            Reason::UnsupportedArchive
        } else {
            Reason::UnsupportedFormat(archivefs_core::platform::display_name_for(system))
        };
    }
    if !platform_known {
        return system_missing;
    }
    Reason::NotConfirmed
}

/// The only case in which MAME is asked about a folder: a catalogued Arcade
/// set directory AND a configured MAME. Any other game yields `None`, so the
/// probe never runs and identity/set resolutions are never overwritten.
fn arcade_probe_target<'a>(
    focused: Option<&'a Path>,
    is_arcade_set_directory: &dyn Fn(&Path) -> bool,
    executable: Option<&'a Path>,
) -> Option<(&'a Path, &'a Path)> {
    let path = focused.filter(|path| is_arcade_set_directory(path))?;
    Some((path, executable?))
}

/// A catalogued arcade set folder, or a ZIP the library files under Arcade.
/// Any other ZIP is never handed to MAME.
fn is_arcade_set_path(
    path: &Path,
    is_set_directory: &dyn Fn(&Path) -> bool,
    platform_hint: &dyn Fn(&Path) -> Option<String>,
) -> bool {
    is_set_directory(path)
        || (path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
            && platform_hint(path).as_deref() == Some("Arcade"))
}

/// Says precisely what is missing for the MAME route when RetroArch refused an
/// extracted arcade set and no MAME candidate exists. Wording only: nothing is
/// unblocked and no candidate is added.
fn refine_arcade_set_blocker(
    plan: &mut archivefs_core::launch::LaunchPlan,
    mame_configured: bool,
    held: Option<&str>,
) {
    use archivefs_core::launch::{LaunchBlockerKind, LaunchReadiness, LaunchTarget};
    let mame = plan.candidates.iter().find(|candidate| {
        matches!(
            candidate.target,
            LaunchTarget::Standalone {
                adapter_id: "mame",
                ..
            }
        )
    });
    let advice = match mame {
        Some(mame) if mame.readiness != LaunchReadiness::Blocked => return,
        Some(mame) => format!(
            "MAME is set up but cannot start this set yet: {}.",
            mame.blockers
                .first()
                .map_or("see its readiness details", |blocker| blocker.detail.as_str())
        ),
        // Two different MAME programs named: say that, never "choose one".
        None if held.is_some() => held.unwrap_or_default().to_string(),
        None if !mame_configured => {
            "Choose the MAME program in Emulator Setup to play this copy.".to_string()
        }
        None => "MAME is set up, but this set has no current verified MAME record yet; run the MAME check for this folder first.".to_string(),
    };
    for candidate in &mut plan.candidates {
        if !matches!(candidate.target, LaunchTarget::RetroArchCore { .. }) {
            continue;
        }
        if let Some(words) = held
            && candidate
                .blockers
                .iter()
                .any(|blocker| blocker.kind == LaunchBlockerKind::RetroArchArcadeSetNeedsArchive)
        {
            candidate
                .warnings
                .push(archivefs_core::launch::LaunchWarning::new(
                    archivefs_core::launch::LaunchWarningKind::ProgramNamedTwice,
                    words,
                ));
        }
        for blocker in &mut candidate.blockers {
            if blocker.kind == LaunchBlockerKind::RetroArchArcadeSetNeedsArchive {
                blocker.detail = format!("{} {advice}", blocker.detail);
            }
        }
    }
}

/// Points `content` at the MAME logical set the persisted DAT join resolved.
/// The join says which set this is, not what shape it has: an extracted set
/// directory keeps the `ExtractedArcadeSet` shape, so RetroArch cores (which
/// cannot load a directory) are refused with the true reason instead of being
/// shown as Ready.
fn apply_mame_set_content(
    content: &mut archivefs_core::launch::LaunchContentRef,
    focused: Option<&Path>,
) {
    content.resolved_path = focused.map(Path::to_path_buf);
    if focused.is_some_and(
        |path| matches!(media_checks::facts(path), Checked::Known(Some(facts)) if facts.is_dir),
    ) {
        content.kind = Some(archivefs_core::launch::LaunchContentKind::ExtractedArcadeSet);
    }
    content.container = Some(archivefs_core::launch::LaunchContainerKind::PlainFile);
    content.requires_mount = false;
    content.provenance = "verified MAME logical-set directory from the persisted DAT join".into();
}

/// Why a BBC Micro disc may start in beebjit, if it may. A canonical BBC
/// identity that was already resolved before the unverified lane (from the
/// saved identity report) is itself verification; the lane's own basis
/// applies otherwise.
fn bbc_route_basis(
    identity_unverified: Option<crate::emulator_setup::unverified_media::SystemBasis>,
    identity_status: &archivefs_core::launch::CanonicalIdentityStatus,
    path: &std::path::Path,
) -> Option<crate::emulator_setup::unverified_media::SystemBasis> {
    let archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved) = identity_status
    else {
        return None;
    };
    (resolved.platform_id == archivefs_core::launch::beebjit::PLATFORM_ID
        && archivefs_core::launch::beebjit::is_candidate_path(path))
    .then(|| {
        identity_unverified
            .unwrap_or(crate::emulator_setup::unverified_media::SystemBasis::Verified)
    })
}

/// The Xenia folders and program a launch may use, and what is in them now:
/// the standard profile folder of `data_home` when Xenia has made it, every
/// folder a Cheats & Mods scan already found, and the program chosen in Set
/// up emulator. Reads metadata of those paths only.
pub(crate) fn xenia_launch_discovery(
    scanned: &XeniaProfilesState,
    chosen_executable: Option<&std::path::Path>,
    data_home: Option<&std::path::Path>,
) -> (
    archivefs_core::patch_manager::XeniaProfileDiscoveryRoots,
    archivefs_core::patch_manager::XeniaProfileDiscovery,
) {
    let explicit = match scanned {
        XeniaProfilesState::Ready(discovery) => discovery
            .profiles
            .iter()
            .map(|profile| profile.configuration_path.clone())
            .collect(),
        XeniaProfilesState::NotScanned => Vec::new(),
    };
    let roots = archivefs_core::patch_manager::XeniaProfileDiscoveryRoots {
        explicit_configuration_roots: explicit,
        chosen_executable: chosen_executable.map(std::path::Path::to_path_buf),
    }
    .with_standard_profile(data_home);
    let discovery = archivefs_core::patch_manager::discover_xenia_profiles(&roots);
    (roots, discovery)
}

#[cfg(all(test, unix))]
mod xenia_launch_discovery_tests {
    use super::xenia_launch_discovery;
    use crate::emulator_setup::XeniaProfilesState;
    use archivefs_core::patch_manager::resolve_xenia_launch_binding_with;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_never_started_xenia_has_no_profile_and_nothing_is_made() {
        let home = tempfile::tempdir().unwrap();
        let (roots, discovery) =
            xenia_launch_discovery(&XeniaProfilesState::NotScanned, None, Some(home.path()));
        assert!(roots.explicit_configuration_roots.is_empty());
        assert!(discovery.profiles.is_empty());
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_standard_profile_and_the_chosen_appimage_give_a_launch_binding() {
        let home = tempfile::tempdir().unwrap();
        let data_home = home.path().canonicalize().unwrap();
        let profile = data_home.join("Xenia");
        std::fs::create_dir(&profile).unwrap();
        std::fs::write(profile.join("xenia-canary.config.toml"), b"").unwrap();
        let appimage = data_home.join("Xenia.AppImage");
        std::fs::write(&appimage, b"\x7fELF\x02\x01\x01\x00 not a real program").unwrap();
        std::fs::set_permissions(&appimage, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Found without any scan and without typing a folder anywhere.
        let (roots, discovery) = xenia_launch_discovery(
            &XeniaProfilesState::NotScanned,
            Some(&appimage),
            Some(&data_home),
        );
        assert_eq!(roots.explicit_configuration_roots, vec![profile.clone()]);
        assert_eq!(roots.chosen_executable.as_deref(), Some(appimage.as_path()));
        assert_eq!(discovery.profiles.len(), 1);
        assert!(discovery.profiles[0].eligible);
        let binding = resolve_xenia_launch_binding_with(
            &discovery.profiles[0],
            roots.chosen_executable.as_deref(),
        )
        .unwrap();
        assert_eq!(binding.executable, appimage);

        // Without a chosen program the profile is found but cannot start.
        let (roots, discovery) =
            xenia_launch_discovery(&XeniaProfilesState::NotScanned, None, Some(&data_home));
        assert!(
            resolve_xenia_launch_binding_with(
                &discovery.profiles[0],
                roots.chosen_executable.as_deref()
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod identity_reason_tests {
    use super::identity_unknown_reason;
    use crate::launch_readiness_page::IdentityUnknownReason as R;
    use archivefs_core::game_identity::{
        GameIdentityReport, IdentityImageFormat, IdentityPlatform,
    };
    use std::path::Path;

    fn report(platform: IdentityPlatform, format: IdentityImageFormat) -> GameIdentityReport {
        GameIdentityReport {
            archive_path: "x".into(),
            platform,
            format,
            evidence: Vec::new(),
            warnings: Vec::new(),
            bytes_read: 0,
            archive_members_inspected: 0,
            metadata_paths_inspected: 0,
            nested_container_depth: 0,
            complete: true,
        }
    }

    fn unsupported(platform: IdentityPlatform) -> GameIdentityReport {
        report(platform, IdentityImageFormat::Unsupported)
    }

    #[test]
    fn non_zip_archive_is_unsupported() {
        let r = unsupported(IdentityPlatform::Other);
        assert_eq!(
            identity_unknown_reason(Some(Path::new("/g/a.7z")), Some(&r), Some(None)),
            R::UnsupportedArchive
        );
        assert_eq!(
            identity_unknown_reason(Some(Path::new("/g/a.rar")), Some(&r), Some(Some("GBA"))),
            R::UnsupportedArchive
        );
    }

    #[test]
    fn failed_or_ambiguous_cartridge_zip_is_never_called_unsupported() {
        // Platform known via the record hint, report still at Unsupported.
        let r = unsupported(IdentityPlatform::Other);
        assert_eq!(
            identity_unknown_reason(
                Some(Path::new("/g/a.zip")),
                Some(&r),
                Some(Some("Game Boy Advance"))
            ),
            R::NotConfirmed
        );
        // Platform known via the report.
        let r = unsupported(IdentityPlatform::GameBoyAdvance);
        assert_eq!(
            identity_unknown_reason(Some(Path::new("/g/a.zip")), Some(&r), Some(None)),
            R::NotConfirmed
        );
    }

    #[test]
    fn zip_without_platform_is_choose_system() {
        let r = unsupported(IdentityPlatform::Other);
        assert_eq!(
            identity_unknown_reason(Some(Path::new("/g/a.zip")), Some(&r), Some(None)),
            R::SystemNotChosen
        );
    }

    #[test]
    fn zip_on_a_platform_without_an_identity_variant_is_never_unsupported() {
        // NeoGeo has its own MAME-join route, so it is never called
        // "no identity check"; Sharp X68000 has no route at all.
        let r = unsupported(IdentityPlatform::Other);
        let reason_for = |hint| {
            identity_unknown_reason(Some(Path::new("/g/kof98.zip")), Some(&r), Some(Some(hint)))
        };
        assert_eq!(reason_for("NeoGeo"), R::NotConfirmed);
        assert_eq!(
            reason_for("Sharp X68000"),
            R::NoIdentityCheck("Sharp X68000")
        );
    }

    #[test]
    fn no_live_record_never_claims_system_not_chosen() {
        let r = unsupported(IdentityPlatform::Other);
        assert_eq!(
            identity_unknown_reason(Some(Path::new("/g/a.zip")), Some(&r), None),
            R::NotConfirmed
        );
        assert_eq!(
            identity_unknown_reason(Some(Path::new("/g/a.bin")), None, None),
            R::NotConfirmed
        );
    }

    #[test]
    fn no_platform_anywhere_means_choose_system() {
        let r = unsupported(IdentityPlatform::Other);
        assert_eq!(
            identity_unknown_reason(Some(Path::new("/g/a.bin")), Some(&r), Some(None)),
            R::SystemNotChosen
        );
        assert_eq!(
            identity_unknown_reason(
                Some(Path::new("/g/a.bin")),
                None,
                Some(Some("not a platform"))
            ),
            R::SystemNotChosen
        );
    }

    #[test]
    fn known_platform_without_confirmation_is_not_confirmed() {
        let r = report(IdentityPlatform::Other, IdentityImageFormat::Deferred);
        assert_eq!(
            identity_unknown_reason(
                Some(Path::new("/g/a.gba")),
                Some(&r),
                Some(Some("Game Boy Advance"))
            ),
            R::NotConfirmed
        );
        let known = report(IdentityPlatform::PlayStation, IdentityImageFormat::Deferred);
        assert_eq!(
            identity_unknown_reason(Some(Path::new("/g/a.bin")), Some(&known), Some(None)),
            R::NotConfirmed
        );
    }

    fn reason(path: &str, platform: IdentityPlatform, hint: Option<&str>) -> R {
        let r = unsupported(platform);
        identity_unknown_reason(Some(Path::new(path)), Some(&r), Some(hint))
    }

    #[test]
    fn systems_without_an_identity_check_get_the_truthful_reason_first() {
        let other = IdentityPlatform::Other;
        for (path, hint, name) in [
            ("/g/game.zip", "Sharp X68000", "Sharp X68000"),
            ("/g/game.7z", "Sharp X68000", "Sharp X68000"),
            ("/g/game.7z", "NEC PC-8801", "NEC PC-8801"),
            ("/g/game.tap", "ZX Spectrum", "ZX Spectrum"),
            ("/g/game.zip", "MSX", "MSX"),
            ("/g/game.rom", "MSX2", "MSX2"),
            ("/g/game.zip", "NEC PC-9801", "NEC PC-9801"),
            ("/g/game.ssd", "BBC Micro", "BBC Micro"),
            ("/g/game.adf", "Acorn Archimedes", "Acorn Archimedes"),
        ] {
            assert_eq!(
                reason(path, other, Some(hint)),
                R::NoIdentityCheck(name),
                "{path}"
            );
        }
    }

    /// Systems that are meant to stay unsupported for now. If one gains an
    /// `IdentityPlatform` this fails loudly: prune it here and add the new
    /// platform's own format tests (the reason logic itself is derived).
    #[test]
    fn systems_meant_to_stay_unsupported_have_no_identity_platform() {
        for id in [
            "Sharp X68000",
            "NEC PC-8801",
            "PC-98",
            "NEC PC-9801",
            "MSX",
            "MSX2",
            "BBC Micro",
            "Acorn Archimedes",
            "Acorn Electron",
            "ZX Spectrum",
        ] {
            assert_eq!(
                IdentityPlatform::from_catalogue(Some(id)),
                IdentityPlatform::Other,
                "{id} now has an IdentityPlatform: update this list and add format tests"
            );
        }
    }

    /// Merge-order independent: for any system, `NoIdentityCheck` holds exactly
    /// when the facts say so (no `IdentityPlatform`, no launch platform id, no
    /// other identity route), and a system with an `IdentityPlatform` never
    /// gets it - whichever cartridge-family changes have landed.
    #[test]
    fn no_identity_check_is_exactly_what_the_platform_facts_say() {
        use archivefs_core::launch::evidence_bridge::launch_platform_id;
        for id in [
            "Sharp X68000",
            "NEC PC-8801",
            "NEC PC-9801",
            "PC-98",
            "MSX",
            "MSX2",
            "BBC Micro",
            "Acorn Archimedes",
            "Acorn Electron",
            "ZX Spectrum",
            "PC Engine",
            "TurboGrafx-16",
            "PC Engine CD",
            "MasterSystem",
            "GameGear",
            "Sega 32X",
            "ColecoVision",
            "Atari2600",
            "Atari5200",
            "Atari7800",
            "Atari Lynx",
            "AtariST",
            "MegaDrive",
            "SNES",
            "NES",
            "GBA",
            "Amiga",
            "NeoGeo",
            "Nintendo DS",
            "DOS",
            "WiiU",
            "Arcade",
            "Amstrad CPC",
            "Oric",
        ] {
            let identity = IdentityPlatform::from_catalogue(Some(id));
            let has_route = archivefs_core::canonical_platform_for_alias(id)
                .is_some_and(|c| super::has_other_identity_route(c, "xyz"));
            let expected = identity == IdentityPlatform::Other
                && launch_platform_id(identity).is_none()
                && archivefs_core::canonical_platform_for_alias(id).is_some()
                && !has_route;
            let got = reason("/g/game.xyz", IdentityPlatform::Other, Some(id));
            assert_eq!(
                matches!(got, R::NoIdentityCheck(_)),
                expected,
                "{id}: {got:?}"
            );
            if identity != IdentityPlatform::Other {
                assert!(!matches!(got, R::NoIdentityCheck(_)), "{id}");
            }
        }
    }

    #[test]
    fn archives_of_a_platform_with_an_identity_check_keep_the_extract_advice() {
        assert_eq!(
            reason("/g/game.7z", IdentityPlatform::Atari2600, None),
            R::UnsupportedArchive
        );
        assert_eq!(
            reason("/g/game.7z", IdentityPlatform::GameBoyAdvance, None),
            R::UnsupportedArchive
        );
        assert_eq!(
            reason("/g/game.7z", IdentityPlatform::Other, Some("NEC PC-8801")),
            R::NoIdentityCheck("NEC PC-8801")
        );
        assert_eq!(
            reason("/g/game.zip", IdentityPlatform::Atari2600, None),
            R::NotConfirmed
        );
    }

    #[test]
    fn zx_snapshot_route_other_routes_and_supported_platforms_are_unaffected() {
        let other = IdentityPlatform::Other;
        assert_eq!(
            reason("/g/a.z80", other, Some("ZX Spectrum")),
            R::NotConfirmed
        );
        for hint in ["NeoGeo", "Nintendo DS", "DOS", "WiiU"] {
            assert_eq!(
                reason("/g/a.zip", other, Some(hint)),
                R::NotConfirmed,
                "{hint}"
            );
        }
        assert_eq!(
            reason("/g/a.zip", IdentityPlatform::GameBoyAdvance, None),
            R::NotConfirmed
        );
        assert_eq!(reason("/g/a.7z", other, Some("GBA")), R::UnsupportedArchive);
        assert_eq!(reason("/g/a.zip", other, None), R::SystemNotChosen);
    }

    #[test]
    fn a_format_the_recorded_system_never_uses_is_unsupported_not_unconfirmed() {
        // Census 2026-11-10: zipped BBC/Electron/Archimedes disk images and
        // an Atari 5200 `.a52` filed under Game Gear read "cannot tell which
        // game", sending the person to identity review for nothing.
        let other = IdentityPlatform::Other;
        // Systems with no identity check say so first.
        for hint in ["BBC Micro", "Acorn Electron", "Acorn Archimedes"] {
            assert!(
                matches!(reason("/g/a.zip", other, Some(hint)), R::NoIdentityCheck(_)),
                "{hint}"
            );
        }
        // A system with a check that never reads this archive.
        assert_eq!(
            reason(
                "/g/a.zip",
                IdentityPlatform::Ngpc,
                Some("Neo Geo Pocket Color")
            ),
            R::NotConfirmed
        );
        assert_eq!(
            reason("/g/Ms. Pac-Man (USA).a52", other, Some("GameGear")),
            R::UnsupportedFormat("Sega Game Gear")
        );
        // Formats the system lists, and systems with another identity route,
        // are unaffected.
        assert!(matches!(
            reason("/g/a.ssd", other, Some("BBC Micro")),
            R::NoIdentityCheck(_)
        ));
        assert_eq!(
            reason("/g/a.zip", other, Some("AmigaCD32")),
            R::NotConfirmed
        );
    }

    #[test]
    fn amiga_hdf_and_ipf_route_to_the_honest_amiga_reasons() {
        let amiga = IdentityPlatform::Amiga;
        // Since 2026-11-11 neither is refused up front: a hard-disk image
        // starts from a private working copy, an IPF when the CAPS/SPS plugin
        // is present (checked at launch).
        assert_eq!(reason("/g/a.hdf", amiga, None), R::NotConfirmed);
        assert_eq!(reason("/g/a.IPF", amiga, None), R::NotConfirmed);
        assert_ne!(
            reason("/g/a.hdf", IdentityPlatform::Other, Some("Amiga")),
            R::AmigaHardDisk
        );
        assert_eq!(reason("/g/a.adf", amiga, None), R::NotConfirmed);
    }

    #[test]
    fn loose_files_a_cartridge_identity_check_does_not_read_are_an_unsupported_format() {
        for (path, platform, name) in [
            ("/g/a.bin", IdentityPlatform::Atari5200, "Atari 5200"),
            ("/g/a.rom", IdentityPlatform::Atari7800, "Atari 7800"),
            ("/g/a.bin", IdentityPlatform::AtariLynx, "Atari Lynx"),
        ] {
            assert_eq!(
                reason(path, platform, None),
                R::UnsupportedFormat(name),
                "{path}"
            );
        }
        // Atari 2600 is the exception: its loose .bin/.rom/.a26 are read by the
        // identity check, so none of them is an unsupported format.
        for path in ["/g/a.a26", "/g/a.bin", "/g/a.rom"] {
            assert_eq!(
                reason(path, IdentityPlatform::Atari2600, None),
                R::NotConfirmed,
                "{path}"
            );
        }
    }

    #[test]
    fn vita_and_other_routed_systems_are_never_called_unsupported() {
        for hint in ["PlayStation Vita", "NeoGeo", "Nintendo DS", "DOS"] {
            assert_eq!(
                reason("/g/title.vpk", IdentityPlatform::Other, Some(hint)),
                R::NotConfirmed,
                "{hint}"
            );
        }
    }

    #[test]
    fn loose_rom_probe_covers_every_accepted_extension() {
        use archivefs_core::game_identity::supported_loose_rom_format;
        let mut exts: Vec<String> = ["vboy"].iter().map(|e| e.to_string()).collect();
        let alnum: Vec<char> = ('a'..='z').chain('0'..='9').collect();
        for &a in &alnum {
            exts.push(a.to_string());
            for &b in &alnum {
                exts.push(format!("{a}{b}"));
                for &c in &alnum {
                    exts.push(format!("{a}{b}{c}"));
                }
            }
        }
        for alias in [
            "MegaDrive",
            "SNES",
            "NES",
            "Game Boy",
            "Game Boy Color",
            "GBA",
            "Virtual Boy",
            "Pokemon Mini",
            "Watara Supervision",
            "N64",
            "Atari2600",
            "Atari5200",
            "Atari7800",
            "Atari 8-bit",
            "Atari Lynx",
            "Atari Jaguar",
            "Neo Geo Pocket",
            "Neo Geo Pocket Color",
            "MasterSystem",
            "GameGear",
            "Sega 32X",
            "ColecoVision",
            "TurboGrafx-16",
            "PC Engine",
        ] {
            let platform = IdentityPlatform::from_catalogue(Some(alias));
            if platform == IdentityPlatform::Other {
                continue;
            }
            let accepts = exts.iter().any(|e| {
                supported_loose_rom_format(Path::new(&format!("x.{e}")), platform).is_some()
            });
            assert_eq!(super::is_loose_rom_platform(platform), accepts, "{alias}");
        }
    }
}

#[cfg(test)]
mod arcade_set_shape_tests {
    use super::*;
    use archivefs_core::launch::{LaunchContentKind, LaunchContentRef};

    fn unresolved() -> LaunchContentRef {
        LaunchContentRef {
            kind: None,
            container: None,
            resolved_path: None,
            requires_mount: false,
            provenance: "placeholder".into(),
        }
    }

    fn arcade_plan(mame_blocker: Option<&str>) -> archivefs_core::launch::LaunchPlan {
        use archivefs_core::emulator_environment::retroarch::{
            ProfileKind, ProfileRef, ProfileScope,
        };
        use archivefs_core::launch::{
            CandidatePreference, FirmwareReadiness, LaunchBlocker, LaunchBlockerKind,
            LaunchCandidate, LaunchPlan, LaunchReadiness, LaunchTarget,
        };
        let content = LaunchContentRef {
            kind: Some(LaunchContentKind::ExtractedArcadeSet),
            container: None,
            resolved_path: None,
            requires_mount: false,
            provenance: String::new(),
        };
        let mut candidates = vec![LaunchCandidate {
            target: LaunchTarget::RetroArchCore {
                profile: ProfileRef {
                    profile_kind: ProfileKind::Native,
                    scope: ProfileScope::User,
                },
                core_stem: "fbneo".into(),
                platform_id: "Arcade",
            },
            content: content.clone(),
            firmware: FirmwareReadiness::NotRequired,
            blockers: vec![LaunchBlocker::new(
                LaunchBlockerKind::RetroArchArcadeSetNeedsArchive,
                "base.",
            )],
            warnings: Vec::new(),
            readiness: LaunchReadiness::Blocked,
            preference: CandidatePreference::Undetermined,
        }];
        if let Some(detail) = mame_blocker {
            candidates.push(LaunchCandidate {
                target: LaunchTarget::Standalone {
                    adapter_id: "mame",
                    profile_id: "mame".into(),
                    profile_path: None,
                },
                content,
                firmware: FirmwareReadiness::NotRequired,
                blockers: vec![LaunchBlocker::new(
                    LaunchBlockerKind::MameSetVerdictUnavailable,
                    detail,
                )],
                warnings: Vec::new(),
                readiness: LaunchReadiness::Blocked,
                preference: CandidatePreference::Undetermined,
            });
        }
        LaunchPlan {
            platform_id: Some("Arcade".into()),
            game_key: Some("19xx".into()),
            summary: Default::default(),
            candidates,
            media_topology: None,
        }
    }

    #[test]
    fn only_a_catalogued_arcade_set_directory_is_ever_probed() {
        let exe = Path::new("/usr/bin/mame");
        let arcade = Path::new("/lib/arcade/pacman");
        let is_arcade = |p: &Path| p == arcade;
        assert_eq!(
            arcade_probe_target(Some(arcade), &is_arcade, Some(exe)),
            Some((arcade, exe))
        );
        // ScummVM / DOS / PS3 / any other folder: no probe at all.
        for other in ["/lib/scummvm/monkey", "/lib/dos/doom", "/lib/ps3/game"] {
            assert_eq!(
                arcade_probe_target(Some(Path::new(other)), &is_arcade, Some(exe)),
                None
            );
        }
        assert_eq!(arcade_probe_target(None, &is_arcade, Some(exe)), None);
        // No MAME configured: nothing to ask.
        assert_eq!(arcade_probe_target(Some(arcade), &is_arcade, None), None);
    }

    #[test]
    fn only_arcade_zips_and_set_folders_reach_mame() {
        let not_a_folder = |_: &Path| false;
        let hint = |platform: &'static str| move |_: &Path| Some(platform.to_string());
        let zip = Path::new("/lib/arcade/galaga.ZIP");
        assert!(is_arcade_set_path(zip, &not_a_folder, &hint("Arcade")));
        assert!(!is_arcade_set_path(zip, &not_a_folder, &hint("NES")));
        assert!(!is_arcade_set_path(zip, &not_a_folder, &|_| None));
        let chd = Path::new("/lib/arcade/game.chd");
        assert!(!is_arcade_set_path(chd, &not_a_folder, &hint("Arcade")));
        assert!(is_arcade_set_path(chd, &|_| true, &hint("NES")));
    }

    #[test]
    fn arcade_blocker_names_exactly_what_is_missing_for_mame() {
        let detail = |plan: &archivefs_core::launch::LaunchPlan| {
            plan.candidates[0].blockers[0].detail.clone()
        };
        let mut plan = arcade_plan(None);
        refine_arcade_set_blocker(&mut plan, false, None);
        assert!(detail(&plan).contains("Choose the MAME program in Emulator Setup"));
        let mut plan = arcade_plan(None);
        refine_arcade_set_blocker(&mut plan, true, None);
        assert!(detail(&plan).contains("no current verified MAME record"));
        assert!(!detail(&plan).contains("Emulator Setup"));
        let mut plan = arcade_plan(Some("needs a fresh audit"));
        refine_arcade_set_blocker(&mut plan, true, None);
        assert!(detail(&plan).contains("cannot start this set yet: needs a fresh audit"));
        // Two different programs named: the card says that (and never asks to
        // "choose the MAME program" when both are set).
        let mut plan = arcade_plan(None);
        refine_arcade_set_blocker(
            &mut plan,
            false,
            Some("MAME is set to two different programs"),
        );
        assert!(detail(&plan).contains("MAME is set to two different programs"));
        assert!(!detail(&plan).contains("Choose the MAME program"));
        // The card offers both ways as typed actions, and nothing else.
        let held = crate::gui_v2::launch_readiness_summary::held_choice(&plan)
            .expect("a card that asks which program");
        use crate::gui_v2::launch_readiness_summary::{ProgramSide, ReadinessAction};
        assert_eq!(
            held.fixes
                .iter()
                .map(|(action, _)| *action)
                .collect::<Vec<_>>(),
            [ProgramSide::Set, ProgramSide::Chosen].map(|side| ReadinessAction::UseProgram {
                emulator: "mame",
                side
            })
        );
        assert!(held.play_once.is_none());
    }

    #[test]
    fn joined_set_directory_keeps_the_extracted_arcade_set_shape() {
        let dir = std::env::temp_dir().join(format!("emuwiz-arcade-shape-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("19xx")).unwrap();
        std::fs::write(dir.join("19xx.zip"), b"zip").unwrap();

        let mut directory = unresolved();
        apply_mame_set_content(&mut directory, Some(&dir.join("19xx")));
        assert_eq!(directory.kind, Some(LaunchContentKind::ExtractedArcadeSet));
        assert_eq!(directory.resolved_path, Some(dir.join("19xx")));

        let mut archive = unresolved();
        apply_mame_set_content(&mut archive, Some(&dir.join("19xx.zip")));
        assert_eq!(archive.kind, None);

        let directory_kind = archivefs_core::ArchiveKind::ArcadeSetDirectory;
        assert!(crate::emulator_setup::catalogued_content_shape_ok(
            directory_kind,
            &dir.join("19xx")
        ));
        assert!(!crate::emulator_setup::catalogued_content_shape_ok(
            archivefs_core::ArchiveKind::DirectGameImage,
            &dir.join("19xx")
        ));
        assert!(crate::emulator_setup::catalogued_content_shape_ok(
            archivefs_core::ArchiveKind::DirectGameImage,
            &dir.join("19xx.zip")
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod bbc_route_tests {
    use super::bbc_route_basis;
    use crate::emulator_setup::unverified_media::SystemBasis;
    use archivefs_core::launch::{CanonicalIdentityStatus, ResolvedIdentity};
    use std::path::Path;

    fn resolved(platform: &str) -> CanonicalIdentityStatus {
        CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: platform.into(),
            game_key: "Chuckie Egg (1983)(A&F)".into(),
        })
    }

    /// Codex review on #602: a disc with a canonical BBC identity from its
    /// saved identity report never went through the unverified lane, so it
    /// had no lane basis and was offered no beebjit Play.
    #[test]
    fn an_already_identified_bbc_disc_still_starts_in_beebjit() {
        let bbc = archivefs_core::launch::beebjit::PLATFORM_ID;
        let disc = Path::new("/games/Chuckie Egg.ssd");
        assert_eq!(
            bbc_route_basis(None, &resolved(bbc), disc),
            Some(SystemBasis::Verified)
        );
        assert_eq!(
            bbc_route_basis(None, &resolved(bbc), Path::new("/games/Chuckie Egg.zip")),
            Some(SystemBasis::Verified)
        );
        // The lane's own basis is kept, so a try is still shown as a try.
        assert_eq!(
            bbc_route_basis(Some(SystemBasis::Trial), &resolved(bbc), disc),
            Some(SystemBasis::Trial)
        );
        // Nothing else reaches beebjit.
        assert_eq!(
            bbc_route_basis(None, &resolved("Acorn Electron"), disc),
            None
        );
        assert_eq!(
            bbc_route_basis(None, &CanonicalIdentityStatus::Unknown, disc),
            None
        );
        assert_eq!(
            bbc_route_basis(None, &resolved(bbc), Path::new("/games/Chuckie Egg.uef")),
            None
        );
    }
}

#[cfg(all(test, unix))]
mod xemu_profile_input_tests {
    use super::xemu_profile_inputs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_chosen_xemu_is_offered_to_ordinary_play() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let config = home.join(".local/share/xemu/xemu");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("xemu.toml"), "").unwrap();
        let program = home.join("xemu-kvm");
        std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let roots = archivefs_core::patch_manager::XemuProfileDiscoveryRoots {
            xdg_config_home: home.join(".config"),
            xdg_data_home: home.join(".local/share"),
            home,
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: vec![program.clone()],
            candidate_executables: Vec::new(),
            once: None,
            known_version_outputs: Default::default(),
            appimage_directory: None,
            path_override: Some(Vec::new()),
        };
        let (inputs, default_profile) = xemu_profile_inputs(&roots, Some(&program));
        let default_profile = default_profile.expect("the chosen program's setup is the default");
        assert!(
            inputs
                .iter()
                .any(|input| input.profile_id == default_profile && input.eligible)
        );
    }
}

/// Whether the game's system is PS2, from what the card itself goes by.
pub(crate) fn is_ps2_game(
    identity: &archivefs_core::launch::CanonicalIdentityStatus,
    report_platform: Option<archivefs_core::game_identity::IdentityPlatform>,
    hint: Option<&str>,
    record_platform: Option<&str>,
) -> bool {
    use archivefs_core::game_identity::IdentityPlatform;
    matches!(
        identity,
        archivefs_core::launch::CanonicalIdentityStatus::Resolved(resolved)
            if resolved.platform_id == "PS2"
    ) || report_platform == Some(IdentityPlatform::PlayStation2)
        || IdentityPlatform::from_catalogue(hint) == IdentityPlatform::PlayStation2
        || IdentityPlatform::from_catalogue(record_platform) == IdentityPlatform::PlayStation2
}

#[cfg(all(test, target_os = "linux"))]
#[path = "readiness_input_whdload_tests.rs"]
mod whdload_tests;

#[cfg(test)]
#[path = "readiness_input_arcade_tests.rs"]
mod arcade_check_tests;

#[cfg(test)]
#[path = "readiness_input_xemu_tests.rs"]
mod xemu_builder_tests;

#[cfg(test)]
#[path = "readiness_input_ps2_tests.rs"]
mod ps2_look_tests;

#[cfg(test)]
mod xemu_choice_tests {
    use super::{xemu_play_program, xemu_profile_inputs};
    use archivefs_core::emulator_install_choice::{Choice, set_in_memory_for_test};
    use std::path::{Path, PathBuf};

    /// Fake programs and settings in a scratch folder: xemu-kvm with the
    /// native settings, and the Flatpak's settings (never started).
    fn machine() -> (
        tempfile::TempDir,
        archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
        PathBuf,
    ) {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::TempDir::new().unwrap();
        let home = temp.path().join("home");
        let kvm = home.join("Applications/xemu-kvm");
        std::fs::create_dir_all(kvm.parent().unwrap()).unwrap();
        std::fs::write(&kvm, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&kvm, std::fs::Permissions::from_mode(0o755)).unwrap();
        for folder in [
            home.join(".local/share/xemu/xemu"),
            home.join(".var/app/app.xemu.xemu/data/xemu/xemu"),
        ] {
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("xemu.toml"), "").unwrap();
        }
        let roots = archivefs_core::patch_manager::XemuProfileDiscoveryRoots {
            xdg_config_home: home.join(".config"),
            xdg_data_home: home.join(".local/share"),
            home,
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            candidate_executables: Vec::new(),
            once: None,
            known_version_outputs: std::collections::BTreeMap::new(),
            appimage_directory: None,
            path_override: Some(Vec::new()),
        };
        (temp, roots, kvm)
    }

    /// Play's xemu program is the one chosen in Emulator Setup (none for a
    /// chosen Flatpak); the older program setting counts only with no
    /// choice.
    #[test]
    fn play_takes_the_program_chosen_in_emulator_setup() {
        let setting = Path::new("/opt/emuwiz-test/xemu");
        set_in_memory_for_test("xemu", None);
        assert_eq!(xemu_play_program(Some(setting)).as_deref(), Some(setting));
        set_in_memory_for_test(
            "xemu",
            Some(Choice::Path {
                path: "/home/p/Applications/xemu-kvm".into(),
            }),
        );
        assert_eq!(
            xemu_play_program(Some(setting)),
            Some(PathBuf::from("/home/p/Applications/xemu-kvm"))
        );
        set_in_memory_for_test(
            "xemu",
            Some(Choice::Flatpak {
                app_id: "app.xemu.xemu".into(),
            }),
        );
        assert_eq!(xemu_play_program(Some(setting)), None);
        set_in_memory_for_test("xemu", None);
    }

    /// A player who set an xemu program in the older program setting and
    /// never chose a copy in Emulator Setup keeps that xemu: the same
    /// program and settings folder Play used before choices were followed
    /// (every folder offered as before, the program's folder the default).
    /// Nothing is saved as a choice by itself.
    #[test]
    fn an_older_program_setting_without_a_choice_keeps_today_s_xemu() {
        let (_temp, roots, kvm) = machine();
        set_in_memory_for_test("xemu", None);
        let choices_before = archivefs_core::emulator_install_choice::all();
        assert!(choices_before.is_empty());
        let program = xemu_play_program(Some(kvm.as_path()));
        assert_eq!(program.as_deref(), Some(kvm.as_path()));
        // As xemu_launch_roots builds them for that program.
        let mut setting_roots = roots.clone();
        setting_roots.explicit_executables = vec![kvm.clone()];
        let (inputs, default) = xemu_profile_inputs(&setting_roots, program.as_deref());
        // The decision names the program's own settings folder; the other
        // folder stays choosable for one game but is never the default.
        assert_eq!(inputs.iter().filter(|input| input.eligible).count(), 2);
        assert_eq!(inputs.len(), 2);
        let default = default.expect("the program's settings folder");
        assert!(default.ends_with(".local/share/xemu/xemu"), "{default}");
        assert_eq!(
            archivefs_core::emulator_install_choice::all(),
            choices_before
        );
    }

    /// With a copy chosen, a settings folder no chosen copy starts is not
    /// offered to Play: a gone choice leaves nothing eligible (the card then
    /// holds the game with the reason), and the chosen program's folder is
    /// the one offered. With no choice the folders are offered as before.
    #[test]
    fn only_the_chosen_copy_s_settings_are_offered_to_play() {
        let (_temp, roots, kvm) = machine();
        let eligible = |roots: &archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
                        chosen: Option<&Path>| {
            let (inputs, default) = xemu_profile_inputs(roots, chosen);
            let ids: Vec<String> = inputs
                .into_iter()
                .filter(|input| input.eligible)
                .map(|input| input.profile_id)
                .collect();
            (ids, default)
        };
        set_in_memory_for_test("xemu", None);
        let (unchosen, _) = eligible(&roots, None);
        // Nothing chosen and one xemu program: it is the default; the
        // Flatpak's folder stays choosable for one game.
        assert_eq!(unchosen.len(), 2, "{unchosen:?}");

        let gone = PathBuf::from("/nonexistent/emuwiz-test/xemu-kvm");
        set_in_memory_for_test("xemu", Some(Choice::Path { path: gone.clone() }));
        let mut gone_roots = roots.clone();
        gone_roots.explicit_executables = vec![gone.clone()];
        let (offered, default) = eligible(&gone_roots, Some(gone.as_path()));
        // A gone installation choice: nothing is offered in its place.
        assert!(offered.is_empty(), "{offered:?}");
        assert_eq!(default, None);

        set_in_memory_for_test("xemu", Some(Choice::Path { path: kvm.clone() }));
        let mut kvm_roots = roots.clone();
        kvm_roots.explicit_executables = vec![kvm.clone()];
        let (offered, default) = eligible(&kvm_roots, Some(kvm.as_path()));
        set_in_memory_for_test("xemu", None);
        assert_eq!(offered.len(), 2, "{offered:?}");
        let default = default.expect("the chosen program's folder is the default");
        assert!(default.ends_with(".local/share/xemu/xemu"), "{default}");
    }

    /// A program set only in the older program setting is a choice too: when
    /// it cannot be started nothing else is offered in its place (before, the
    /// Flatpak's settings were still offered and Play started that xemu, with
    /// a different virtual hard drive and saves).
    #[test]
    fn an_older_setting_that_cannot_start_offers_no_other_xemu() {
        let (_temp, roots, _kvm) = machine();
        set_in_memory_for_test("xemu", None);
        let gone = PathBuf::from("/nonexistent/emuwiz-test/xemu-kvm");
        let mut gone_roots = roots.clone();
        gone_roots.explicit_executables = vec![gone.clone()];
        let (inputs, default) = xemu_profile_inputs(&gone_roots, Some(gone.as_path()));
        // Nothing is the default and nothing is offered in its place: the card
        // is held with the reason (Fix, Play once, Choose another).
        assert!(inputs.iter().all(|input| !input.eligible), "{inputs:?}");
        assert_eq!(default, None);
    }

    /// Nothing chosen and two xemus: no default, so Play asks; the Flatpak
    /// has no preference. With exactly one startable xemu it is the default.
    #[test]
    fn with_nothing_chosen_two_xemus_ask_and_one_is_used() {
        let (temp, roots, kvm) = machine();
        set_in_memory_for_test("xemu", None);
        // A Flatpak launcher that can start (set for this test, so every
        // computer gives the same answer): two xemus can start.
        let launcher = temp.path().join("bin/flatpak");
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        std::fs::write(&launcher, b"#!/bin/sh\nexit 0\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(Some(launcher));
        std::fs::create_dir_all(roots.home.join(".local/share/flatpak/app/app.xemu.xemu")).unwrap();
        let (inputs, default) = xemu_profile_inputs(&roots, None);
        let eligible = inputs.iter().filter(|input| input.eligible).count();
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(None);
        assert_eq!(eligible, 0, "two xemus and none chosen: asked, {inputs:?}");
        assert_eq!(default, None, "no default between two xemus");
        // A program that is set is the default, and it is the program's own
        // settings folder (this check always runs).
        let mut one = roots.clone();
        one.explicit_executables = vec![kvm];
        one.path_override = Some(Vec::new());
        let (inputs, default) = xemu_profile_inputs(&one, None);
        let default = default.expect("the set program is the default");
        assert!(
            inputs
                .iter()
                .any(|input| input.profile_id == default && input.eligible),
            "{inputs:?}"
        );
    }

    /// Owner rule: "Play once" with another xemu starts that one for this
    /// start only; the saved choice (here a program that has gone) stays as
    /// it is and is not what decides.
    #[test]
    fn a_one_time_xemu_is_the_one_offered_and_the_saved_choice_is_untouched() {
        let (temp, mut roots, kvm) = machine();
        let gone = temp.path().join("gone/xemu-kvm");
        set_in_memory_for_test(
            "xemu",
            Some(archivefs_core::emulator_install_choice::Choice::Path { path: gone.clone() }),
        );
        let before = format!("{:?}", archivefs_core::emulator_install_choice::get("xemu"));
        roots.explicit_executables = vec![gone];
        let (_, held) = xemu_profile_inputs(&roots, None);
        assert_eq!(held, None, "the chosen one is gone: Play holds");
        roots.once = Some(archivefs_core::patch_manager::XemuOnce::Program(kvm));
        let (inputs, default) = xemu_profile_inputs(&roots, None);
        assert!(default.is_some(), "the one-time xemu is used");
        assert!(inputs.iter().any(|input| input.eligible));
        assert_eq!(
            before,
            format!("{:?}", archivefs_core::emulator_install_choice::get("xemu")),
            "nothing saved"
        );
        set_in_memory_for_test("xemu", None);
    }

    /// Reviewer A R4: a remembered xemu whose settings folder is gone is not
    /// replaced by the one that is there.
    #[test]
    fn a_remembered_xemu_that_is_gone_is_not_replaced_by_another() {
        let mut inputs = vec![archivefs_core::launch::StandaloneProfileInput {
            adapter_id: "xemu",
            profile_id: "xemu:/there".into(),
            profile_path: None,
            eligible: true,
            firmware: archivefs_core::launch::FirmwareReadiness::NotRequired,
        }];
        let mut default = Some("xemu:/there".to_string());
        let gone = super::xemu_gone_remembered_holds(&mut inputs, &mut default, Some("xemu:/gone"));
        assert_eq!(gone.as_deref(), Some("/gone"));
        assert!(!inputs[0].eligible && default.is_none());
        // Remembered and still there, or nothing remembered: unchanged.
        let mut inputs = vec![inputs.remove(0)];
        inputs[0].eligible = true;
        let mut default = Some("xemu:/there".to_string());
        assert!(
            super::xemu_gone_remembered_holds(&mut inputs, &mut default, Some("xemu:/there"))
                .is_none()
        );
        assert!(super::xemu_gone_remembered_holds(&mut inputs, &mut default, None).is_none());
        assert!(inputs[0].eligible && default.is_some());
    }

    /// Reviewer A B2: a copy EmuWiz downloaded is one candidate more, never
    /// the person's choice: with a startable Flatpak beside it, Play asks and
    /// does not change by itself after the download.
    #[test]
    fn a_downloaded_copy_is_a_candidate_not_a_choice() {
        let (temp, roots, kvm) = machine();
        set_in_memory_for_test("xemu", None);
        let launcher = temp.path().join("bin/flatpak");
        std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        std::fs::write(&launcher, b"#!/bin/sh\nexit 0\n").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(Some(launcher));
        std::fs::create_dir_all(roots.home.join(".local/share/flatpak/app/app.xemu.xemu")).unwrap();
        let with_managed = super::xemu_roots_on(roots.clone(), None, vec![kvm]);
        assert!(
            with_managed.explicit_executables.is_empty(),
            "a managed copy is never an explicit choice"
        );
        let (_, default) = xemu_profile_inputs(&with_managed, None);
        archivefs_core::patch_manager::set_xemu_flatpak_launcher_for_test(None);
        assert_eq!(default, None, "two candidates: Play asks");
    }

    /// What every route says for one (older setting, saved choice) pair:
    /// Play's readiness default, Play from ZIP, and the copy the drive page
    /// and Cheat Finder follow. All four must name the same xemu.
    fn answers(
        roots: &archivefs_core::patch_manager::XemuProfileDiscoveryRoots,
        setting: Option<&Path>,
        choice: Option<&Path>,
    ) -> (Option<String>, Option<String>, Option<String>, usize) {
        set_in_memory_for_test(
            "xemu",
            choice.map(|path| Choice::Path {
                path: path.to_path_buf(),
            }),
        );
        let program = xemu_play_program(setting);
        let roots = super::xemu_roots_on(roots.clone(), program.as_deref(), Vec::new());
        let (inputs, default) = xemu_profile_inputs(&roots, program.as_deref());
        let eligible = inputs.iter().filter(|input| input.eligible).count();
        let zip = archivefs_core::launch::xemu_choice(&roots, None)
            .ok()
            .map(|one| one.profile_id);
        let copy = archivefs_core::launch::play_installation::xemu_chosen_copy(&roots)
            .and_then(Result::ok)
            .map(|profile| profile.profile_id);
        set_in_memory_for_test("xemu", None);
        (default, zip, copy, eligible)
    }

    /// Both stores filled and different: the choice made in Emulator Setup
    /// wins and the older setting never comes back over it, in Play, Play from
    /// ZIP and the pages that follow Play's copy; with only the older setting
    /// it counts as the choice; when the one that wins cannot start there is a
    /// refusal and no other xemu. (Owner rule 2026-12-22, point 8.)
    #[test]
    fn none_old_new_and_both_give_one_answer_everywhere() {
        let (_temp, roots, kvm) = machine();
        let gone = PathBuf::from("/nonexistent/emuwiz-test/xemu-kvm");
        let kvm = kvm.as_path();
        let native = |answer: &Option<String>| {
            answer
                .as_deref()
                .is_some_and(|id| id.ends_with(".local/share/xemu/xemu"))
        };

        // Only the older setting, startable: that xemu, everywhere.
        let (default, zip, copy, _) = answers(&roots, Some(kvm), None);
        assert!(
            native(&default) && default == zip && zip == copy,
            "{default:?} {zip:?} {copy:?}"
        );
        // Only the saved choice, startable: the same.
        let (default, zip, copy, _) = answers(&roots, None, Some(kvm));
        assert!(
            native(&default) && default == zip && zip == copy,
            "{default:?} {zip:?} {copy:?}"
        );
        // Both, different: the choice wins (it can start; the setting cannot).
        let (default, zip, copy, _) = answers(&roots, Some(&gone), Some(kvm));
        assert!(
            native(&default) && default == zip && zip == copy,
            "{default:?} {zip:?} {copy:?}"
        );
        // Both, different, the choice cannot start: a refusal in every route,
        // never the older setting and never the other xemu.
        let (default, zip, copy, eligible) = answers(&roots, Some(kvm), Some(&gone));
        assert_eq!((default, zip, copy, eligible), (None, None, None, 0));
        // Only an older setting that cannot start: a refusal too.
        let (default, zip, copy, eligible) = answers(&roots, Some(&gone), None);
        assert_eq!((default, zip, copy, eligible), (None, None, None, 0));
        // Nothing at all: no choice is invented; the routes agree.
        let (default, zip, copy, _) = answers(&roots, None, None);
        assert_eq!(default, zip, "{default:?} {zip:?}");
        assert_eq!(copy, None);
    }

    /// The card's button has something behind it: with the chosen program gone
    /// and one other xemu that can start, the other one is found by name and
    /// its words round-trip into the one-time choice; nothing is saved.
    #[test]
    fn the_button_names_the_one_other_xemu_that_can_start() {
        let (temp, roots, kvm) = machine();
        let gone = temp.path().join("gone/xemu-kvm");
        set_in_memory_for_test(
            "xemu",
            Some(archivefs_core::emulator_install_choice::Choice::Path { path: gone.clone() }),
        );
        let before = format!("{:?}", archivefs_core::emulator_install_choice::get("xemu"));
        let others =
            archivefs_core::launch::xemu_other_startables(&roots, Some(gone.as_path()), false);
        assert!(
            others.contains(&archivefs_core::patch_manager::XemuOnce::Program(
                kvm.clone()
            )),
            "{others:?}"
        );
        let said = crate::emulator_setup::chosen_copy::xemu_once_sentence(&others[..1], false);
        let (once, label) = crate::emulator_setup::chosen_copy::xemu_once_from(&said).unwrap();
        assert_eq!(others[0], once);
        assert!(label.starts_with("Play once using"), "{label}");
        assert_eq!(
            before,
            format!("{:?}", archivefs_core::emulator_install_choice::get("xemu")),
            "the choice is unchanged"
        );
        set_in_memory_for_test("xemu", None);
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "readiness_input_duckstation_held_tests.rs"]
mod duckstation_held_tests;
