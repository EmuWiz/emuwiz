//! First supported slice of real native DuckStation launch execution:
//! safely revalidating and spawning exactly one native DuckStation process
//! for one direct, loose, regular PS1 content file.
//!
//! # Scope (first slice)
//!
//! - Native, AppImage (portable or not) and Flatpak DuckStation installs,
//!   as resolved by
//!   [`crate::patch_manager::resolve_duckstation_native_launch_binding`]
//!   (see [`crate::launch::installation`] for how each is started).
//!   `Explicit` profiles, and any profile the binding itself refuses, are
//!   never attempted.
//! - `PSX` only - the only platform
//!   [`crate::launch::duckstation_command::DUCKSTATION_SUPPORTED_PLATFORM_ID`]
//!   names in this phase.
//! - One direct loose regular `.iso`, validated complete `.cue`/`.bin`, or
//!   `.chd` file - no archive members, no mounted content. See
//!   `duckstation_command`'s own module doc for the validation contract.
//! - A verified PS1 serial is always required.
//! - Strictly [`LaunchReadiness::Ready`] - `ReadyWithWarnings` and
//!   `Blocked` are both refused, never silently accepted.
//! - Exactly one requested, already-discovered DuckStation profile, matched
//!   by profile id - never a silent substitution of a different profile or
//!   executable the fresh discovery happened to also find.
//!
//! # Exact argv contract, and why `-batch`
//!
//! `[duckstation-qt] -batch -- [content]`. Proven from the current upstream
//! `stenzek/duckstation` source (`src/duckstation-qt/qthost.cpp`'s argument
//! parser - see `duckstation_local.rs`'s own binding doc comment for the
//! full citation): `-batch` "enables batch mode (exits after powering
//! off)". Without it, closing a game returns to DuckStation's own open
//! game-list frontend window rather than exiting the process, so a watcher
//! modeled on "the process exits when the play session ends" (the same
//! model RetroArch/Dolphin/PCSX2 already use) would never observe a normal
//! exit - only a user-initiated quit of the whole frontend. `-batch` does
//! not change anything about the emulated game itself while it is running,
//! only what the frontend does after the console powers off, so this is a
//! safe, non-behavior-altering choice for the watcher's benefit. `--`
//! guarantees the trailing content path is always parsed as the boot
//! filename, never as a flag, even if a future content path happens to
//! start with `-`.
//!
//! # What this module is not
//!
//! - It never builds a GUI Launch button and is not wired to one yet.
//! - It never launches `Explicit` DuckStation,
//!   RetroArch, Dolphin, or PCSX2.
//! - It never touches cheats, mods, RomM, DAT, Library View History, ES-DE
//!   writes, or the shared transaction system.
//! - It never interprets a shell: every process is spawned via
//!   [`std::process::Command::new`] plus [`std::process::Command::args`]
//!   (see [`crate::launch::process_spawn::spawn_watched_process`]), never
//!   `sh -c` and never one concatenated command string.
//! - It never re-derives argv itself - the exact executable/argument list
//!   always comes from
//!   [`crate::launch::duckstation_command::build_duckstation_command_plan`],
//!   rebuilt fresh from a freshly re-validated identity/content/profile/
//!   binding (see [`preflight_duckstation_launch`]'s own doc comment for
//!   exactly why the old readiness a caller may have seen earlier is never
//!   trusted alone).
//! - It never adds an automatic timeout, kill, or relaunch - DuckStation is
//!   a long-running, user-facing process the caller owns; see
//!   [`LaunchedDuckStationProcess`]'s own doc comment.
//! - It never downloads a DAT, fabricates firmware evidence, or treats
//!   missing/filename-only BIOS evidence as `Verified` - firmware evidence
//!   is always an already-loaded `&[FirmwareIdentityRecord]` slice the
//!   caller supplies; see step 8 below.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::dat::firmware_evidence::FirmwareIdentityRecord;
use crate::emulator_environment::retroarch::RetroArchEnvironmentReport;
use crate::launch::duckstation_command::{
    DUCKSTATION_SUPPORTED_PLATFORM_ID, DuckStationCommand, build_duckstation_command_plan,
    direct_ps1_extension,
};
use crate::launch::evidence_bridge::canonical_identity_from_game_report;
use crate::launch::input_projection::VerifiedIdentityFact;
use crate::launch::integration::{
    DiscoveredStandaloneProfile, LaunchPlanResults, build_launch_plan_from_results,
};
use crate::launch::planning::{
    CanonicalIdentityStatus, LaunchContainerKind, LaunchContentKind, LaunchContentRef, LaunchTarget,
};
use crate::launch::process_spawn::{self, CapturedFileIdentity, ProcessExitReport, WatchedProcess};
use crate::launch::readiness::LaunchReadiness;
use crate::patch_manager::{
    DuckStationGameRequest, DuckStationProfileDiscoveryRoots, DuckStationUserDirectoryMode,
    discover_duckstation_profiles, inspect_duckstation_game_with_firmware_evidence,
    resolve_duckstation_native_launch_binding,
};

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

