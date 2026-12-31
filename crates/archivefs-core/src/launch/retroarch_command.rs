//! Read-only RetroArch command planning.
//!
//! This module turns one already-authorized RetroArch
//! [`LaunchCandidate`] and the already-inspected
//! [`RetroArchEnvironmentReport`] into argv-shaped data.  It never
//! re-discovers an installation, checks the live filesystem, mounts content,
//! writes a configuration file, constructs shell text, or starts a process.
//!
//! The environment report's public paths are intentionally display-safe.  A
//! lossy path cannot be converted back to the exact original path, so this
//! planner refuses it rather than guessing.  Valid UTF-8 paths (including
//! spaces, quotes, shell-looking characters, and Unicode) are carried as one
//! `OsString` argument each.
//!
//! # Flatpak RetroArch
//!
//! A Flatpak profile is started as `<flatpak> run [--filesystem=...]
//! org.libretro.RetroArch -L <core> <content>`, through the same
//! [`LaunchInstallation`]/[`VisibilityPlan`] machinery the standalone
//! adapters use. This was refused outright until 2026-12-04 because the
//! report held no program to start and a sandbox cannot see arbitrary host
//! paths. It is safe now because:
//!
//! - the program is the `flatpak` ELF binary discovery recorded from `PATH`
//!   ([`Evidence::flatpak_program`](crate::emulator_environment::retroarch::Evidence)),
//!   never a launcher script and never looked up while planning;
//! - the application id is the fixed, validated `org.libretro.RetroArch`;
//! - the only host paths shown to the sandbox are transient, per-launch
//!   `--filesystem=` options for the game's own folder (read-only), a save or
//!   state folder the person's settings place outside the Flatpak's data
//!   folder (read-write), and whatever a caller passes explicitly. Each goes
//!   through the shared grant check, which refuses `/`, the home folder,
//!   `/mnt`, `/media` and other broad roots, relative or unnormalised paths
//!   and anything Flatpak would misparse. `--filesystem=host` or `home` is
//!   never produced, and no Flatpak override is ever written;
//! - a game played from EmuWiz's private writable copy gets that copy's own
//!   folders read-write when the copy is made
//!   ([`flatpak_arguments_with_private_copy`]), and the game's folder is
//!   shown read-write only when the caller passes it so because RetroArch's
//!   own settings keep saves beside the game;
//! - anything that cannot be shown that narrowly stays refused with a
//!   blocker, as before.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::emulator_environment::EncodedPath;
use crate::emulator_environment::retroarch::{
    AppImageIdentificationConfidence, CoreFinding, CoreInfoFinding, ExecutableState,
    FLATPAK_APP_ID, PathPurpose, ProfileKind, ProfileRef, ProfileScope, RetroArchEnvironmentReport,
    RetroArchProfile, SaveDirectoryStatus,
};
use crate::launch::installation::{LaunchInstallation, VisibilityGrant, VisibilityPlan};
use crate::launch::planning::{CanonicalIdentityStatus, LaunchCandidate, LaunchTarget};
use crate::launch::platform_map::retroarch_platform_matches;
use crate::launch::process_spawn::LaunchCommandSpec;
use crate::launch::readiness::{LaunchBlocker, LaunchBlockerKind, LaunchReadiness};

/// The executable invocation data for a launch that has passed every
/// fail-closed check.  This is data only: no type in this module implements
/// process spawning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetroArchCommand {
    pub saturn_core_selection: Option<super::saturn_core_selection::SaturnCoreSelection>,
    /// Minted by source-aware preflight, checked again at the spawn boundary.
    pub snapshot_evidence: Option<crate::classic_trainer_evidence::snapshot::SnapshotEvidence>,
    /// Set only by the preflight for an owner-approved unverified launch: the
    /// content-bound `unverified:` key the file had when it was checked. The
    /// spawn step re-derives the key from the file and refuses unless it is
    /// still this one, instead of checking a DAT snapshot. `None` for every
    /// other command.
    pub unverified_game_key: Option<String>,
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
    pub working_directory: Option<PathBuf>,
    pub selection: RetroArchCommandSelection,
}

impl RetroArchCommand {
    /// Projects the already-built argv into the generic process command shape
    /// used by preview and spawning. This does not revalidate or perform I/O.
    pub fn command_spec(&self) -> LaunchCommandSpec {
        LaunchCommandSpec {
            executable: self.executable.clone(),
            arguments: self.arguments.clone(),
            working_directory: self.working_directory.clone(),
        }
    }
}

/// The inspected environment facts that selected the command's profile and
/// exact core file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetroArchCommandSelection {
    pub profile: ProfileRef,
    pub core_stem: String,
    pub platform_id: String,
    pub core_library: PathBuf,
    pub content_path: PathBuf,
    /// When `content_path` is EmuWiz's per-launch copy of the one ROM in a
    /// ZIP (`zip_cartridge_stage`), the library's ZIP it came from. Save
    /// tracking identifies the game by that ZIP, as when RetroArch is given
    /// the ZIP itself; the copy has a new path every launch.
    pub staged_from: Option<PathBuf>,
}

/// A successful command, or the structured reasons a command was withheld.
/// `command` is `None` whenever `blockers` is non-empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetroArchCommandPlan {
    pub command: Option<RetroArchCommand>,
    pub blockers: Vec<LaunchBlocker>,
}

impl RetroArchCommandPlan {
    fn blocked(blockers: Vec<LaunchBlocker>) -> Self {
        debug_assert!(!blockers.is_empty());
        Self {
            command: None,
            blockers,
        }
    }
}

fn blocker(kind: LaunchBlockerKind, detail: impl Into<String>) -> LaunchBlocker {
    LaunchBlocker::new(kind, detail)
}

fn exact_path(
    encoded: &EncodedPath,
    role: &'static str,
    blockers: &mut Vec<LaunchBlocker>,
) -> Option<PathBuf> {
    if encoded.lossy {
        blockers.push(blocker(
            LaunchBlockerKind::RetroArchPathNotExact,
            format!("the inspected {role} path is lossy, so its exact filesystem path cannot be reconstructed"),
        ));
        None
    } else {
        Some(PathBuf::from(&encoded.display))
    }
}

fn selected_profile<'a>(
    environment: &'a RetroArchEnvironmentReport,
    profile_ref: ProfileRef,
    blockers: &mut Vec<LaunchBlocker>,
) -> Option<&'a RetroArchProfile> {
    let matching: Vec<&RetroArchProfile> = environment
        .profiles
        .iter()
        .filter(|profile| {
            profile.profile_kind == profile_ref.profile_kind && profile.scope == profile_ref.scope
        })
        .collect();
    match matching.as_slice() {
        [profile] => Some(*profile),
        [] => {
            blockers.push(blocker(
                LaunchBlockerKind::RetroArchProfileMissing,
                "the candidate's RetroArch profile is no longer present in the inspected environment",
            ));
            None
        }
        _ => {
            blockers.push(blocker(
                LaunchBlockerKind::AmbiguousRetroArchProfile,
                "more than one inspected RetroArch profile matches the candidate's profile reference",
            ));
            None
        }
    }
}

fn selected_core<'a>(
    profile: &'a RetroArchProfile,
    stem: &str,
    platform_id: &str,
    blockers: &mut Vec<LaunchBlocker>,
) -> Option<&'a CoreFinding> {
    let matching: Vec<&CoreFinding> = profile
        .cores
        .iter()
        .filter(|core| core.core_stem == stem)
        .collect();
    let core = match matching.as_slice() {
        [core] => *core,
        [] => {
            blockers.push(blocker(
                LaunchBlockerKind::CoreMissing,
                format!(
                    "the selected RetroArch core `{stem}` is no longer installed for this profile"
                ),
            ));
            return None;
        }
        _ => {
            blockers.push(blocker(
                LaunchBlockerKind::AmbiguousCore,
                format!(
                    "more than one installed core has the selected RetroArch core stem `{stem}`"
                ),
            ));
            return None;
        }
    };

    if !retroarch_platform_matches(&core.info, platform_id) {
        blockers.push(blocker(
            LaunchBlockerKind::RetroArchCoreMismatch,
            format!("the selected RetroArch core `{stem}` no longer resolves to the candidate platform `{platform_id}`"),
        ));
        return None;
    }
    Some(core)
}

pub(crate) fn executable_paths(profile: &RetroArchProfile) -> Vec<&EncodedPath> {
    match profile.profile_kind {
        // The native executable finder has already verified these PATH
        // entries as regular executable files.  Do not supplement them with
        // AppImages: a native executable and an AppImage are distinct launch
        // targets, and silently choosing one would be unsafe.
        crate::emulator_environment::retroarch::ProfileKind::Native => {
            profile.evidence.executables.iter().collect()
        }
        crate::emulator_environment::retroarch::ProfileKind::AppImage => profile
            .app_images
            .iter()
            .filter(|candidate| {
                candidate.confidence == AppImageIdentificationConfidence::Exact
                    && candidate.executable == Some(ExecutableState::Executable)
            })
            .map(|candidate| &candidate.path)
            .collect(),
        // A Flatpak profile has no RetroArch executable on the host: it is
        // started by the `flatpak` program (see [`flatpak_command_plan`]),
        // and the planner never reaches this function for one. Any PATH
        // launcher scripts recorded as evidence are deliberately not
        // returned: a script is never run.
        crate::emulator_environment::retroarch::ProfileKind::Flatpak => Vec::new(),
    }
}

