//! DuckStation: which copy Play starts, from the same shared resolver and
//! the same narrowing Play's launch uses ([`narrow_for_play`]), so a page
//! asking here cannot name a different copy than Play starts.

use std::path::{Path, PathBuf};

use super::{
    FlatpakScope, PlayInstallation, PlayInstallationFacts, SaveFoldersState, display_name, gone,
    kind_of,
};
use crate::emulator_inventory::InventoryEmulator;
use crate::emulator_profile_resolver::desktop::default_desktop_directories;
use crate::emulator_profile_resolver::{
    DuckStationAdapter, EmulatorSelectionMode, ProfileLayout, ResolutionOutcome,
    load_selection_from, resolve_emulator_profile,
};
use crate::patch_manager::{
    DuckStationInstallationType, DuckStationLaunchBlockerKind, DuckStationProfileDiscovery,
    DuckStationProfileDiscoveryRoots, discover_duckstation_profiles,
    resolve_duckstation_native_launch_binding,
};

const EMULATOR: &str = "duckstation";

/// What Play says when the DuckStation the player chose can't be found (the
/// one sentence every page shows; Play composes it as
/// [`CHOSEN_GONE`] with the Emulator Setup pointer).
pub const CHOSEN_GONE_WHAT: &str = "the DuckStation you chose can't be found";
/// The whole sentence, as Play and every page say it.
pub const CHOSEN_GONE: &str =
    "The DuckStation you chose can't be found. Choose which DuckStation to use in Emulator Setup.";

/// Everything the resolver reads, gathered once. Play and the pages build it
/// the same way: the environment's roots, EmuWiz-managed AppImages and the
/// program and settings folder named in Emulator Setup as evidence.
#[derive(Debug, Clone)]
pub struct DuckStationPlayInputs {
    pub roots: DuckStationProfileDiscoveryRoots,
    pub desktop_directories: Vec<PathBuf>,
    /// The remembered AUTO / PREFERRED / FORCED choice; `None` when the
    /// settings folder is unavailable (then AUTO, and said so).
    pub selection_path: Option<PathBuf>,
}

impl DuckStationPlayInputs {
    /// `managed`: EmuWiz-managed AppImages; `program` and `folder`: Emulator
    /// Setup's older DuckStation program and settings-folder notes, which
    /// are evidence for the resolver, never an order.
    pub fn new(
        managed: &[PathBuf],
        program: Option<PathBuf>,
        folder: Option<PathBuf>,
    ) -> Result<Self, String> {
        let mut roots =
            DuckStationProfileDiscoveryRoots::from_environment().map_err(|e| e.to_string())?;
        roots.explicit_executables.extend(managed.iter().cloned());
        roots.explicit_executables.extend(program);
        roots.explicit_configuration_roots.extend(folder);
        let desktop_directories = default_desktop_directories(&roots.home, &roots.xdg_data_home);
        Ok(Self {
            roots,
            desktop_directories,
            selection_path: crate::emulator_profile_resolver::persist::default_selection_path()
                .ok(),
        })
    }

    /// [`Self::new`] with the managed AppImages and Emulator Setup's notes
    /// read from disk, as the GUI reads them.
    pub fn from_environment() -> Result<Self, String> {
        Self::new(
            &super::managed_appimages("DuckStation"),
            setup_note("duckstation_executable_override.txt"),
            setup_note("duckstation_configuration_folder_override.txt"),
        )
    }
}