/// The narrow, immutable set of facts identifying exactly which
/// user-authorized native DuckStation launch is being requested. Never an
/// arbitrary command string - every field here only ever *selects* which
/// already-discovered profile/binding to revalidate and launch; none of it
/// is ever passed to a shell or used to build argv directly (see
/// [`preflight_duckstation_launch`]).
///
/// `expected_platform_id`/`expected_game_key` are the caller's already
/// approved [`CanonicalIdentityStatus::Resolved`] fields, re-checked fresh
/// at preflight time. `expected_ps1_serial` is the verified PS1 serial the
/// caller already approved - re-checked fresh at preflight time.
///
/// `expected_executable`/`expected_user_directory_mode` are the exact
/// launch binding facts the user was shown at readiness time. A freshly
/// resolved binding that differs from either is treated as drift and
/// refused rather than silently substituted - see step 7 of
/// [`preflight_duckstation_launch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuckStationLaunchRequest {
    /// The exact sheet and ordered companions shown in the reviewed CUE
    /// preview. Required for CUE/BIN; absent for single-file ISO/CHD.
    pub expected_cue_members: Option<Vec<crate::identity_source::hashing::FileFingerprint>>,
    /// The exact, direct content file the user selected - never an outer
    /// archive path and never a mount point.
    pub selected_content_path: PathBuf,
    pub expected_platform_id: String,
    pub expected_game_key: String,
    pub expected_ps1_serial: String,
    /// Which discovered [`crate::patch_manager::DuckStationProfile::profile_id`]
    /// the binding must belong to.
    pub profile_id: String,
    pub expected_executable: PathBuf,
    pub expected_user_directory_mode: DuckStationUserDirectoryMode,
    /// Native, AppImage or Flatpak, as shown at readiness time.
    pub expected_installation: crate::launch::installation::LaunchInstallation,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuckStationLaunchPreflightErrorKind {
    /// The requested content path is not absolute.
    ContentPathNotAbsolute,
    /// The requested content path does not exist or could not be
    /// inspected.
    ContentNotFound,
    /// The requested content path is a symlink.
    ContentIsSymlink,
    /// The requested content path is not a regular file.
    ContentNotRegularFile,
    /// The requested content path is itself a mount-input archive
    /// (zip/7z/rar) - an outer archive path is never a runnable content
    /// path in this module.
    ContentRequiresMount,
    /// The requested content path is not a direct `.iso`/`.chd` file.
    ContentFormatUnsupported,
    /// Fresh re-inspection produced `Unknown` or `Conflicting` identity -
    /// never resolved to one trustworthy answer.
    IdentityUnresolved,
    /// Fresh identity resolved, but its platform or game key differs from
    /// what the request expected - the content at this path is not the
    /// game the user approved, or it is not `PSX`.
    IdentityMismatch,
    /// Fresh re-inspection found no verified PS1 serial for this content.
    Ps1SerialUnavailable,
    /// Fresh re-inspection found a verified PS1 serial, but it differs from
    /// `request.expected_ps1_serial`.
    Ps1SerialMismatch,
    /// Fresh DuckStation profile discovery itself failed (e.g. no home
    /// directory could be determined).
    DiscoveryFailed,
    /// No discovered DuckStation profile matches
    /// [`DuckStationLaunchRequest::profile_id`] - never substituted with a
    /// different profile.
    ProfileNotFound,
    /// [`resolve_duckstation_native_launch_binding`] itself refused to
    /// produce a binding for the matched profile.
    BindingUnavailable,
    /// The freshly resolved binding's executable/user-directory mode no
    /// longer matches what the request expected - the binding drifted
    /// between readiness time and this click, so it is never silently
    /// substituted.
    BindingDrift,
    /// No candidate in the freshly rebuilt plan matches the requested
    /// DuckStation profile.
    RequestedCandidateNotFound,
    /// The matched candidate's own readiness is not exactly
    /// [`LaunchReadiness::Ready`] - covers both `ReadyWithWarnings` and
    /// `Blocked`. This is also what a not-`Verified` BIOS surfaces as: the
    /// existing readiness projection (`duckstation_firmware_readiness`)
    /// only ever reports `FirmwareReadiness::Verified` when
    /// [`crate::patch_manager::DuckStationBiosVerificationOutcome::Verified`]
    /// was genuinely produced, and any other firmware state keeps the
    /// candidate from reaching strict `Ready` - see step 8's own doc
    /// comment.
    CandidateNotReady,
    /// The matched candidate's content is not the narrow, direct,
    /// non-mounted plain-file shape this phase supports, even though its
    /// readiness reported `Ready` - defense in depth against a future
    /// planner change silently widening what counts as "Ready".
    CandidateContentUnsupported,
    /// [`build_duckstation_command_plan`] itself reported blockers.
    CommandBlocked,
    /// [`build_duckstation_command_plan`] reported no blockers but also no
    /// command - should be unreachable given the checks above, but never
    /// assumed.
    CommandMissing,
    /// The resolved executable no longer exists.
    ExecutableMissing,
    /// The resolved executable is a symlink or not a regular file.
    ExecutableUnsafe,
    /// The resolved executable is not marked executable.
    ExecutableNotExecutable,
    /// The content file's filesystem identity at the final pre-spawn check
    /// no longer matches what was captured earlier in this same preflight
    /// call - the file was swapped underneath the launch.
    ContentChangedBeforeSpawn,
    /// A verified multi-disc playlist was planned at Preview but could not be
    /// staged or re-verified (a disc changed, the set is no longer verified,
    /// the playlist could not be written, or the command could not take it).
    /// The launch is refused rather than silently starting a single disc.
    MultiDiscPlaylistRefused,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuckStationLaunchPreflightError {
    pub kind: DuckStationLaunchPreflightErrorKind,
    pub detail: String,
}

fn preflight_error(
    kind: DuckStationLaunchPreflightErrorKind,
    detail: impl Into<String>,
) -> DuckStationLaunchPreflightError {
    DuckStationLaunchPreflightError {
        kind,
        detail: detail.into(),
    }
}

#[derive(Debug)]
pub enum DuckStationLaunchSpawnError {
    Spawn(std::io::Error),
}

#[derive(Debug)]
pub enum DuckStationLaunchExecutionError {
    Preflight(DuckStationLaunchPreflightError),
    Spawn(DuckStationLaunchSpawnError),
}

impl From<DuckStationLaunchPreflightError> for DuckStationLaunchExecutionError {
    fn from(error: DuckStationLaunchPreflightError) -> Self {
        Self::Preflight(error)
    }
}

impl From<DuckStationLaunchSpawnError> for DuckStationLaunchExecutionError {
    fn from(error: DuckStationLaunchSpawnError) -> Self {
        Self::Spawn(error)
    }
}

// ---------------------------------------------------------------------------
// Preflight
// ---------------------------------------------------------------------------

/// Capture one complete CUE release for an existing typed launch request.
/// No hashes are invented: the shared filesystem fingerprints retain inode,
/// device, nanosecond modification time and change time, including rewrites
/// whose modification time was restored. Nothing is written.
pub fn capture_duckstation_cue_release(
    cue: &Path,
) -> Result<Vec<crate::identity_source::hashing::FileFingerprint>, DuckStationLaunchPreflightError>
{
    // A linked sheet is read where it really is, with its tracks beside it
    // (resolved through the shared link gate); the receipt is of those files.
    let real_cue = match crate::launch::linked_content::linked_real_file(cue) {
        Some(real) => real.map_err(|detail| {
            preflight_error(
                DuckStationLaunchPreflightErrorKind::ContentIsSymlink,
                detail,
            )
        })?,
        None => cue.to_path_buf(),
    };
    let cue = real_cue.as_path();
    let disc = crate::ingestion::ps1_cue_disc::inspect_ps1_cue_disc(cue).map_err(|error| {
        preflight_error(
            DuckStationLaunchPreflightErrorKind::ContentFormatUnsupported,
            format!("CUE/BIN release is incomplete or unsafe: {error}"),
        )
    })?;
    let mut result = Vec::new();
    for path in std::iter::once(cue.to_path_buf()).chain(disc.companions) {
        if !fs::symlink_metadata(&path)
            .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        {
            return Err(preflight_error(
                DuckStationLaunchPreflightErrorKind::ContentFormatUnsupported,
                format!(
                    "CUE/BIN member is no longer a regular file: {}",
                    path.display()
                ),
            ));
        }
        let fingerprint = crate::identity_source::hashing::FileFingerprint::observe(&path)
            .ok_or_else(|| {
                preflight_error(
                    DuckStationLaunchPreflightErrorKind::ContentFormatUnsupported,
                    format!("CUE/BIN member cannot be inspected: {}", path.display()),
                )
            })?;
        result.push(fingerprint);
    }
    Ok(result)
}

/// Live-revalidates `request` from scratch and returns the exact,
/// freshly-rebuilt [`DuckStationCommand`] safe to spawn - or refuses with a
/// [`DuckStationLaunchPreflightError`] naming exactly why.
///
/// # Why nothing from before this call is trusted
///
/// See [`crate::launch::execution::preflight_retroarch_launch`]'s own doc
/// comment for the general rationale; the same reasoning applies here - the
/// content file, the DuckStation installation, and even the profile's user
/// directory can all have changed between whenever the user was shown
/// "Ready" and the moment they click Launch.
///
/// # Sequence
///
/// 1. `request.selected_content_path` must be absolute.
/// 2. The content must exist, not be a symlink, be a regular file, not be
///    an outer archive/mount-input path, and have a `.iso`, `.cue`, or `.chd`
///    extension.
/// 3. A [`CapturedFileIdentity`] is captured from the content's current
///    metadata.
/// 4. The content is freshly re-identified via
///    [`inspect_catalogued_game_identity`] (never a caller-supplied old
///    report); the result must resolve to exactly
///    [`DUCKSTATION_SUPPORTED_PLATFORM_ID`]/`request.expected_game_key`,
///    and a verified PS1 serial matching `request.expected_ps1_serial`
///    must be present among the fresh evidence.
/// 5. DuckStation profiles are freshly rediscovered via
///    [`discover_duckstation_profiles`] - never a caller's cached
///    discovery.
/// 6. The profile whose id exactly equals `request.profile_id` is found -
///    never substituted with a different one.
/// 7. [`resolve_duckstation_native_launch_binding`] is called fresh
///    against that profile; its executable and user-directory mode must
///    exactly equal
///    `request.expected_executable`/`expected_user_directory_mode` -
///    otherwise this is `BindingDrift`, which also naturally catches a
///    `portable.txt`/`settings.ini` file having appeared beside the
///    executable since readiness time (the resolver itself would then
///    refuse to bind at all, surfacing as `BindingUnavailable` instead).
/// 8. The standalone launch plan is rebuilt via the existing
///    [`build_launch_plan_from_results`] integration entry point (a single
///    [`DiscoveredStandaloneProfile::duckstation`] projected from the
///    matched profile and a fresh
///    [`inspect_duckstation_game_with_firmware_evidence`] call, so BIOS
///    readiness is genuinely `Verified` whenever the selected BIOS matches
///    `firmware_evidence`, not merely present - see
///    `crate::patch_manager::duckstation_firmware`'s own module doc
///    comment). The resulting candidate must be exactly
///    [`LaunchReadiness::Ready`] (which is unreachable unless the BIOS
///    genuinely verified, per the existing `duckstation_firmware_readiness`
///    projection) and still the narrow direct-plain-file shape this phase
///    supports.
/// 9. [`build_duckstation_command_plan`] is rebuilt from the fresh
///    identity/serial/candidate/binding; it must report no blockers and a
///    command.
/// 10. Immediately before returning: the executable is re-checked to still
///     exist, not be a symlink, be a regular file, and be marked
///     executable; the content is re-inspected once more and its
///     [`CapturedFileIdentity`] must still equal the one captured in step
///     3.
pub fn preflight_duckstation_launch(
    request: &DuckStationLaunchRequest,
    roots: &DuckStationProfileDiscoveryRoots,
    firmware_evidence: &[FirmwareIdentityRecord],
) -> Result<DuckStationCommand, DuckStationLaunchPreflightError> {
    // --- 1-3: content path facts + identity capture ---
    let content_path = &request.selected_content_path;
    if !content_path.is_absolute() {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::ContentPathNotAbsolute,
            "requested content path is not absolute",
        ));
    }
    let content_identity = inspect_and_capture_content_identity(content_path)?;
    let cue_bin_release = content_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("cue"));
    let reviewed_cue = if cue_bin_release {
        let observed = capture_duckstation_cue_release(content_path)?;
        if request.expected_cue_members.as_ref() != Some(&observed) {
            return Err(preflight_error(
                DuckStationLaunchPreflightErrorKind::ContentChangedBeforeSpawn,
                "CUE/BIN files changed since the launch preview, or no reviewed file receipt was supplied. Recheck the CUE/BIN files before launching.",
            ));
        }
        Some(observed)
    } else {
        None
    };

    // --- 4: fresh identity re-inspection + verified PS1 serial ---
    let (identity_status, facts, verified_serial) = fresh_identity_status(content_path, request)?;

    // The reviewed CUE receipt above validates every companion, independently
    // of the fresh PS1 serial check; neither check substitutes for the other.

    // --- 5-6: fresh profile discovery, find the exact requested profile ---
    let discovery = discover_duckstation_profiles(roots);
    let profile = discovery
        .profiles
        .iter()
        .find(|profile| profile.profile_id == request.profile_id)
        .ok_or_else(|| {
            preflight_error(
                DuckStationLaunchPreflightErrorKind::ProfileNotFound,
                "no freshly discovered DuckStation profile matches the requested profile id",
            )
        })?;

    // --- 7: fresh launch binding, refuse silent substitution ---
    let binding_result = resolve_duckstation_native_launch_binding(profile, roots);
    let binding = binding_result.as_ref().map_err(|error| {
        preflight_error(
            DuckStationLaunchPreflightErrorKind::BindingUnavailable,
            format!("{:?}: {}", error.kind, error.detail),
        )
    })?;
    if binding.executable != request.expected_executable
        || binding.user_directory_mode != request.expected_user_directory_mode
        || binding.installation != request.expected_installation
    {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::BindingDrift,
            "the freshly resolved launch binding no longer matches the user-authorized \
             executable/user-directory mode",
        ));
    }

    // --- 8: rebuild the plan via the existing integration entry point ---
    let content_ref = LaunchContentRef {
        kind: Some(LaunchContentKind::OpticalDisc),
        container: Some(if cue_bin_release {
            LaunchContainerKind::CueBin
        } else {
            LaunchContainerKind::PlainFile
        }),
        resolved_path: Some(content_path.clone()),
        requires_mount: false,
        provenance: "duckstation launch execution preflight: revalidated direct regular file"
            .to_string(),
    };
    let inspection_with_firmware = inspect_duckstation_game_with_firmware_evidence(
        profile,
        &DuckStationGameRequest {
            verified_ps1_serial: Some(verified_serial.clone()),
            emulator_serial: None,
            disc_contexts: Vec::new(),
            playlist_path: None,
        },
        firmware_evidence,
    );
    let standalone_profiles = [DiscoveredStandaloneProfile::duckstation(
        profile,
        &inspection_with_firmware.inspection,
    )];
    let empty_retroarch = RetroArchEnvironmentReport {
        format_version: 1,
        profiles: Vec::new(),
        diagnostics: Vec::new(),
    };
    let plan = build_launch_plan_from_results(&LaunchPlanResults {
        identity: &identity_status,
        verified_identity_facts: &facts,
        content: &content_ref,
        standalone_profiles: &standalone_profiles,
        retroarch: &empty_retroarch,
        remembered: &[],
    });
    let candidate = plan
        .candidates
        .iter()
        .find(|candidate| match &candidate.target {
            LaunchTarget::Standalone {
                adapter_id,
                profile_id,
                ..
            } => *adapter_id == "duckstation" && *profile_id == request.profile_id,
            LaunchTarget::RetroArchCore { .. } => false,
        })
        .ok_or_else(|| {
            preflight_error(
                DuckStationLaunchPreflightErrorKind::RequestedCandidateNotFound,
                "no candidate in the freshly rebuilt plan matches the requested DuckStation \
                 profile",
            )
        })?;

    // --- strict readiness + content-shape gate ---
    if candidate.readiness != LaunchReadiness::Ready {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::CandidateNotReady,
            format!(
                "requested candidate readiness is {:?}, not exactly Ready",
                candidate.readiness
            ),
        ));
    }
    if !matches!(
        candidate.content.container,
        Some(LaunchContainerKind::PlainFile | LaunchContainerKind::CueBin)
    ) || candidate.content.requires_mount
        || !candidate.content.has_runnable_path()
    {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::CandidateContentUnsupported,
            "candidate content is not a direct, non-mounted plain file",
        ));
    }

    // --- 9: rebuild the command plan ---
    let command_plan = build_duckstation_command_plan(
        &identity_status,
        Some(&verified_serial),
        candidate,
        &binding_result,
    );
    if !command_plan.blockers.is_empty() {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::CommandBlocked,
            format!(
                "command plan reported {} blocker(s)",
                command_plan.blockers.len()
            ),
        ));
    }
    let command = command_plan.command.ok_or_else(|| {
        preflight_error(
            DuckStationLaunchPreflightErrorKind::CommandMissing,
            "command plan reported no blockers but also no command",
        )
    })?;

    // --- 10: recheck immediately before spawn ---
    recheck_executable(&command.executable)?;
    let current_identity = inspect_and_capture_content_identity(&command.selection.content_path)?;
    if current_identity != content_identity {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::ContentChangedBeforeSpawn,
            "content file changed during preflight",
        ));
    }

    if let Some(expected) = reviewed_cue
        && capture_duckstation_cue_release(content_path)? != expected
    {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::ContentChangedBeforeSpawn,
            "CUE/BIN files changed during preflight. Recheck the files before launching.",
        ));
    }
    Ok(command)
}