/// The program Play starts when a native profile lists several DIFFERENT
/// RetroArch programs and no saved choice narrowed them to one: the first on
/// PATH. `None` when there is one program, or only one program under several
/// names (the same file or a link to it), or a path that cannot be shown
/// exactly. The play screen says so in one line.
#[must_use]
pub fn unchosen_native_copy(profile: &RetroArchProfile) -> Option<PathBuf> {
    if profile.profile_kind != ProfileKind::Native {
        return None;
    }
    let all = executable_paths(profile);
    let first = all.first()?;
    if first.lossy {
        return None;
    }
    let first = PathBuf::from(&first.display);
    all.iter()
        .skip(1)
        .any(|other| {
            other.lossy
                || !crate::emulator_install_choice::same_program(&first, Path::new(&other.display))
        })
        .then_some(first)
}

/// The Flatpak's own data folder (`~/.var/app/org.libretro.RetroArch`), which
/// the sandbox always sees at the same path. Taken from the inspected
/// profile's settings folder, never from `HOME`, and only when that folder
/// has exactly the layout Flatpak gives the application.
pub(crate) fn flatpak_data_root(profile: &RetroArchProfile) -> Option<PathBuf> {
    if profile.config_directory.path.lossy {
        return None;
    }
    let config = PathBuf::from(&profile.config_directory.path.display);
    let root = config.parent()?.parent()?.to_path_buf();
    (config.is_absolute()
        && config.ends_with(
            PathBuf::from(".var/app")
                .join(FLATPAK_APP_ID)
                .join("config/retroarch"),
        ))
    .then_some(root)
}

/// The save-file or save-state folder a launch of `core` uses, when the
/// person's settings name one that exists: the core's own override value if
/// it sets one, otherwise `retroarch.cfg`'s (the same precedence readiness
/// warns with). `Err` when it is named but its path is not exact.
pub(crate) fn configured_save_directory(
    profile: &RetroArchProfile,
    core: &CoreFinding,
    purpose: PathPurpose,
) -> Result<Option<PathBuf>, ()> {
    let core_name = match &core.info {
        CoreInfoFinding::Found { core_name, .. } => core_name.as_deref(),
        _ => None,
    };
    let of = |name: Option<&str>| {
        profile
            .save_directories
            .iter()
            .find(|finding| finding.purpose == purpose && finding.core_name.as_deref() == name)
    };
    let Some(finding) = core_name
        .and_then(|name| of(Some(name)))
        .or_else(|| of(None))
    else {
        return Ok(None);
    };
    match &finding.directory {
        // A folder RetroArch itself cannot use is reported by readiness; it
        // is not exposed.
        Some(directory) if finding.status == SaveDirectoryStatus::Usable => {
            if directory.lossy {
                Err(())
            } else {
                Ok(Some(PathBuf::from(&directory.display)))
            }
        }
        _ => Ok(None),
    }
}

/// Everything outside the Flatpak's own data folder that one launch must be
/// able to see, or the reasons it cannot be shown safely.
fn flatpak_visibility(
    profile: &RetroArchProfile,
    core: &CoreFinding,
    core_library: &std::path::Path,
    content_path: &std::path::Path,
    extra_grants: &[VisibilityGrant],
) -> Result<VisibilityPlan, Vec<LaunchBlocker>> {
    let refused =
        |detail: String| blocker(LaunchBlockerKind::RetroArchFlatpakVisibilityRefused, detail);
    let Some(data_root) = flatpak_data_root(profile) else {
        return Err(vec![refused(format!(
            "the Flatpak RetroArch's settings folder ({}) is not inside its own data folder (.var/app/{FLATPAK_APP_ID}), so what its sandbox can see cannot be established",
            profile.config_directory.path.display
        ))]);
    };
    let mut blockers = Vec::new();
    // A core outside the data folder is only usable when the caller shows
    // its folder explicitly; one is never loaded into the sandbox unasked.
    if !core_library.starts_with(&data_root)
        && !extra_grants
            .iter()
            .any(|grant| core_library.starts_with(&grant.path))
    {
        blockers.push(refused(format!(
            "the selected core ({}) is kept outside the Flatpak RetroArch's own data folder ({}), which its sandbox cannot see",
            core_library.display(),
            data_root.display()
        )));
    }
    let mut visibility = VisibilityPlan::new();
    // The game's own folder, read-only: sibling tracks and sidecars included.
    if content_path.parent().is_none() {
        blockers.push(refused(
            "the game file has no containing folder to show to the Flatpak sandbox".into(),
        ));
    }
    visibility.content(content_path);
    for (purpose, what, reason) in [
        (
            PathPurpose::Saves,
            "save-file",
            "save files folder named in RetroArch's settings",
        ),
        (
            PathPurpose::SaveStates,
            "save-state",
            "save states folder named in RetroArch's settings",
        ),
    ] {
        match configured_save_directory(profile, core, purpose) {
            Ok(Some(directory)) if !directory.starts_with(&data_root) => {
                visibility.read_write(&directory, reason);
            }
            Ok(_) => {}
            Err(()) => blockers.push(blocker(
                LaunchBlockerKind::RetroArchPathNotExact,
                format!(
                    "the inspected RetroArch {what} folder path is lossy, so it cannot be shown to the Flatpak sandbox exactly"
                ),
            )),
        }
    }
    for grant in extra_grants {
        match grant.access {
            crate::launch::installation::Access::ReadOnly => {
                visibility.read_only(&grant.path, grant.reason)
            }
            crate::launch::installation::Access::ReadWrite => {
                visibility.read_write(&grant.path, grant.reason)
            }
        };
    }
    // Validate every grant now (broad roots, the home folder, relative or
    // unnormalised paths, non-UTF-8 and `:` are all refused by the shared
    // check), so a refusal names the reason instead of failing at wrap time.
    if let Err(error) = visibility.flatpak_options() {
        blockers.push(refused(format!(
            "{error}. EmuWiz only ever shows the Flatpak RetroArch one game folder at a time; keep the game in a folder of its own, or use a native RetroArch"
        )));
    }
    if blockers.is_empty() {
        Ok(visibility)
    } else {
        Err(blockers)
    }
}

/// An already planned `flatpak run` command with EmuWiz's private writable
/// copy of the game shown read-write as well.
///
/// Some games are started from a private copy that is only made at the last
/// moment, after every check, so its folders are not known when the command
/// is planned. This is the one place they are added: each goes through the
/// same grant check as every other folder, nothing already planned is taken
/// away (the library folder stays read-only, which also protects the original
/// from a sandbox that was given wider access by the person), and a command
/// that is not shaped like the planned one is refused.
pub(crate) fn flatpak_arguments_with_private_copy(
    planned: &[OsString],
    folders: &[PathBuf],
) -> Result<Vec<OsString>, String> {
    with_writable_folders(
        planned,
        folders,
        "EmuWiz's private writable copy of the game",
    )
}

/// An already planned `flatpak run` command that also shows the sandbox the
/// folder EmuWiz made for this one launch (its settings copy and cheat
/// file), read-write. Nothing else is shown, and only for this launch: no
/// Flatpak override is written.
pub(crate) fn flatpak_arguments_with_launch_folder(
    planned: &[OsString],
    folder: &std::path::Path,
) -> Result<Vec<OsString>, String> {
    with_writable_folders(
        planned,
        &[folder.to_path_buf()],
        "EmuWiz's folder for this launch",
    )
}

fn with_writable_folders(
    planned: &[OsString],
    folders: &[PathBuf],
    what: &'static str,
) -> Result<Vec<OsString>, String> {
    let application = planned
        .iter()
        .position(|argument| argument == FLATPAK_APP_ID)
        .filter(|at| {
            planned.first().is_some_and(|first| first == "run")
                && planned[1..*at].iter().all(|option| {
                    option
                        .to_str()
                        .is_some_and(|text| text.starts_with("--filesystem="))
                })
        })
        .ok_or("the Flatpak RetroArch command is not the one EmuWiz planned")?;
    let mut visibility = VisibilityPlan::new();
    for folder in folders {
        visibility.read_write(folder, what);
    }
    let options = visibility
        .flatpak_options()
        .map_err(|error| format!("{what} cannot be shown to the Flatpak RetroArch: {error}"))?;
    let mut arguments = planned[..application].to_vec();
    for option in options {
        let mut read_only = option.clone();
        read_only.push(":ro");
        arguments.retain(|planned| *planned != read_only);
        if !arguments.contains(&option) {
            arguments.push(option);
        }
    }
    arguments.extend_from_slice(&planned[application..]);
    Ok(arguments)
}