/// One of Emulator Setup's path notes: the trimmed text of the file, if any.
fn setup_note(file_name: &str) -> Option<PathBuf> {
    let path = crate::app_dirs::config_path(file_name).ok()?;
    let contents = std::fs::read_to_string(path).ok()?;
    let trimmed = contents.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

/// The resolver's answer for Play and for every page.
#[derive(Debug, Clone)]
pub struct DuckStationResolution {
    /// The remembered AUTO / PREFERRED / FORCED choice (`Auto` when nothing
    /// is remembered, and when it could not be read).
    pub mode: EmulatorSelectionMode,
    /// Said beside the answer when the remembered choice could not be read.
    pub note: Option<String>,
    /// The remembered choice exists but cannot be read (or the folder it is
    /// kept in cannot be found). Play and the pages then start and name no
    /// copy: an automatic pick could replace the copy the player chose.
    pub choice_unreadable: bool,
    pub outcome: ResolutionOutcome,
}

/// The sentence for an unreadable remembered choice, on pages and in Play.
pub const CHOICE_UNREADABLE: &str = "Your DuckStation choice can't be read, so EmuWiz won't guess which DuckStation to use. Choose it again in Emulator Setup.";

/// The resolver's answer: the remembered mode, a note when it could not be
/// read, and the outcome. No remembered choice at all is AUTO; one that
/// cannot be read is never replaced by AUTO's pick ([`Self::choice_unreadable`]).
#[must_use]
pub fn resolve_for_play(inputs: &DuckStationPlayInputs) -> DuckStationResolution {
    let (mode, note, choice_unreadable) = match &inputs.selection_path {
        None => (
            EmulatorSelectionMode::Auto,
            Some("The settings folder is unavailable, so no remembered choice was read.".into()),
            true,
        ),
        Some(path) => match load_selection_from(path, InventoryEmulator::DuckStation) {
            Ok(mode) => (mode, None, false),
            Err(error) => (
                EmulatorSelectionMode::Auto,
                Some(format!(
                    "The remembered choice could not be read ({error}); showing the automatic answer. Nothing was changed."
                )),
                true,
            ),
        },
    };
    // Choosing a copy in Emulator Setup is how the player answers: that
    // choice hides every other copy from discovery, so nothing can be
    // substituted and the damaged file no longer stands in the way.
    let choice_unreadable =
        choice_unreadable && crate::emulator_install_choice::get("DuckStation").is_none();
    let adapter = DuckStationAdapter::new(inputs.roots.clone(), inputs.desktop_directories.clone());
    let outcome = resolve_emulator_profile(&adapter, &mode);
    DuckStationResolution {
        mode,
        note,
        choice_unreadable,
        outcome,
    }
}

/// Play's discovery narrowed to the pair the resolver authorised
/// (`program`, `settings`, `layout`): the roots Play's launch binding and
/// preflight use, and the profiles left (empty when Play cannot start
/// exactly that pair, or when nothing was authorised). Play and
/// [`duckstation_play_uses`] both go through here.
#[must_use]
pub fn narrow_for_play(
    roots: &DuckStationProfileDiscoveryRoots,
    authorised: Option<(&Path, &Path, ProfileLayout)>,
) -> (
    DuckStationProfileDiscoveryRoots,
    DuckStationProfileDiscovery,
) {
    let mut roots = roots.clone();
    if let Some((_, settings, layout)) = authorised {
        // Make discovery materialise the proven profile even where it would
        // not look by itself, so the binding and the preflight describe the
        // same pair.
        let list = if layout == ProfileLayout::Portable {
            &mut roots.portable_configuration_roots
        } else {
            &mut roots.explicit_configuration_roots
        };
        if !list.iter().any(|root| root == settings) {
            list.push(settings.to_path_buf());
        }
    }
    if let Some((program, _, _)) = authorised
        && roots
            .explicit_executables
            .iter()
            .any(|path| path == program)
    {
        // Discovery attaches every explicit program to the default profile
        // and then calls it ambiguous; the resolver already chose. Nor PATH,
        // nor the folder of EmuWiz's own AppImage ($APPIMAGE of this
        // process), may add a second program.
        roots.explicit_executables = vec![program.to_path_buf()];
        roots.path_override = Some(Vec::new());
        roots.appimage_directory = None;
    }
    let mut discovery = discover_duckstation_profiles(&roots);
    match authorised {
        Some((program, settings, _)) => discovery.profiles.retain(|profile| {
            profile.configuration_path == settings
                && resolve_duckstation_native_launch_binding(profile, &roots)
                    .is_ok_and(|binding| binding.executable == program)
        }),
        None => discovery.profiles.clear(),
    }
    (roots, discovery)
}

/// The DuckStation Play starts: the player's saved choice first, otherwise
/// what the resolver picks today, through [`narrow_for_play`]. Several
/// copies and nothing to choose between them is `Ambiguous`; anything Play
/// would refuse is `Gone`. Reads only; never starts DuckStation. Blocking
/// filesystem work: call from a worker.
#[must_use]
pub fn duckstation_play_uses(inputs: &DuckStationPlayInputs) -> PlayInstallation {
    let resolution = resolve_for_play(inputs);
    if resolution.choice_unreadable {
        return gone(EMULATOR, CHOICE_UNREADABLE);
    }
    let resolution = match &resolution.outcome {
        ResolutionOutcome::Resolved(resolution) => resolution,
        ResolutionOutcome::Ambiguous { .. } => {
            return PlayInstallation::Ambiguous {
                emulator: EMULATOR.into(),
                reason: "more than one DuckStation is set up and none is chosen in Emulator Setup"
                    .into(),
            };
        }
        // Includes a copy chosen in Emulator Setup that is gone: the other
        // copies are not offered in its place.
        ResolutionOutcome::NoInstallation { .. } => {
            return gone(EMULATOR, super::why_nothing_starts("DuckStation"));
        }
        ResolutionOutcome::NoUsableProfile { .. } => {
            return gone(
                EMULATOR,
                "DuckStation is installed but none of its settings folders can be used",
            );
        }
        ResolutionOutcome::Refused(_) => {
            return gone(
                EMULATOR,
                "the DuckStation you chose can't be used as it is set up",
            );
        }
    };
    let chosen = &resolution.profile;
    // A preferred copy that is gone: Play says so and offers another copy
    // for this once only when the player asks; the pages name none.
    if let crate::emulator_profile_resolver::PreferenceState::PreferredBypassed(_) =
        chosen.preference
    {
        return gone(EMULATOR, CHOSEN_GONE_WHAT);
    }
    let (roots, discovery) = narrow_for_play(
        &inputs.roots,
        Some((&chosen.executable, &chosen.profile_root, chosen.layout)),
    );
    match discovery.profiles.as_slice() {
        [profile] => facts(profile, &roots),
        [] => gone(
            EMULATOR,
            format!(
                "Play cannot start exactly {} with settings in {}",
                chosen.executable.display(),
                chosen.profile_root.display()
            ),
        ),
        _ => PlayInstallation::Ambiguous {
            emulator: EMULATOR.into(),
            reason: "more than one DuckStation settings folder matches the chosen copy".into(),
        },
    }
}

/// The game's candidate `profile_id`: the copy Play starts for it, which is
/// the resolver's pair (Play's launch candidates are built from the same
/// narrowed discovery). A candidate that is not that pair is `Gone`.
#[must_use]
pub(super) fn for_candidate(profile_id: &str) -> PlayInstallation {
    let inputs = match DuckStationPlayInputs::from_environment() {
        Ok(inputs) => inputs,
        Err(error) => return gone(EMULATOR, error),
    };
    match duckstation_play_uses(&inputs) {
        PlayInstallation::Exact(facts) if facts.profile_id != profile_id => gone(
            EMULATOR,
            format!("the DuckStation settings folder {profile_id} is not the one Play starts"),
        ),
        answer => answer,
    }
}

/// Every copy discovery finds (the choice does not hide any), for listing.
#[must_use]
pub(super) fn profile_ids() -> Vec<String> {
    DuckStationPlayInputs::from_environment()
        .map(|inputs| {
            discover_duckstation_profiles(&inputs.roots)
                .profiles
                .into_iter()
                .map(|profile| profile.profile_id)
                .collect()
        })
        .unwrap_or_default()
}

/// One copy by its profile id, as it is (for showing a copy that is not the
/// one Play starts).
#[must_use]
pub(super) fn by_profile(profile_id: &str) -> PlayInstallation {
    let inputs = match DuckStationPlayInputs::from_environment() {
        Ok(inputs) => inputs,
        Err(error) => return gone(EMULATOR, error),
    };
    let discovery = discover_duckstation_profiles(&inputs.roots);
    match discovery
        .profiles
        .iter()
        .find(|profile| profile.profile_id == profile_id)
    {
        Some(profile) => facts(profile, &inputs.roots),
        None => gone(
            EMULATOR,
            format!("the DuckStation settings folder {profile_id} is no longer there"),
        ),
    }
}

/// The answer for one profile Play would start, from its launch binding.
fn facts(
    profile: &crate::patch_manager::DuckStationProfile,
    roots: &DuckStationProfileDiscoveryRoots,
) -> PlayInstallation {
    let binding = match resolve_duckstation_native_launch_binding(profile, roots) {
        Ok(binding) => binding,
        Err(blocker) if blocker.kind == DuckStationLaunchBlockerKind::AmbiguousExecutable => {
            return PlayInstallation::Ambiguous {
                emulator: EMULATOR.into(),
                reason: blocker.detail,
            };
        }
        Err(blocker) => return gone(EMULATOR, blocker.detail),
    };
    let flatpak = profile.installation_type == DuckStationInstallationType::FlatpakUser;
    let kind = kind_of(
        &binding.installation,
        profile.installation_type == DuckStationInstallationType::Portable,
        flatpak.then_some(FlatpakScope::User),
    );
    PlayInstallation::Exact(Box::new(PlayInstallationFacts {
        emulator: EMULATOR.into(),
        profile_id: profile.profile_id.clone(),
        display_name: display_name(
            "DuckStation",
            "duckstation-qt",
            &kind,
            &binding.executable,
            &profile.configuration_path,
        ),
        kind,
        program: binding.executable,
        launch: binding.installation,
        settings_folder: profile.configuration_path.clone(),
        config_file: Some(profile.global_config_path.clone()),
        overrides: Vec::new(),
        save_folders: Vec::new(),
        save_folders_state: SaveFoldersState::Known,
        core: None,
        core_library: None,
        shared_with: Vec::new(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn roots(home: &Path) -> DuckStationProfileDiscoveryRoots {
        // No saved Setup choice from this machine reaches these tests. Test
        // choices are kept per thread (`emulator_install_choice`'s
        // TEST_CHOICES is thread-local), so no other test can change them
        // halfway through one of these.
        crate::emulator_install_choice::set_in_memory_for_test("DuckStation", None);
        DuckStationProfileDiscoveryRoots {
            home: home.join("home"),
            xdg_config_home: home.join("config"),
            xdg_data_home: home.join("data"),
            xdg_config_home_explicit: true,
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: BTreeMap::new(),
            appimage_directory: None,
            path_override: Some(Vec::new()),
        }
    }

    /// A portable AppImage in its own folder, with `portable.txt` and a
    /// `settings.ini` beside it, chosen as Emulator Setup records it.
    fn portable_copy(
        home: &Path,
        name: &str,
        roots: &mut DuckStationProfileDiscoveryRoots,
    ) -> (PathBuf, PathBuf) {
        let folder = home.join("home/Applications").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join("DuckStation.AppImage");
        std::fs::write(&program, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(folder.join("portable.txt"), b"").unwrap();
        std::fs::write(
            folder.join("settings.ini"),
            b"[Main]\nSetupWizardIncomplete = false\n",
        )
        .unwrap();
        roots.portable_configuration_roots.push(folder.clone());
        roots.explicit_executables.push(program.clone());
        (program, folder)
    }

    /// Of two portable copies, the narrowing keeps exactly the authorised
    /// one, and the answer names its own folder and settings file.
    #[test]
    fn the_narrowing_keeps_only_the_authorised_copy_and_names_its_folder() {
        let temp = tempfile::tempdir().unwrap();
        let mut roots = roots(temp.path());
        let (first, first_folder) = portable_copy(temp.path(), "First", &mut roots);
        let (_second, _) = portable_copy(temp.path(), "Second", &mut roots);
        let (narrowed, discovery) = narrow_for_play(
            &roots,
            Some((&first, &first_folder, ProfileLayout::Portable)),
        );
        let [profile] = discovery.profiles.as_slice() else {
            panic!("exactly the authorised copy: {:?}", discovery.profiles);
        };
        assert_eq!(profile.configuration_path, first_folder);
        let PlayInstallation::Exact(facts) = facts(profile, &narrowed) else {
            panic!("Play can start it");
        };
        assert_eq!(facts.program, first);
        assert_eq!(facts.settings_folder, first_folder);
        assert_eq!(facts.config_file, Some(first_folder.join("settings.ini")));
        assert_eq!(facts.kind, super::super::InstallKind::Portable);
    }

    /// Nothing authorised, or a pair Play cannot start exactly (a program
    /// with another copy's folder): no copy at all, never a substitute.
    #[test]
    fn nothing_authorised_or_a_mismatched_pair_leaves_no_copy() {
        let temp = tempfile::tempdir().unwrap();
        let mut roots = roots(temp.path());
        let (first, _) = portable_copy(temp.path(), "First", &mut roots);
        let (_, second_folder) = portable_copy(temp.path(), "Second", &mut roots);
        assert!(narrow_for_play(&roots, None).1.profiles.is_empty());
        let mismatched = narrow_for_play(
            &roots,
            Some((&first, &second_folder, ProfileLayout::Portable)),
        );
        assert!(mismatched.1.profiles.is_empty());
    }

    fn remember(at: &Path, mode: &str, program: &Path, folder: &Path) {
        use crate::emulator_profile_resolver::{CandidateIdentity, persist::remember_selection_to};
        let identity = CandidateIdentity {
            emulator: InventoryEmulator::DuckStation,
            executable: Some(program.to_path_buf()),
            profile_root: folder.to_path_buf(),
        };
        let mode = match mode {
            "preferred" => EmulatorSelectionMode::Preferred(identity),
            _ => EmulatorSelectionMode::Forced(identity),
        };
        remember_selection_to(at, InventoryEmulator::DuckStation, &mode).unwrap();
    }

    fn two_copies_remembering(
        mode: &str,
    ) -> (tempfile::TempDir, DuckStationPlayInputs, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let mut roots = roots(temp.path());
        let (_first, _) = portable_copy(temp.path(), "First", &mut roots);
        let (second, second_folder) = portable_copy(temp.path(), "Second", &mut roots);
        let selection = temp.path().join("selection.toml");
        remember(&selection, mode, &second, &second_folder);
        let inputs = DuckStationPlayInputs {
            roots,
            desktop_directories: Vec::new(),
            selection_path: Some(selection),
        };
        (temp, inputs, second, second_folder)
    }

    /// Two copies and a remembered choice (PREFERRED or FORCED): that copy,
    /// never the other; and once it is gone, no copy at all.
    #[test]
    fn a_remembered_choice_is_that_copy_and_never_the_other() {
        for mode in ["preferred", "forced"] {
            let (_temp, inputs, second, second_folder) = two_copies_remembering(mode);
            match duckstation_play_uses(&inputs) {
                PlayInstallation::Exact(facts) => {
                    assert_eq!(facts.program, second, "{mode}");
                    assert_eq!(facts.settings_folder, second_folder, "{mode}");
                }
                other => panic!("{mode}: expected the remembered copy, got {other:?}"),
            }
            std::fs::remove_dir_all(&second_folder).unwrap();
            assert!(
                matches!(
                    duckstation_play_uses(&inputs),
                    PlayInstallation::Gone { .. }
                ),
                "{mode}: the chosen copy is gone, the other is not offered instead"
            );
        }
    }

    /// A remembered choice that cannot be read is never replaced by the
    /// automatic pick, even with one copy; no remembered choice at all is
    /// the automatic pick (see `one_copy_and_nothing_remembered_is_that_copy`).
    #[test]
    fn an_unreadable_remembered_choice_names_no_copy() {
        let temp = tempfile::tempdir().unwrap();
        let mut roots = roots(temp.path());
        let _ = portable_copy(temp.path(), "Only", &mut roots);
        // A folder where the file should be cannot be read as one.
        let selection = temp.path().join("selection.toml");
        std::fs::create_dir(&selection).unwrap();
        let inputs = DuckStationPlayInputs {
            roots,
            desktop_directories: Vec::new(),
            selection_path: Some(selection),
        };
        assert!(resolve_for_play(&inputs).choice_unreadable);
        match duckstation_play_uses(&inputs) {
            PlayInstallation::Gone { what, .. } => assert_eq!(what, CHOICE_UNREADABLE),
            other => panic!("expected no copy, got {other:?}"),
        }
    }

    /// The way out: with the remembered choice still unreadable, the player
    /// chooses a copy in Emulator Setup, and Play uses exactly that copy.
    #[test]
    fn choosing_a_copy_in_setup_answers_an_unreadable_choice() {
        use crate::emulator_install_choice::{Choice, set_in_memory_for_test, test_guard};
        let _guard = test_guard();
        let temp = tempfile::tempdir().unwrap();
        let mut roots = roots(temp.path());
        let _ = portable_copy(temp.path(), "First", &mut roots);
        let (second, second_folder) = portable_copy(temp.path(), "Second", &mut roots);
        let selection = temp.path().join("selection.toml");
        std::fs::write(
            &selection,
            "[[emulator_selection]]\nthis is not a selection\n",
        )
        .unwrap();
        let inputs = DuckStationPlayInputs {
            roots,
            desktop_directories: Vec::new(),
            selection_path: Some(selection),
        };
        assert!(matches!(
            duckstation_play_uses(&inputs),
            PlayInstallation::Gone { .. }
        ));
        set_in_memory_for_test(
            "DuckStation",
            Some(Choice::Path {
                path: second.clone(),
            }),
        );
        let answer = duckstation_play_uses(&inputs);
        set_in_memory_for_test("DuckStation", None);
        match answer {
            PlayInstallation::Exact(facts) => {
                assert_eq!(facts.program, second);
                assert_eq!(facts.settings_folder, second_folder);
            }
            other => panic!("expected the copy chosen in Setup, got {other:?}"),
        }
    }

    /// The whole answer, as a page asks it: one copy set up and nothing
    /// remembered (AUTO) is that copy.
    #[test]
    fn one_copy_and_nothing_remembered_is_that_copy() {
        let temp = tempfile::tempdir().unwrap();
        let mut roots = roots(temp.path());
        let (program, folder) = portable_copy(temp.path(), "Only", &mut roots);
        let inputs = DuckStationPlayInputs {
            roots,
            desktop_directories: Vec::new(),
            selection_path: Some(temp.path().join("no-remembered-choice.json")),
        };
        match duckstation_play_uses(&inputs) {
            PlayInstallation::Exact(facts) => {
                assert_eq!(facts.program, program);
                assert_eq!(facts.settings_folder, folder);
            }
            other => panic!("expected that copy, got {other:?}"),
        }
    }
}