fn inspect_and_capture_content_identity(
    path: &Path,
) -> Result<CapturedFileIdentity, DuckStationLaunchPreflightError> {
    let metadata = fs::symlink_metadata(path).map_err(|io_error| {
        preflight_error(
            DuckStationLaunchPreflightErrorKind::ContentNotFound,
            format!("{}: {io_error}", path.display()),
        )
    })?;
    // A library link (the file itself, or a followed folder above it): the
    // game is read through it and never written. What is bound is the
    // opened target, through the shared link gate, so the re-check before
    // the start compares the game itself. The emulator is still given the
    // row path, so anything it names after the content keeps its name.
    let linked = crate::launch::linked_content::linked_file_identity(path)
        .transpose()
        .map_err(|detail| {
            preflight_error(
                DuckStationLaunchPreflightErrorKind::ContentIsSymlink,
                detail,
            )
        })?;
    if linked.is_none() && !metadata.is_file() {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::ContentNotRegularFile,
            "content path is not a regular file",
        ));
    }
    if crate::archive_kind(path).is_some_and(|kind| kind.is_mount_input()) {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::ContentRequiresMount,
            "content path is an outer archive/mount-input path, not direct content",
        ));
    }
    if !direct_ps1_extension(path) {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::ContentFormatUnsupported,
            "only a direct .iso, .cue, or .chd file is supported by this native DuckStation launch \
             slice",
        ));
    }
    Ok(linked.unwrap_or_else(|| CapturedFileIdentity::capture(&metadata)))
}