/// An already planned `flatpak run` command with EmuWiz's save observer
/// attached (see `sram_provenance`): the observer's own folder shown
/// read-only, and its variables passed as `--env=` options, which Flatpak
/// sets inside the sandbox only (`flatpak` itself never loads the observer).
///
/// Added at the last moment because the observer's folder and socket exist
/// only then. The folder goes through the same grant check as every other,
/// nothing already planned changes, and a command that is not shaped like
/// the planned one is refused, as is a variable Flatpak would misread.
pub(crate) fn flatpak_arguments_with_observer(
    planned: &[OsString],
    observer_folder: &std::path::Path,
    environment: &[(OsString, OsString)],
) -> Result<Vec<OsString>, String> {
    let application = planned
        .iter()
        .position(|argument| argument == FLATPAK_APP_ID)
        .filter(|at| {
            planned.first().is_some_and(|first| first == "run")
                && planned[1..*at].iter().all(|option| {
                    option
                        .to_str()
                        .is_some_and(|text| text.starts_with("--filesystem="))
                })
        })
        .ok_or("the Flatpak RetroArch command is not the one EmuWiz planned")?;
    let mut visibility = VisibilityPlan::new();
    visibility.read_only(observer_folder, "EmuWiz's save observer");
    let options = visibility
        .flatpak_options()
        .map_err(|error| format!("the save observer cannot be shown to the sandbox: {error}"))?;
    let mut arguments = planned[..application].to_vec();
    arguments.extend(options);
    for (name, value) in environment {
        let (Some(name), Some(value)) = (name.to_str(), value.to_str()) else {
            return Err("an observer variable is not text".into());
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            || value.contains(['\0', '\n'])
        {
            return Err(format!(
                "the observer variable {name} cannot be passed to Flatpak"
            ));
        }
        arguments.push(OsString::from(format!("--env={name}={value}")));
    }
    arguments.extend_from_slice(&planned[application..]);
    Ok(arguments)
}

/// The `flatpak run` command for one Flatpak RetroArch core launch; see the
/// module documentation for why this is safe.
fn flatpak_command_plan(
    profile: &RetroArchProfile,
    core: &CoreFinding,
    profile_ref: ProfileRef,
    core_stem: &str,
    platform_id: &str,
    content_path: PathBuf,
    extra_grants: &[VisibilityGrant],
) -> RetroArchCommandPlan {
    let mut blockers = Vec::new();
    let scope = match profile.scope {
        ProfileScope::User => "this user",
        ProfileScope::System => "the whole system",
    };
    let program = if !profile.evidence.flatpak_metadata_found {
        blockers.push(blocker(
            LaunchBlockerKind::RetroArchExecutableMissing,
            format!(
                "the Flatpak RetroArch ({FLATPAK_APP_ID}) is not installed for {scope}, so there is nothing to start for this profile"
            ),
        ));
        None
    } else {
        match &profile.evidence.flatpak_program {
            Some(program) => {
                exact_path(program, "flatpak program", &mut blockers).filter(|program| {
                    let absolute = program.is_absolute();
                    if !absolute {
                        blockers.push(blocker(
                            LaunchBlockerKind::RetroArchExecutableMissing,
                            "the inspected `flatpak` program path is not absolute",
                        ));
                    }
                    absolute
                })
            }
            None => {
                blockers.push(blocker(
                    LaunchBlockerKind::RetroArchExecutableMissing,
                    "the Flatpak RetroArch is installed, but no `flatpak` program was found on PATH to start it with",
                ));
                None
            }
        }
    };
    let core_library = exact_path(&core.full_path, "RetroArch core library", &mut blockers);
    let visibility = core_library.as_deref().and_then(|core_library| {
        flatpak_visibility(profile, core, core_library, &content_path, extra_grants)
            .map_err(|refusals| blockers.extend(refusals))
            .ok()
    });
    let (Some(program), Some(core_library), Some(visibility), true) =
        (program, core_library, visibility, blockers.is_empty())
    else {
        return RetroArchCommandPlan::blocked(blockers);
    };
    let wrapped = LaunchInstallation::flatpak(FLATPAK_APP_ID).and_then(|installation| {
        installation.wrap_arguments(
            &visibility,
            vec![
                OsString::from("-L"),
                core_library.clone().into_os_string(),
                content_path.clone().into_os_string(),
            ],
        )
    });
    let arguments = match wrapped {
        Ok(arguments) => arguments,
        Err(error) => {
            return RetroArchCommandPlan::blocked(vec![blocker(
                LaunchBlockerKind::RetroArchFlatpakVisibilityRefused,
                error.to_string(),
            )]);
        }
    };
    RetroArchCommandPlan {
        command: Some(RetroArchCommand {
            saturn_core_selection: None,
            unverified_game_key: None,
            snapshot_evidence: None,
            executable: program,
            arguments,
            working_directory: None,
            selection: RetroArchCommandSelection {
                profile: profile_ref,
                core_stem: core_stem.to_string(),
                platform_id: platform_id.to_string(),
                core_library,
                content_path,
                staged_from: None,
            },
        }),
        blockers: Vec::new(),
    }
}

/// Builds a safe RetroArch argv plan from only an already-authorized launch
/// candidate and an already-completed RetroArch environment report.
///
/// `identity` is passed separately so this boundary can still fail closed if
/// a caller retained a stale candidate after identity became unknown or
/// conflicting.  The normal argument order is exactly `-L`, core library,
/// content path, as separate `OsString` values.
pub fn build_retroarch_command_plan(
    identity: &CanonicalIdentityStatus,
    candidate: &LaunchCandidate,
    environment: &RetroArchEnvironmentReport,
) -> RetroArchCommandPlan {
    build_retroarch_command_plan_with_grants(identity, candidate, environment, &[])
}

/// [`build_retroarch_command_plan`], with host folders the caller needs a
/// Flatpak RetroArch to see for this one launch besides the game's own folder
/// (for example the folder of a file prepared for the launch). Each grant is
/// validated like every other and becomes one transient `--filesystem=`
/// option; a refused one blocks the plan. Native and AppImage profiles see
/// the whole host, so `extra_grants` changes nothing for them.
pub fn build_retroarch_command_plan_with_grants(
    identity: &CanonicalIdentityStatus,
    candidate: &LaunchCandidate,
    environment: &RetroArchEnvironmentReport,
    extra_grants: &[VisibilityGrant],
) -> RetroArchCommandPlan {
    let mut blockers = Vec::new();

    match identity {
        CanonicalIdentityStatus::Resolved(_) => {}
        CanonicalIdentityStatus::Unknown => blockers.push(blocker(
            LaunchBlockerKind::IdentityUnresolved,
            "canonical game identity could not be resolved",
        )),
        CanonicalIdentityStatus::Conflicting => blockers.push(blocker(
            LaunchBlockerKind::IdentityConflict,
            "canonical game identity evidence conflicts and was not resolved to one answer",
        )),
    }

    let LaunchTarget::RetroArchCore {
        profile: profile_ref,
        core_stem,
        platform_id,
    } = &candidate.target
    else {
        blockers.push(blocker(
            LaunchBlockerKind::RetroArchCandidateRequired,
            "the supplied launch candidate does not target a RetroArch core",
        ));
        return RetroArchCommandPlan::blocked(blockers);
    };

    if candidate.readiness == LaunchReadiness::Blocked || !candidate.blockers.is_empty() {
        blockers.extend(candidate.blockers.iter().cloned());
        if candidate.blockers.is_empty() {
            blockers.push(blocker(
                LaunchBlockerKind::CandidateBlocked,
                "the supplied RetroArch launch candidate is marked blocked",
            ));
        }
    }
    if candidate.content.requires_mount {
        blockers.push(blocker(
            LaunchBlockerKind::ContentNotResolved,
            "content requires a mount that has not been performed, so no command can be produced",
        ));
    }
    if let Some(blocker) =
        crate::launch::planning::retroarch_arcade_layout_blocker(&candidate.content, core_stem)
        && !blockers.contains(&blocker)
    {
        blockers.push(blocker);
    }
    let content_path = match &candidate.content.resolved_path {
        Some(path) if !candidate.content.requires_mount => Some(path.clone()),
        _ => {
            blockers.push(blocker(
                LaunchBlockerKind::ContentNotResolved,
                "no resolved runnable game/content path is available",
            ));
            None
        }
    };

    if !blockers.is_empty() {
        return RetroArchCommandPlan::blocked(blockers);
    }

    let Some(profile) = selected_profile(environment, *profile_ref, &mut blockers) else {
        return RetroArchCommandPlan::blocked(blockers);
    };
    let Some(core) = selected_core(profile, core_stem, platform_id, &mut blockers) else {
        return RetroArchCommandPlan::blocked(blockers);
    };

    if profile.profile_kind == ProfileKind::Flatpak {
        return flatpak_command_plan(
            profile,
            core,
            *profile_ref,
            core_stem,
            platform_id,
            content_path.expect("a resolved content path is required when no blockers exist"),
            extra_grants,
        );
    }

    let executables = executable_paths(profile);
    let executable = match executables.as_slice() {
        [] => {
            blockers.push(blocker(
                LaunchBlockerKind::RetroArchExecutableMissing,
                "no exact executable RetroArch path is available for the selected profile",
            ));
            None
        }
        [executable] => exact_path(executable, "RetroArch executable", &mut blockers),
        many if profile.profile_kind == ProfileKind::Native => {
            // Multiple PATH entries (e.g. ~/.local/bin/retroarch + /usr/games/retroarch
            // or /usr/bin vs /bin symlink) should follow normal PATH precedence rather
            // than hard-blocking every RetroArch launch. Explicit user installation
            // overrides are already applied upstream via `emulator_install_choice`.
            exact_path(many[0], "RetroArch executable", &mut blockers)
        }
        _ => {
            blockers.push(blocker(
                LaunchBlockerKind::AmbiguousRetroArchExecutable,
                format!(
                    "Choose a RetroArch installation in Emulator Setup; more than one RetroArch program serves the selected profile: {}",
                    executables
                        .iter()
                        .map(|path| path.display.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
            None
        }
    };
    let core_library = exact_path(&core.full_path, "RetroArch core library", &mut blockers);

    if !blockers.is_empty() {
        return RetroArchCommandPlan::blocked(blockers);
    }

    let executable = executable.expect("a single executable is required when no blockers exist");
    let core_library =
        core_library.expect("a lossless core path is required when no blockers exist");
    let content_path =
        content_path.expect("a resolved content path is required when no blockers exist");
    let mut arguments = Vec::new();
    if profile.profile_kind == crate::emulator_environment::retroarch::ProfileKind::AppImage {
        if profile.config_file.probe != crate::emulator_environment::FsProbe::PresentFile {
            return RetroArchCommandPlan::blocked(vec![blocker(
                LaunchBlockerKind::RetroArchProfileMissing,
                "The selected RetroArch AppImage settings file is unavailable; recheck Emulator Setup.",
            )]);
        }
        let Some(config) = exact_path(
            &profile.config_file.path,
            "RetroArch settings",
            &mut blockers,
        ) else {
            return RetroArchCommandPlan::blocked(blockers);
        };
        // Config first keeps content as the final argument for the shared
        // multidisc handoff; cheats replace this pair with their scratch copy.
        arguments.extend([OsString::from("--config"), config.into_os_string()]);
    }
    arguments.extend([
        OsString::from("-L"),
        core_library.clone().into_os_string(),
        content_path.clone().into_os_string(),
    ]);
    RetroArchCommandPlan {
        command: Some(RetroArchCommand {
            saturn_core_selection: None,
            unverified_game_key: None,
            snapshot_evidence: None,
            executable,
            arguments,
            working_directory: None,
            selection: RetroArchCommandSelection {
                profile: *profile_ref,
                core_stem: core_stem.clone(),
                platform_id: (*platform_id).to_string(),
                core_library,
                content_path,
                staged_from: None,
            },
        }),
        blockers,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::emulator_environment::retroarch::{
        ConfigFileFinding, ConfigReadOutcome, CoreInfoFinding, DirectoryProbeFinding, Evidence,
        ProfileKind, ProfileScope, RetroArchPlaylistInventory, RetroArchProfile,
    };
    use crate::emulator_environment::{EncodedPath, FsProbe};
    use crate::launch::planning::{
        CandidatePreference, LaunchContainerKind, LaunchContentKind, LaunchContentRef,
        ResolvedIdentity,
    };
    use crate::launch::readiness::{FirmwareReadiness, LaunchReadiness};

    fn resolved() -> CanonicalIdentityStatus {
        CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "PSX".to_string(),
            game_key: "SLUS-00001".to_string(),
        })
    }

    fn profile_ref() -> ProfileRef {
        ProfileRef {
            profile_kind: ProfileKind::Native,
            scope: ProfileScope::User,
        }
    }

    fn core(stem: &str, system_name: Option<&str>) -> CoreFinding {
        core_with_database(stem, system_name, None)
    }

    fn core_with_database(
        stem: &str,
        system_name: Option<&str>,
        database: Option<&str>,
    ) -> CoreFinding {
        CoreFinding {
            file_name: EncodedPath::from_path(&PathBuf::from(format!("{stem}_libretro.so"))),
            full_path: EncodedPath::from_path(&PathBuf::from(format!(
                "/retroarch/cores/{stem}_libretro.so"
            ))),
            core_stem: stem.to_string(),
            info: CoreInfoFinding::Found {
                display_name: None,
                display_version: None,
                system_name: system_name.map(str::to_string),
                supported_extensions: Vec::new(),
                core_name: Some(stem.to_string()),
                manufacturer: None,
                categories: None,
                database: database.map(str::to_string),
                firmware: Vec::new(),
            },
        }
    }

    fn report(executables: Vec<&str>, cores: Vec<CoreFinding>) -> RetroArchEnvironmentReport {
        RetroArchEnvironmentReport {
            format_version: 1,
            profiles: vec![RetroArchProfile {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
                evidence: Evidence {
                    executables: executables
                        .into_iter()
                        .map(|path| EncodedPath::from_path(&PathBuf::from(path)))
                        .collect(),
                    flatpak_metadata_found: false,
                    flatpak_program: None,
                    config_directory_found: true,
                    config_file_found: true,
                },
                config_directory: DirectoryProbeFinding {
                    path: EncodedPath::from_path(&PathBuf::from("/retroarch")),
                    probe: FsProbe::PresentDirectory,
                },
                config_file: ConfigFileFinding {
                    path: EncodedPath::from_path(&PathBuf::from("/retroarch/retroarch.cfg")),
                    probe: FsProbe::PresentFile,
                    read: ConfigReadOutcome::NotAttempted,
                },
                paths: Vec::new(),
                cores,
                playlists: RetroArchPlaylistInventory {
                    directory: None,
                    playlists: Vec::new(),
                    diagnostics: Vec::new(),
                    complete: true,
                },
                app_images: Vec::new(),
                save_directories: Vec::new(),
                diagnostics: Vec::new(),
            }],
            diagnostics: Vec::new(),
        }
    }

    fn candidate(path: Option<PathBuf>) -> LaunchCandidate {
        LaunchCandidate {
            target: LaunchTarget::RetroArchCore {
                profile: profile_ref(),
                core_stem: "mednafen_psx".to_string(),
                platform_id: "PSX",
            },
            content: LaunchContentRef {
                kind: Some(LaunchContentKind::OpticalDisc),
                container: Some(LaunchContainerKind::Chd),
                resolved_path: path,
                requires_mount: false,
                provenance: "already resolved content".to_string(),
            },
            firmware: FirmwareReadiness::NotRequired,
            blockers: Vec::new(),
            warnings: Vec::new(),
            readiness: LaunchReadiness::Ready,
            preference: CandidatePreference::SoleEligible,
        }
    }

    fn has_blocker(plan: &RetroArchCommandPlan, kind: LaunchBlockerKind) -> bool {
        plan.blockers.iter().any(|blocker| blocker.kind == kind)
    }

    #[test]
    fn genesis_plus_gx_metadata_plans_a_sega_cd_command_without_changing_content_path() {
        let mut selected = candidate(Some(PathBuf::from("/games/actual-title.cue")));
        selected.target = LaunchTarget::RetroArchCore {
            profile: profile_ref(),
            core_stem: "genesis_plus_gx".to_string(),
            platform_id: "Sega CD",
        };
        let identity = CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "Sega CD".to_string(),
            game_key: "GM T-12345-00".to_string(),
        });
        let plan = build_retroarch_command_plan(
            &identity,
            &selected,
            &report(
                vec!["/usr/bin/retroarch"],
                vec![core_with_database(
                    "genesis_plus_gx",
                    Some("Sega - MS/GG/MD/CD"),
                    Some(
                        "Sega - Game Gear|Sega - Master System - Mark III|Sega - Mega-CD - Sega CD|Sega - Mega Drive - Genesis",
                    ),
                )],
            ),
        );
        let command = plan.command.expect("reviewed Sega CD core should plan");
        assert!(plan.blockers.is_empty());
        assert_eq!(command.selection.platform_id, "Sega CD");
        assert_eq!(
            command.arguments,
            vec![
                OsString::from("-L"),
                OsString::from("/retroarch/cores/genesis_plus_gx_libretro.so"),
                OsString::from("/games/actual-title.cue"),
            ]
        );
        assert_eq!(
            command.command_spec(),
            crate::launch::process_spawn::LaunchCommandSpec {
                executable: PathBuf::from("/usr/bin/retroarch"),
                arguments: vec![
                    OsString::from("-L"),
                    OsString::from("/retroarch/cores/genesis_plus_gx_libretro.so"),
                    OsString::from("/games/actual-title.cue"),
                ],
                working_directory: None,
            }
        );
    }

    #[test]
    fn valid_installed_retroarch_core_and_game_produce_ordered_argv() {
        let plan = build_retroarch_command_plan(
            &resolved(),
            &candidate(Some(PathBuf::from("/games/Final Fantasy VII.chd"))),
            &report(
                vec!["/usr/bin/retroarch"],
                vec![core("mednafen_psx", Some("PlayStation"))],
            ),
        );
        let command = plan
            .command
            .expect("a fully inspected native installation plans");
        assert!(plan.blockers.is_empty());
        assert_eq!(command.executable, PathBuf::from("/usr/bin/retroarch"));
        assert_eq!(
            command.arguments,
            vec![
                OsString::from("-L"),
                OsString::from("/retroarch/cores/mednafen_psx_libretro.so"),
                OsString::from("/games/Final Fantasy VII.chd"),
            ]
        );
        assert_eq!(command.working_directory, None);
        assert_eq!(command.selection.profile, profile_ref());
    }

    #[test]
    fn missing_executable_blocks_without_a_command() {
        let plan = build_retroarch_command_plan(
            &resolved(),
            &candidate(Some(PathBuf::from("/games/game.chd"))),
            &report(Vec::new(), vec![core("mednafen_psx", Some("PlayStation"))]),
        );
        assert!(plan.command.is_none());
        assert!(has_blocker(
            &plan,
            LaunchBlockerKind::RetroArchExecutableMissing
        ));
    }

    #[test]
    fn missing_selected_core_blocks_without_a_command() {
        let plan = build_retroarch_command_plan(
            &resolved(),
            &candidate(Some(PathBuf::from("/games/game.chd"))),
            &report(vec!["/usr/bin/retroarch"], Vec::new()),
        );
        assert!(plan.command.is_none());
        assert!(has_blocker(&plan, LaunchBlockerKind::CoreMissing));
    }

    #[test]
    fn blocked_launch_candidate_is_not_reauthorized() {
        let mut candidate = candidate(Some(PathBuf::from("/games/game.chd")));
        candidate.readiness = LaunchReadiness::Blocked;
        candidate.blockers.push(LaunchBlocker::new(
            LaunchBlockerKind::RequiredFirmwareMissing,
            "firmware is missing",
        ));
        let plan = build_retroarch_command_plan(
            &resolved(),
            &candidate,
            &report(
                vec!["/usr/bin/retroarch"],
                vec![core("mednafen_psx", Some("PlayStation"))],
            ),
        );
        assert!(plan.command.is_none());
        assert!(has_blocker(
            &plan,
            LaunchBlockerKind::RequiredFirmwareMissing
        ));
    }

    #[test]
    fn unresolved_and_mount_required_content_both_fail_closed() {
        let mut candidate = candidate(None);
        candidate.content.requires_mount = true;
        let plan = build_retroarch_command_plan(
            &resolved(),
            &candidate,
            &report(
                vec!["/usr/bin/retroarch"],
                vec![core("mednafen_psx", Some("PlayStation"))],
            ),
        );
        assert!(plan.command.is_none());
        assert!(has_blocker(&plan, LaunchBlockerKind::ContentNotResolved));
        assert!(
            plan.blockers
                .iter()
                .any(|blocker| blocker.detail.contains("mount"))
        );
    }

    #[test]
    fn stale_profile_or_core_metadata_mismatch_blocks() {
        let stale_profile = build_retroarch_command_plan(
            &resolved(),
            &candidate(Some(PathBuf::from("/games/game.chd"))),
            &RetroArchEnvironmentReport {
                format_version: 1,
                profiles: Vec::new(),
                diagnostics: Vec::new(),
            },
        );
        assert!(stale_profile.command.is_none());
        assert!(has_blocker(
            &stale_profile,
            LaunchBlockerKind::RetroArchProfileMissing
        ));

        let plan = build_retroarch_command_plan(
            &resolved(),
            &candidate(Some(PathBuf::from("/games/game.chd"))),
            &report(
                vec!["/usr/bin/retroarch"],
                vec![core("mednafen_psx", Some("Sega - Mega Drive - Genesis"))],
            ),
        );
        assert!(plan.command.is_none());
        assert!(has_blocker(&plan, LaunchBlockerKind::RetroArchCoreMismatch));
    }

    #[test]
    fn ambiguous_executable_or_core_blocks() {
        let multiple_native = build_retroarch_command_plan(
            &resolved(),
            &candidate(Some(PathBuf::from("/games/game.chd"))),
            &report(
                vec!["/usr/bin/retroarch", "/opt/retroarch/retroarch"],
                vec![core("mednafen_psx", Some("PlayStation"))],
            ),
        );
        // Multiple native PATH executables resolve deterministically to the
        // first PATH entry instead of hard-blocking every RetroArch launch.
        assert!(multiple_native.blockers.is_empty());
        assert_eq!(
            multiple_native.command.unwrap().executable,
            PathBuf::from("/usr/bin/retroarch")
        );

        let ambiguous_core = build_retroarch_command_plan(
            &resolved(),
            &candidate(Some(PathBuf::from("/games/game.chd"))),
            &report(
                vec!["/usr/bin/retroarch"],
                vec![
                    core("mednafen_psx", Some("PlayStation")),
                    core("mednafen_psx", Some("PlayStation")),
                ],
            ),
        );
        assert!(has_blocker(
            &ambiguous_core,
            LaunchBlockerKind::AmbiguousCore
        ));
    }

    #[test]
    fn shell_looking_and_unicode_paths_remain_individual_arguments() {
        let game = PathBuf::from("/games/odd $name; \"quoted\" 日本語.chd");
        let mut environment = report(
            vec!["/opt/Retro Arch/retroarch; $safe"],
            vec![core("mednafen_psx", Some("PlayStation"))],
        );
        environment.profiles[0].cores[0].full_path = EncodedPath::from_path(&PathBuf::from(
            "/cores/odd core; $value \"日本語\"_libretro.so",
        ));
        let plan =
            build_retroarch_command_plan(&resolved(), &candidate(Some(game.clone())), &environment);
        let command = plan
            .command
            .expect("special characters are path data, not shell syntax");
        assert_eq!(
            command.executable,
            PathBuf::from("/opt/Retro Arch/retroarch; $safe")
        );
        assert_eq!(command.arguments.len(), 3);
        assert_eq!(command.arguments[0], OsString::from("-L"));
        assert_eq!(
            command.arguments[1],
            OsString::from("/cores/odd core; $value \"日本語\"_libretro.so")
        );
        assert_eq!(command.arguments[2], game.into_os_string());
    }

    #[test]
    fn non_retroarch_or_unresolved_identity_is_blocked() {
        let mut non_retroarch = candidate(Some(PathBuf::from("/games/game.chd")));
        non_retroarch.target = LaunchTarget::Standalone {
            adapter_id: "duckstation",
            profile_id: "native".to_string(),
            profile_path: None,
        };
        let wrong_target = build_retroarch_command_plan(
            &resolved(),
            &non_retroarch,
            &report(
                vec!["/usr/bin/retroarch"],
                vec![core("mednafen_psx", Some("PlayStation"))],
            ),
        );
        assert!(has_blocker(
            &wrong_target,
            LaunchBlockerKind::RetroArchCandidateRequired
        ));

        let unresolved = build_retroarch_command_plan(
            &CanonicalIdentityStatus::Unknown,
            &candidate(Some(PathBuf::from("/games/game.chd"))),
            &report(
                vec!["/usr/bin/retroarch"],
                vec![core("mednafen_psx", Some("PlayStation"))],
            ),
        );
        assert!(has_blocker(
            &unresolved,
            LaunchBlockerKind::IdentityUnresolved
        ));

        let conflicting = build_retroarch_command_plan(
            &CanonicalIdentityStatus::Conflicting,
            &candidate(Some(PathBuf::from("/games/game.chd"))),
            &report(
                vec!["/usr/bin/retroarch"],
                vec![core("mednafen_psx", Some("PlayStation"))],
            ),
        );
        assert!(has_blocker(
            &conflicting,
            LaunchBlockerKind::IdentityConflict
        ));
    }

    fn fbneo_candidate(path: &str, kind: Option<LaunchContentKind>) -> LaunchCandidate {
        let mut selected = candidate(Some(PathBuf::from(path)));
        selected.target = LaunchTarget::RetroArchCore {
            profile: profile_ref(),
            core_stem: "fbneo".to_string(),
            platform_id: "Arcade",
        };
        selected.content.kind = kind;
        selected.content.container = Some(LaunchContainerKind::PlainFile);
        selected
    }

    fn arcade_identity() -> CanonicalIdentityStatus {
        CanonicalIdentityStatus::Resolved(ResolvedIdentity {
            platform_id: "Arcade".to_string(),
            game_key: "19xx".to_string(),
        })
    }

    fn fbneo_report() -> RetroArchEnvironmentReport {
        report(
            vec!["/usr/bin/retroarch"],
            vec![core("fbneo", Some("Arcade"))],
        )
    }

    #[test]
    fn extracted_arcade_set_directory_is_never_emitted_as_fbneo_content() {
        let selected = fbneo_candidate(
            "/mnt/arcade/19xx",
            Some(LaunchContentKind::ExtractedArcadeSet),
        );
        let plan = build_retroarch_command_plan(&arcade_identity(), &selected, &fbneo_report());
        assert!(plan.command.is_none());
        assert!(has_blocker(
            &plan,
            LaunchBlockerKind::RetroArchArcadeSetNeedsArchive
        ));
        assert!(!has_blocker(&plan, LaunchBlockerKind::ContentNotResolved));
        assert!(!has_blocker(
            &plan,
            LaunchBlockerKind::FbneoContentUnavailable
        ));
        let detail = &plan.blockers[0].detail;
        assert!(detail.contains("extracted MAME set"));
        assert!(!detail.contains("moved"));
    }

    #[test]
    fn every_libretro_arcade_core_refuses_a_directory_as_content() {
        // The planner passes exactly one file path as content, so no arcade
        // core can load a directory; the blocker is not FBNeo-specific.
        for stem in ["fbneo", "mame2003_plus", "mame"] {
            let mut selected = fbneo_candidate(
                "/mnt/arcade/19xx",
                Some(LaunchContentKind::ExtractedArcadeSet),
            );
            selected.target = LaunchTarget::RetroArchCore {
                profile: profile_ref(),
                core_stem: stem.to_string(),
                platform_id: "Arcade",
            };
            let report = report(vec!["/usr/bin/retroarch"], vec![core(stem, Some("Arcade"))]);
            let plan = build_retroarch_command_plan(&arcade_identity(), &selected, &report);
            assert!(plan.command.is_none(), "{stem}");
            assert!(
                has_blocker(&plan, LaunchBlockerKind::RetroArchArcadeSetNeedsArchive),
                "{stem}"
            );
        }
    }

    #[test]
    fn fbneo_zip_and_7z_arcade_sets_still_plan_a_command() {
        for path in ["/mnt/arcade/19xx.zip", "/mnt/arcade/19xx.7z"] {
            let selected = fbneo_candidate(path, None);
            let plan = build_retroarch_command_plan(&arcade_identity(), &selected, &fbneo_report());
            assert!(plan.blockers.is_empty(), "{path}: {:?}", plan.blockers);
            let command = plan.command.expect("archived set plans a command");
            assert_eq!(
                command.arguments.last().unwrap(),
                &std::ffi::OsString::from(path)
            );
        }
    }

    #[test]
    fn loose_non_arcade_rom_is_unchanged_by_the_arcade_layout_policy() {
        let mut selected = candidate(Some(PathBuf::from("/games/game.cue")));
        selected.content.kind = Some(LaunchContentKind::OpticalDisc);
        let plan = build_retroarch_command_plan(
            &resolved(),
            &selected,
            &report(
                vec!["/usr/bin/retroarch"],
                vec![core("mednafen_psx", Some("PlayStation"))],
            ),
        );
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        assert!(plan.command.is_some());
    }

    #[test]
    fn genuinely_missing_content_still_reports_the_missing_content_blocker() {
        let mut selected = fbneo_candidate("/unused", None);
        selected.content.resolved_path = None;
        let plan = build_retroarch_command_plan(&arcade_identity(), &selected, &fbneo_report());
        assert!(plan.command.is_none());
        assert!(has_blocker(&plan, LaunchBlockerKind::ContentNotResolved));
        assert!(!has_blocker(
            &plan,
            LaunchBlockerKind::RetroArchArcadeSetNeedsArchive
        ));
    }

    // --- Flatpak RetroArch ------------------------------------------------

    const SANDBOX: &str = "/home/player/.var/app/org.libretro.RetroArch";

    fn flatpak_ref() -> ProfileRef {
        ProfileRef {
            profile_kind: ProfileKind::Flatpak,
            scope: ProfileScope::User,
        }
    }

    fn flatpak_core() -> CoreFinding {
        let mut found = core("mednafen_psx", Some("PlayStation"));
        found.full_path = EncodedPath::from_path(&PathBuf::from(format!(
            "{SANDBOX}/config/retroarch/cores/mednafen_psx_libretro.so"
        )));
        found
    }

    /// An installed user-scope Flatpak RetroArch whose `flatpak` program
    /// discovery recorded as `program`. Nothing here reads the machine.
    fn flatpak_report(program: Option<&str>) -> RetroArchEnvironmentReport {
        let mut report = report(Vec::new(), vec![flatpak_core()]);
        let profile = &mut report.profiles[0];
        profile.profile_kind = ProfileKind::Flatpak;
        profile.evidence.flatpak_metadata_found = true;
        profile.evidence.flatpak_program =
            program.map(|path| EncodedPath::from_path(&PathBuf::from(path)));
        profile.config_directory.path =
            EncodedPath::from_path(&PathBuf::from(format!("{SANDBOX}/config/retroarch")));
        profile.config_file.path = EncodedPath::from_path(&PathBuf::from(format!(
            "{SANDBOX}/config/retroarch/retroarch.cfg"
        )));
        report
    }

    fn flatpak_candidate(path: &str) -> LaunchCandidate {
        let mut selected = candidate(Some(PathBuf::from(path)));
        selected.target = LaunchTarget::RetroArchCore {
            profile: flatpak_ref(),
            core_stem: "mednafen_psx".to_string(),
            platform_id: "PSX",
        };
        selected
    }

    fn save_directory(
        purpose: PathPurpose,
        core_name: Option<&str>,
        directory: &str,
        status: SaveDirectoryStatus,
    ) -> crate::emulator_environment::retroarch::SaveDirectoryFinding {
        crate::emulator_environment::retroarch::SaveDirectoryFinding {
            purpose,
            config_key: if purpose == PathPurpose::Saves {
                "savefile_directory"
            } else {
                "savestate_directory"
            },
            core_name: core_name.map(str::to_string),
            settings_file: EncodedPath::from_path(&PathBuf::from("/unused.cfg")),
            directory: Some(EncodedPath::from_path(&PathBuf::from(directory))),
            status,
        }
    }

    fn os(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    fn refusal(plan: &RetroArchCommandPlan, kind: LaunchBlockerKind) -> String {
        assert!(plan.command.is_none(), "a refused plan carries no command");
        plan.blockers
            .iter()
            .find(|blocker| blocker.kind == kind)
            .unwrap_or_else(|| panic!("no {kind:?} in {:?}", plan.blockers))
            .detail
            .clone()
    }

    #[test]
    fn flatpak_candidate_plans_flatpak_run_showing_only_the_game_folder_read_only() {
        let plan = build_retroarch_command_plan(
            &resolved(),
            &flatpak_candidate("/mnt/usbdrive/games/PlayStation/Final Fantasy VII (USA).chd"),
            &flatpak_report(Some("/usr/bin/flatpak")),
        );
        assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
        let command = plan.command.expect("an installed Flatpak RetroArch plans");
        // The program started is `flatpak` itself, never a RetroArch path
        // invented for the profile.
        assert_eq!(command.executable, PathBuf::from("/usr/bin/flatpak"));
        assert_eq!(
            command.arguments,
            os(&[
                "run",
                "--filesystem=/mnt/usbdrive/games/PlayStation:ro",
                "org.libretro.RetroArch",
                "-L",
                "/home/player/.var/app/org.libretro.RetroArch/config/retroarch/cores/mednafen_psx_libretro.so",
                "/mnt/usbdrive/games/PlayStation/Final Fantasy VII (USA).chd",
            ])
        );
        assert_eq!(command.working_directory, None);
        assert_eq!(command.selection.profile, flatpak_ref());
        assert_eq!(
            command.selection.content_path,
            PathBuf::from("/mnt/usbdrive/games/PlayStation/Final Fantasy VII (USA).chd")
        );
        // Never the whole host or the home folder.
        for argument in &command.arguments {
            let text = argument.to_string_lossy();
            assert!(!text.contains("=host") && !text.contains("=home"), "{text}");
        }
        // The diagnostic flag still lands inside RetroArch's own arguments.
        let mut logged = command.arguments.clone();
        assert!(crate::launch::retroarch_launch_diagnostics::request_verbose_logging(&mut logged));
        assert_eq!(logged[2], "org.libretro.RetroArch");
        assert_eq!(logged[3], "--verbose");
        assert_eq!(logged[4], "-L");
    }

    #[test]
    fn flatpak_grants_are_the_game_folder_and_only_save_folders_outside_the_sandbox() {
        use crate::launch::installation::Access;
        let content = PathBuf::from("/games/PlayStation/Game.chd");
        let core = flatpak_core();
        let core_library = PathBuf::from(&core.full_path.display);
        let grants = |report: &RetroArchEnvironmentReport| {
            flatpak_visibility(&report.profiles[0], &core, &core_library, &content, &[])
                .expect("grantable")
                .grants()
                .iter()
                .map(|grant| (grant.path.clone(), grant.access))
                .collect::<Vec<_>>()
        };
        let game_folder = (PathBuf::from("/games/PlayStation"), Access::ReadOnly);

        // Default layout: saves, states, cores and settings all live in the
        // Flatpak's own data folder, which the sandbox already sees.
        let mut report = flatpak_report(Some("/usr/bin/flatpak"));
        assert_eq!(grants(&report), vec![game_folder.clone()]);
        report.profiles[0].save_directories = vec![
            save_directory(
                PathPurpose::Saves,
                None,
                &format!("{SANDBOX}/config/retroarch/saves"),
                SaveDirectoryStatus::Usable,
            ),
            save_directory(
                PathPurpose::SaveStates,
                None,
                &format!("{SANDBOX}/config/retroarch/states"),
                SaveDirectoryStatus::Usable,
            ),
        ];
        assert_eq!(grants(&report), vec![game_folder.clone()]);

        // The person's settings keep saves and states elsewhere: exactly
        // those two folders, read-write. A folder RetroArch cannot use, and
        // another core's override, are not exposed.
        report.profiles[0].save_directories = vec![
            save_directory(
                PathPurpose::Saves,
                None,
                "/data/retro/saves",
                SaveDirectoryStatus::Usable,
            ),
            save_directory(
                PathPurpose::SaveStates,
                None,
                "/data/retro/missing-states",
                SaveDirectoryStatus::Missing,
            ),
            save_directory(
                PathPurpose::Saves,
                Some("some_other_core"),
                "/data/retro/other-core-saves",
                SaveDirectoryStatus::Usable,
            ),
        ];
        assert_eq!(
            grants(&report),
            vec![
                game_folder.clone(),
                (PathBuf::from("/data/retro/saves"), Access::ReadWrite),
            ]
        );
        // This core's own override wins over retroarch.cfg, as in RetroArch.
        report.profiles[0].save_directories.extend([
            save_directory(
                PathPurpose::Saves,
                Some("mednafen_psx"),
                "/data/retro/psx-saves",
                SaveDirectoryStatus::Usable,
            ),
            save_directory(
                PathPurpose::SaveStates,
                Some("mednafen_psx"),
                "/data/retro/psx-states",
                SaveDirectoryStatus::Usable,
            ),
        ]);
        assert_eq!(
            grants(&report),
            vec![
                game_folder,
                (PathBuf::from("/data/retro/psx-saves"), Access::ReadWrite),
                (PathBuf::from("/data/retro/psx-states"), Access::ReadWrite),
            ]
        );
        let plan = build_retroarch_command_plan(
            &resolved(),
            &flatpak_candidate("/games/PlayStation/Game.chd"),
            &report,
        );
        assert_eq!(
            plan.command.expect("plans").arguments[..5],
            os(&[
                "run",
                "--filesystem=/games/PlayStation:ro",
                "--filesystem=/data/retro/psx-saves",
                "--filesystem=/data/retro/psx-states",
                "org.libretro.RetroArch",
            ])
        );
    }

    #[test]
    fn a_second_caller_passes_extra_flatpak_grants_to_the_same_builder() {
        use crate::launch::installation::Access;
        let prepared = VisibilityGrant {
            path: PathBuf::from("/var/tmp/emuwiz-prepared/abc"),
            access: Access::ReadOnly,
            reason: "file prepared for this launch",
        };
        let plan = build_retroarch_command_plan_with_grants(
            &resolved(),
            &flatpak_candidate("/games/PlayStation/Game.chd"),
            &flatpak_report(Some("/usr/bin/flatpak")),
            std::slice::from_ref(&prepared),
        );
        assert_eq!(
            plan.command.expect("plans").arguments,
            os(&[
                "run",
                "--filesystem=/games/PlayStation:ro",
                "--filesystem=/var/tmp/emuwiz-prepared/abc:ro",
                "org.libretro.RetroArch",
                "-L",
                "/home/player/.var/app/org.libretro.RetroArch/config/retroarch/cores/mednafen_psx_libretro.so",
                "/games/PlayStation/Game.chd",
            ])
        );

        // A core kept outside the Flatpak's data folder is refused unless the
        // caller shows its folder explicitly.
        let mut report = flatpak_report(Some("/usr/bin/flatpak"));
        report.profiles[0].cores[0].full_path =
            EncodedPath::from_path(&PathBuf::from("/opt/cores/mednafen_psx_libretro.so"));
        let unseen = build_retroarch_command_plan(
            &resolved(),
            &flatpak_candidate("/games/PlayStation/Game.chd"),
            &report,
        );
        assert!(
            refusal(
                &unseen,
                LaunchBlockerKind::RetroArchFlatpakVisibilityRefused
            )
            .contains("outside the Flatpak RetroArch's own data folder")
        );
        let shown = build_retroarch_command_plan_with_grants(
            &resolved(),
            &flatpak_candidate("/games/PlayStation/Game.chd"),
            &report,
            &[VisibilityGrant {
                path: PathBuf::from("/opt/cores"),
                access: Access::ReadOnly,
                reason: "core library folder",
            }],
        );
        assert_eq!(
            shown.command.expect("plans").arguments[..6],
            os(&[
                "run",
                "--filesystem=/games/PlayStation:ro",
                "--filesystem=/opt/cores:ro",
                "org.libretro.RetroArch",
                "-L",
                "/opt/cores/mednafen_psx_libretro.so",
            ])
        );

        // An extra grant is checked like every other: never a broad root.
        for broad in [
            "/",
            "/home",
            "/mnt",
            "/media",
            "/usr",
            "relative/dir",
            "/games/../etc",
        ] {
            let plan = build_retroarch_command_plan_with_grants(
                &resolved(),
                &flatpak_candidate("/games/PlayStation/Game.chd"),
                &flatpak_report(Some("/usr/bin/flatpak")),
                &[VisibilityGrant {
                    path: PathBuf::from(broad),
                    access: Access::ReadWrite,
                    reason: "test",
                }],
            );
            refusal(&plan, LaunchBlockerKind::RetroArchFlatpakVisibilityRefused);
        }
    }

    #[test]
    fn flatpak_without_a_flatpak_program_or_installation_is_refused() {
        let content = "/games/PlayStation/Game.chd";
        let no_program = build_retroarch_command_plan(
            &resolved(),
            &flatpak_candidate(content),
            &flatpak_report(None),
        );
        assert!(
            refusal(&no_program, LaunchBlockerKind::RetroArchExecutableMissing)
                .contains("no `flatpak` program was found on PATH")
        );

        // Settings and cores left behind by an uninstalled Flatpak are not an
        // installation, whatever is on PATH.
        let mut removed = flatpak_report(Some("/usr/bin/flatpak"));
        removed.profiles[0].evidence.flatpak_metadata_found = false;
        let plan = build_retroarch_command_plan(&resolved(), &flatpak_candidate(content), &removed);
        assert!(
            refusal(&plan, LaunchBlockerKind::RetroArchExecutableMissing)
                .contains("is not installed for this user")
        );

        // A launcher script recorded as evidence is never what gets started.
        let mut wrapper_only = flatpak_report(None);
        wrapper_only.profiles[0].evidence.executables = vec![EncodedPath::from_path(
            &PathBuf::from("/home/player/bin/retroarch"),
        )];
        let plan =
            build_retroarch_command_plan(&resolved(), &flatpak_candidate(content), &wrapper_only);
        refusal(&plan, LaunchBlockerKind::RetroArchExecutableMissing);

        let mut relative = flatpak_report(Some("bin/flatpak"));
        let plan =
            build_retroarch_command_plan(&resolved(), &flatpak_candidate(content), &relative);
        refusal(&plan, LaunchBlockerKind::RetroArchExecutableMissing);
        relative.profiles[0].evidence.flatpak_program = Some(EncodedPath {
            display: "/usr/bin/flatpak\u{fffd}".to_string(),
            lossy: true,
        });
        let plan =
            build_retroarch_command_plan(&resolved(), &flatpak_candidate(content), &relative);
        refusal(&plan, LaunchBlockerKind::RetroArchPathNotExact);
    }

    #[test]
    fn flatpak_content_that_cannot_be_shown_narrowly_is_refused() {
        use std::os::unix::ffi::OsStringExt;
        let report = flatpak_report(Some("/usr/bin/flatpak"));
        let plan_for = |content: PathBuf| {
            let mut selected = flatpak_candidate("/unused");
            selected.content.resolved_path = Some(content);
            build_retroarch_command_plan(&resolved(), &selected, &report)
        };
        // A game directly in a broad location would expose that whole
        // location: `/`, a drive's mount parent, `/home`, `/tmp`.
        for content in [
            "/Game.chd",
            "/mnt/Game.chd",
            "/media/Game.chd",
            "/home/Game.chd",
            "/tmp/Game.chd",
        ] {
            let detail = refusal(
                &plan_for(PathBuf::from(content)),
                LaunchBlockerKind::RetroArchFlatpakVisibilityRefused,
            );
            assert!(
                detail.contains("broad host location"),
                "{content}: {detail}"
            );
            assert!(detail.contains("one game folder at a time"), "{detail}");
        }
        // Paths Flatpak would misparse, or that are not exact.
        let detail = refusal(
            &plan_for(PathBuf::from("/games/Disc: Two/Game.chd")),
            LaunchBlockerKind::RetroArchFlatpakVisibilityRefused,
        );
        assert!(detail.contains("misparse"), "{detail}");
        let non_utf8 = PathBuf::from(OsString::from_vec(b"/games/\xff\xfe/Game.chd".to_vec()));
        let detail = refusal(
            &plan_for(non_utf8),
            LaunchBlockerKind::RetroArchFlatpakVisibilityRefused,
        );
        assert!(detail.contains("not UTF-8"), "{detail}");
        let detail = refusal(
            &plan_for(PathBuf::from("/games/PlayStation/../../etc/Game.chd")),
            LaunchBlockerKind::RetroArchFlatpakVisibilityRefused,
        );
        assert!(detail.contains("not normalised"), "{detail}");
        refusal(
            &plan_for(PathBuf::from("games/Game.chd")),
            LaunchBlockerKind::RetroArchFlatpakVisibilityRefused,
        );
    }

    #[test]
    fn flatpak_plans_private_working_copy_games_and_refuses_unexpected_profile_layouts() {
        let report = flatpak_report(Some("/usr/bin/flatpak"));
        let core = flatpak_core();
        let core_library = PathBuf::from(&core.full_path.display);
        // Games swapped for a private writable copy at the last moment are
        // planned like any other: the library folder read-only. The copy's
        // own folder is added when the copy is made, by
        // `flatpak_arguments_with_private_copy`.
        for content in [
            "/games/Amiga/Game.hdf",
            "/games/C64/Game.d64",
            "/games/CPC/Game.dsk",
            "/games/PC88/Game.d88",
            "/games/PlayStation/Game.chd",
        ] {
            let visibility = flatpak_visibility(
                &report.profiles[0],
                &core,
                &core_library,
                &PathBuf::from(content),
                &[],
            )
            .expect(content);
            assert_eq!(visibility.grants().len(), 1, "{content}");
            assert_eq!(
                visibility.grants()[0].access,
                crate::launch::installation::Access::ReadOnly
            );
        }

        // A "Flatpak" profile whose settings are not in the Flatpak's own
        // data folder: what the sandbox sees cannot be established.
        let mut odd = flatpak_report(Some("/usr/bin/flatpak"));
        odd.profiles[0].config_directory.path =
            EncodedPath::from_path(&PathBuf::from("/home/player/.config/retroarch"));
        let plan = build_retroarch_command_plan(
            &resolved(),
            &flatpak_candidate("/games/PlayStation/Game.chd"),
            &odd,
        );
        assert!(
            refusal(&plan, LaunchBlockerKind::RetroArchFlatpakVisibilityRefused)
                .contains("cannot be established")
        );

        // A lossy save folder cannot be granted exactly.
        let mut lossy = flatpak_report(Some("/usr/bin/flatpak"));
        let mut finding = save_directory(
            PathPurpose::Saves,
            None,
            "/data/saves\u{fffd}",
            SaveDirectoryStatus::Usable,
        );
        finding.directory.as_mut().unwrap().lossy = true;
        lossy.profiles[0].save_directories = vec![finding];
        let plan = build_retroarch_command_plan(
            &resolved(),
            &flatpak_candidate("/games/PlayStation/Game.chd"),
            &lossy,
        );
        refusal(&plan, LaunchBlockerKind::RetroArchPathNotExact);
    }

    #[test]
    fn a_private_copy_is_added_read_write_to_the_planned_flatpak_command_only() {
        let planned = os(&[
            "run",
            "--filesystem=/games/C64:ro",
            "--filesystem=/data/saves",
            "org.libretro.RetroArch",
            "-L",
            "/core.so",
            "/data/emuwiz/game-working/0123/Game.d64",
        ]);
        let folders = [
            PathBuf::from("/data/emuwiz/game-working/0123"),
            PathBuf::from("/data/emuwiz/game-working/by-name/4567"),
            PathBuf::from("/data/emuwiz/game-working/0123"),
        ];
        assert_eq!(
            flatpak_arguments_with_private_copy(&planned, &folders).unwrap(),
            os(&[
                "run",
                "--filesystem=/games/C64:ro",
                "--filesystem=/data/saves",
                "--filesystem=/data/emuwiz/game-working/0123",
                "--filesystem=/data/emuwiz/game-working/by-name/4567",
                "org.libretro.RetroArch",
                "-L",
                "/core.so",
                "/data/emuwiz/game-working/0123/Game.d64",
            ])
        );
        // A copy kept in the folder that was planned read-only becomes
        // writable instead of being listed twice.
        let same =
            flatpak_arguments_with_private_copy(&planned, &[PathBuf::from("/games/C64")]).unwrap();
        assert_eq!(same[1], OsString::from("--filesystem=/data/saves"));
        assert_eq!(same[2], OsString::from("--filesystem=/games/C64"));
        assert_eq!(same.len(), planned.len());
        // Never a broad location, and never a command that is not the
        // planned `flatpak run`.
        for broad in ["/", "/home", "/tmp", "/mnt", "relative/copy"] {
            assert!(
                flatpak_arguments_with_private_copy(&planned, &[PathBuf::from(broad)]).is_err(),
                "{broad}"
            );
        }
        for odd in [
            os(&["-L", "/core.so", "/game"]),
            os(&["run", "--command=sh", "org.libretro.RetroArch", "/game"]),
            os(&["run", "--filesystem=/games:ro", "-L", "/core.so", "/game"]),
        ] {
            assert!(
                flatpak_arguments_with_private_copy(&odd, &[PathBuf::from("/data/copy")]).is_err(),
                "{odd:?}"
            );
        }
    }

    #[test]
    fn native_and_appimage_argv_are_unchanged_and_ignore_flatpak_grants() {
        use crate::emulator_environment::retroarch::{AppImageCandidate, ConfigAssociation};
        use crate::launch::installation::Access;
        let grants = [VisibilityGrant {
            path: PathBuf::from("/var/tmp/emuwiz-prepared/abc"),
            access: Access::ReadWrite,
            reason: "ignored outside Flatpak",
        }];
        let content = "/games/Final Fantasy VII.chd";

        let native = report(
            vec!["/usr/bin/retroarch"],
            vec![core("mednafen_psx", Some("PlayStation"))],
        );
        let plain =
            build_retroarch_command_plan(&resolved(), &candidate(Some(content.into())), &native);
        let with = build_retroarch_command_plan_with_grants(
            &resolved(),
            &candidate(Some(content.into())),
            &native,
            &grants,
        );
        assert_eq!(plain, with);
        let command = plain.command.expect("native plans");
        assert_eq!(command.executable, PathBuf::from("/usr/bin/retroarch"));
        assert_eq!(
            command.arguments,
            os(&["-L", "/retroarch/cores/mednafen_psx_libretro.so", content])
        );

        let mut appimage = report(Vec::new(), vec![core("mednafen_psx", Some("PlayStation"))]);
        appimage.profiles[0].profile_kind = ProfileKind::AppImage;
        appimage.profiles[0].app_images = vec![AppImageCandidate {
            path: EncodedPath::from_path(&PathBuf::from("/apps/RetroArch.AppImage")),
            probe: FsProbe::PresentFile,
            executable: Some(ExecutableState::Executable),
            filename_evidence: true,
            desktop_evidence: Vec::new(),
            confidence: AppImageIdentificationConfidence::Exact,
            config_association: ConfigAssociation::SharesNativeProfile,
        }];
        let mut selected = candidate(Some(content.into()));
        selected.target = LaunchTarget::RetroArchCore {
            profile: ProfileRef {
                profile_kind: ProfileKind::AppImage,
                scope: ProfileScope::User,
            },
            core_stem: "mednafen_psx".to_string(),
            platform_id: "PSX",
        };
        let plain = build_retroarch_command_plan(&resolved(), &selected, &appimage);
        let with =
            build_retroarch_command_plan_with_grants(&resolved(), &selected, &appimage, &grants);
        assert_eq!(plain, with);
        let command = plain.command.expect("AppImage plans");
        assert_eq!(
            command.executable,
            PathBuf::from("/apps/RetroArch.AppImage")
        );
        assert_eq!(
            command.arguments,
            os(&[
                "--config",
                "/retroarch/retroarch.cfg",
                "-L",
                "/retroarch/cores/mednafen_psx_libretro.so",
                content,
            ])
        );
    }

    #[test]
    fn several_different_native_copies_name_the_first_on_path_and_one_program_stays_silent() {
        let profile = |paths: Vec<&str>| report(paths, Vec::new()).profiles.remove(0);
        // Two different programs and no saved choice: the first is named.
        assert_eq!(
            unchosen_native_copy(&profile(vec![
                "/usr/bin/retroarch",
                "/opt/retroarch/retroarch"
            ])),
            Some(PathBuf::from("/usr/bin/retroarch"))
        );
        // One program, or the same program listed twice: nothing to say.
        assert_eq!(
            unchosen_native_copy(&profile(vec!["/usr/bin/retroarch"])),
            None
        );
        assert_eq!(
            unchosen_native_copy(&profile(vec!["/usr/bin/retroarch", "/usr/bin/retroarch"])),
            None
        );
    }
}