fn fresh_identity_status(
    content_path: &Path,
    request: &DuckStationLaunchRequest,
) -> Result<
    (CanonicalIdentityStatus, Vec<VerifiedIdentityFact>, String),
    DuckStationLaunchPreflightError,
> {
    // `inspect_catalogued_game_identity`, not the plain `inspect_game_identity` -
    // this request only ever exists because the game was already
    // catalogued/identified earlier; the platform hint here is fixed to
    // this slice's own supported platform, never derived from this path's
    // name or extension.
    let report = crate::launch::linked_content::inspect_row_identity(
        content_path,
        Some(DUCKSTATION_SUPPORTED_PLATFORM_ID),
    );
    let (identity_status, facts) = canonical_identity_from_game_report(&report);
    match &identity_status {
        CanonicalIdentityStatus::Resolved(resolved) => {
            if resolved.platform_id != DUCKSTATION_SUPPORTED_PLATFORM_ID
                || resolved.platform_id != request.expected_platform_id
                || resolved.game_key != request.expected_game_key
            {
                return Err(preflight_error(
                    DuckStationLaunchPreflightErrorKind::IdentityMismatch,
                    if report.read_out_of_turn() {
                        crate::identity_source::mounted_reads::NOT_NOW.into()
                    } else {
                        format!(
                            "resolved identity {}/{} does not match expected {}/{}",
                            resolved.platform_id,
                            resolved.game_key,
                            request.expected_platform_id,
                            request.expected_game_key
                        )
                    },
                ));
            }
        }
        CanonicalIdentityStatus::Unknown | CanonicalIdentityStatus::Conflicting => {
            return Err(preflight_error(
                DuckStationLaunchPreflightErrorKind::IdentityUnresolved,
                if report.read_out_of_turn() {
                    crate::identity_source::mounted_reads::NOT_NOW.into()
                } else {
                    format!("fresh identity re-inspection produced {identity_status:?}")
                },
            ));
        }
    }
    let serial = facts.iter().find_map(|fact| match fact {
        VerifiedIdentityFact::Ps1Serial(value) => Some(value.clone()),
        _ => None,
    });
    let Some(serial) = serial else {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::Ps1SerialUnavailable,
            "fresh identity re-inspection found no verified PS1 serial for this content",
        ));
    };
    if serial != request.expected_ps1_serial {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::Ps1SerialMismatch,
            format!(
                "resolved PS1 serial {serial} does not match expected {}",
                request.expected_ps1_serial
            ),
        ));
    }
    Ok((identity_status, facts, serial))
}

fn recheck_executable(path: &Path) -> Result<(), DuckStationLaunchPreflightError> {
    let metadata = fs::symlink_metadata(path).map_err(|io_error| {
        preflight_error(
            DuckStationLaunchPreflightErrorKind::ExecutableMissing,
            format!("{}: {io_error}", path.display()),
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(preflight_error(
            DuckStationLaunchPreflightErrorKind::ExecutableUnsafe,
            "executable is a symlink or not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(preflight_error(
                DuckStationLaunchPreflightErrorKind::ExecutableNotExecutable,
                "executable has no execute bit set",
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Spawn
// ---------------------------------------------------------------------------

/// The exact facts about a launched process a future GUI needs to render
/// state with, captured once at spawn time - never re-derived from the live
/// process afterward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuckStationLaunchCommandFacts {
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
    pub working_directory: Option<PathBuf>,
    pub profile_id: String,
    pub user_directory_mode: DuckStationUserDirectoryMode,
    pub platform_id: String,
    pub verified_ps1_serial: String,
    pub content_path: PathBuf,
}

fn command_facts(command: &DuckStationCommand) -> DuckStationLaunchCommandFacts {
    DuckStationLaunchCommandFacts {
        executable: command.executable.clone(),
        arguments: command.arguments.clone(),
        working_directory: command.working_directory.clone(),
        profile_id: command.selection.profile_id.clone(),
        user_directory_mode: command.selection.user_directory_mode,
        platform_id: command.selection.platform_id.clone(),
        verified_ps1_serial: command.selection.verified_ps1_serial.clone(),
        content_path: command.selection.content_path.clone(),
    }
}

/// What the background watcher thread reports once the process has exited.
pub use crate::launch::process_spawn::ProcessExitReport as DuckStationLaunchExitReport;

/// A spawned, still-owned DuckStation process. Never automatically killed,
/// timed out, or relaunched by this module - the DuckStation Qt process is
/// a long-running, user-facing program the caller (a future GUI) owns for
/// as long as the user wants it running. `-batch` (see the module doc
/// comment) means a normal play session ending is itself what causes this
/// process to exit; [`Self::poll`] is the narrow, non-blocking way to
/// notice that has happened.
pub struct LaunchedDuckStationProcess {
    pub pid: u32,
    pub command_facts: DuckStationLaunchCommandFacts,
    watched: WatchedProcess,
    /// A linked multi-file game's staged layout, held while the emulator
    /// runs and retired when its exit is seen.
    linked_layout: crate::launch::linked_content::StagedForLaunch,
    /// A disc unpacked from a ZIP for this play: held while DuckStation runs
    /// and removed when its exit is seen (or this value is dropped).
    staged: Option<crate::zip_cartridge_stage::StagedCartridge>,
}

impl Drop for LaunchedDuckStationProcess {
    /// Closing EmuWiz while DuckStation still plays from an unpacked copy must
    /// not take the disc away: the copy stays, and a later sweep removes it once
    /// no process has it open.
    fn drop(&mut self) {
        if self.watched.is_running()
            && let Some(copy) = self.staged.take()
        {
            std::mem::forget(copy);
        }
    }
}

impl LaunchedDuckStationProcess {
    /// Non-blocking: returns the exit report once the background watcher
    /// thread has observed the process exit, `None` while it is still
    /// running. Safe to call every GUI frame.
    pub fn poll(&mut self) -> Option<&ProcessExitReport> {
        if self.watched.poll().is_some() {
            self.linked_layout.retire_in_background();
            self.staged = None;
        }
        self.watched.poll()
    }

    pub fn is_running(&self) -> bool {
        self.watched.is_running()
    }
}

/// Spawns exactly the process `command` describes - never a shell.
/// `command` must already have passed [`preflight_duckstation_launch`];
/// this function performs no further validation of its own beyond what
/// [`crate::launch::process_spawn::spawn_watched_process`] itself requires
/// to spawn. See that function's own doc comment for the exact lifecycle
/// policy (stdin/stdout/stderr, environment, no timeout/kill).
pub fn spawn_duckstation(
    command: DuckStationCommand,
) -> Result<LaunchedDuckStationProcess, DuckStationLaunchSpawnError> {
    let facts = command_facts(&command);
    let mut prepared = command.command_spec();
    // A linked CUE or M3U game: DuckStation looks for the tracks beside the
    // file it is given, so it is given the staged layout's file instead.
    let mut linked_layout = crate::launch::linked_content::stage_linked_media_for_spawn(
        &mut prepared.arguments,
        &command.selection.content_path,
    )
    .map_err(|reason| DuckStationLaunchSpawnError::Spawn(std::io::Error::other(reason)))?;
    let watched = process_spawn::spawn_watched_process(&prepared).map_err(|error| {
        linked_layout.retire();
        DuckStationLaunchSpawnError::Spawn(error)
    })?;
    Ok(LaunchedDuckStationProcess {
        pid: watched.pid,
        command_facts: facts,
        watched,
        linked_layout,
        staged: None,
    })
}

/// Starts DuckStation on a disc (CUE sheet and tracks) unpacked from a ZIP, see
/// [`crate::zip_disc_set`]. The sheet goes through exactly the checks of a
/// loose `.cue`: identity and PS1 serial are read from the unpacked files here
/// (a ZIP cannot give them), the sheet's companions are fingerprinted as the
/// reviewed receipt, and the profile is the one the caller's resolver chose.
/// The copy is held by the returned process and removed when it exits.
pub fn launch_duckstation_from_zip(
    staged: crate::zip_cartridge_stage::StagedCartridge,
    profile: &crate::patch_manager::DuckStationProfile,
    roots: &DuckStationProfileDiscoveryRoots,
    firmware_evidence: &[FirmwareIdentityRecord],
    known_serial: Option<&str>,
) -> Result<LaunchedDuckStationProcess, String> {
    let request = duckstation_zip_request(staged.path(), profile, roots)?;
    check_known_serial(known_serial, &request.expected_ps1_serial)?;
    let mut process = preflight_and_launch_duckstation(&request, roots, firmware_evidence)
        .map_err(|error| format!("{error:?}"))?;
    process.staged = Some(staged);
    Ok(process)
}

/// A disc unpacked from a ZIP must be the game the library knows: a different
/// serial means the ZIP has changed since it was scanned. Nothing is started.
pub(crate) fn check_known_serial(known: Option<&str>, found: &str) -> Result<(), String> {
    match known {
        Some(known) if !known.eq_ignore_ascii_case(found) => Err(format!(
            "The disc in this ZIP is not the game EmuWiz has on record for it (found {found}, expected {known}): the ZIP has changed since it was scanned. Scan the library again, then press Play. Nothing was started."
        )),
        _ => Ok(()),
    }
}

/// The launch request for the disc unpacked from a ZIP. Starts nothing.
pub fn duckstation_zip_request(
    cue: &Path,
    profile: &crate::patch_manager::DuckStationProfile,
    roots: &DuckStationProfileDiscoveryRoots,
) -> Result<DuckStationLaunchRequest, String> {
    let report = crate::launch::linked_content::inspect_row_identity(
        cue,
        Some(DUCKSTATION_SUPPORTED_PLATFORM_ID),
    );
    let (status, facts) = canonical_identity_from_game_report(&report);
    let CanonicalIdentityStatus::Resolved(identity) = status else {
        return Err("the disc in this ZIP could not be identified as a PlayStation game".into());
    };
    let serial = facts
        .iter()
        .find_map(|fact| match fact {
            VerifiedIdentityFact::Ps1Serial(value) => Some(value.clone()),
            _ => None,
        })
        .ok_or("the disc in this ZIP has no readable PlayStation serial")?;
    let binding = crate::patch_manager::resolve_duckstation_native_launch_binding(profile, roots)
        .map_err(|error| format!("{error:?}"))?;
    let members = capture_duckstation_cue_release(cue).map_err(|error| error.detail)?;
    Ok(DuckStationLaunchRequest {
        expected_cue_members: Some(members),
        selected_content_path: cue.to_path_buf(),
        expected_platform_id: identity.platform_id.clone(),
        expected_game_key: identity.game_key.clone(),
        expected_ps1_serial: serial,
        profile_id: profile.profile_id.clone(),
        expected_executable: binding.executable,
        expected_user_directory_mode: binding.user_directory_mode,
        expected_installation: binding.installation,
    })
}

// ---------------------------------------------------------------------------
// Convenience: preflight + spawn in one call
// ---------------------------------------------------------------------------

/// Composes [`preflight_duckstation_launch`] and [`spawn_duckstation`] - the
/// single call a future GUI Launch button would make. Kept as two separate
/// public functions above so preflight-only rejection scenarios can be
/// tested without ever spawning a real process.
pub fn preflight_and_launch_duckstation(
    request: &DuckStationLaunchRequest,
    roots: &DuckStationProfileDiscoveryRoots,
    firmware_evidence: &[FirmwareIdentityRecord],
) -> Result<LaunchedDuckStationProcess, DuckStationLaunchExecutionError> {
    let command = preflight_duckstation_launch(request, roots, firmware_evidence)?;
    Ok(spawn_duckstation(command)?)
}

/// [`preflight_duckstation_launch`] (unchanged, including its own pre-spawn
/// recheck of the selected disc) followed, when Preview planned one, by
/// staging the verified managed playlist and handing it over in place of the
/// selected disc. `None` is exactly the ordinary single-disc preflight.
pub fn preflight_duckstation_launch_with_playlist(
    request: &DuckStationLaunchRequest,
    roots: &DuckStationProfileDiscoveryRoots,
    firmware_evidence: &[FirmwareIdentityRecord],
    playlist: Option<(
        &[crate::media_set::MediaSet],
        &crate::launch::multidisc_launch::MultiDiscPlaylist,
    )>,
) -> Result<DuckStationCommand, DuckStationLaunchPreflightError> {
    let mut command = preflight_duckstation_launch(request, roots, firmware_evidence)?;
    let Some((sets, playlist)) = playlist else {
        return Ok(command);
    };
    crate::launch::multidisc_launch::hand_over_playlist(
        &mut command.arguments,
        &command.selection.content_path,
        sets,
        playlist,
    )
    .map_err(|detail| {
        preflight_error(
            DuckStationLaunchPreflightErrorKind::MultiDiscPlaylistRefused,
            detail,
        )
    })?;
    Ok(command)
}

/// [`preflight_duckstation_launch_with_playlist`] then [`spawn_duckstation`].
pub fn preflight_and_launch_duckstation_with_playlist(
    request: &DuckStationLaunchRequest,
    roots: &DuckStationProfileDiscoveryRoots,
    firmware_evidence: &[FirmwareIdentityRecord],
    playlist: Option<(
        &[crate::media_set::MediaSet],
        &crate::launch::multidisc_launch::MultiDiscPlaylist,
    )>,
) -> Result<LaunchedDuckStationProcess, DuckStationLaunchExecutionError> {
    let command =
        preflight_duckstation_launch_with_playlist(request, roots, firmware_evidence, playlist)?;
    Ok(spawn_duckstation(command)?)
}

#[cfg(test)]
mod tests;
