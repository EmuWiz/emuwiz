//! First supported slice of real native xemu launch execution: safely
//! revalidating and spawning exactly one native xemu process for one direct,
//! loose, regular original-Xbox disc image.
//!
//! # Scope (first slice)
//!
//! - Native xemu profiles only - any profile
//!   [`crate::patch_manager::resolve_xemu_native_launch_binding`] itself
//!   refuses is never attempted.
//! - `Xbox` only - the only platform
//!   [`crate::launch::xemu_command::XEMU_SUPPORTED_PLATFORM_ID`] names.
//! - One direct loose regular `.iso`/`.xiso` disc image - no archive
//!   members, no mounted content, no loose `.xbe`.
//! - A verified original-Xbox XBE title ID is always required.
//! - Strictly [`LaunchReadiness::Ready`] - `ReadyWithWarnings` and `Blocked`
//!   are both refused, never silently accepted.
//! - Exactly one requested, already-discovered xemu profile, matched by
//!   profile id - never a silent substitution of a different profile or
//!   executable the fresh discovery happened to also find.
//!
//! # What this module is not
//!
//! - It never builds a GUI Launch button and is not wired to one yet.
//! - It never launches Flatpak/Portable/Explicit xemu, RetroArch, PCSX2, or
//!   Dolphin.
//! - It never touches cheats, mods, RomM, DAT, Library View History, ES-DE
//!   writes, or the shared transaction system.
//! - It never interprets a shell: every process is spawned via
//!   [`std::process::Command::new`] plus [`std::process::Command::args`]
//!   (see [`crate::launch::process_spawn::spawn_watched_process`]), never
//!   `sh -c` and never one concatenated command string.
//! - It never re-derives argv itself - the exact executable/argument list
//!   always comes from
//!   [`crate::launch::xemu_command::build_xemu_command_plan`], rebuilt fresh
//!   from a freshly re-validated identity/content/profile/binding/health
//!   (see [`preflight_xemu_launch`]'s own doc comment for exactly why the
//!   old readiness a caller may have seen earlier is never trusted alone).
//! - It never reads, writes, or copies `xemu.toml` - see
//!   [`crate::launch::xemu_command`]'s own module doc comment; the reused
//!   command plan's `-dvd_path` flag is a one-time runtime override only.
//! - It never adds an automatic timeout, kill, or relaunch - xemu is a
//!   long-running, user-facing process the caller owns; see
//!   [`LaunchedXemuProcess`]'s own doc comment.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::emulator_environment::retroarch::RetroArchEnvironmentReport;
use crate::launch::evidence_bridge::canonical_identity_from_game_report;
use crate::launch::input_projection::VerifiedIdentityFact;
use crate::launch::integration::{
    DiscoveredStandaloneProfile, LaunchPlanResults, build_launch_plan_from_results,
};
use crate::launch::planning::{
    CanonicalIdentityStatus, LaunchContainerKind, LaunchContentKind, LaunchContentRef, LaunchTarget,
};
use crate::launch::process_spawn::{
    self, CapturedFileIdentity, PreparedProcessCommand, ProcessExitReport, WatchedProcess,
};
use crate::launch::readiness::LaunchReadiness;
use crate::launch::xemu_command::{
    XEMU_SUPPORTED_PLATFORM_ID, XemuCommand, build_xemu_command_plan, direct_xbox_disc_extension,
};
use crate::patch_manager::{
    XemuGameRequest, XemuProfileDiscoveryRoots, discover_xemu_profiles, inspect_xemu_game,
    resolve_xemu_native_launch_binding,
};

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

/// The narrow, immutable set of facts identifying exactly which
/// user-authorized native xemu launch is being requested. Never an arbitrary
/// command string - every field here only ever *selects* which
/// already-discovered profile/binding to revalidate and launch; none of it
/// is ever passed to a shell or used to build argv directly (see
/// [`preflight_xemu_launch`]).
///
/// `expected_platform_id`/`expected_game_key` are the caller's already
/// approved [`CanonicalIdentityStatus::Resolved`] fields, re-checked fresh at
/// preflight time. `expected_xbox_title_id` is the verified original-Xbox
/// XBE title ID the caller already approved.
///
/// `expected_executable` is the exact launch binding fact the user was shown
/// at readiness time. A freshly resolved binding whose executable differs is
/// treated as drift and refused rather than silently substituted - see step
/// 7 of [`preflight_xemu_launch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XemuLaunchRequest {
    /// The exact, direct content file the user selected - never an outer
    /// archive path and never a mount point.
    pub selected_content_path: PathBuf,
    pub expected_platform_id: String,
    pub expected_game_key: String,
    pub expected_xbox_title_id: String,
    /// Which discovered [`crate::patch_manager::XemuProfile::profile_id`]
    /// the binding must belong to.
    pub profile_id: String,
    pub expected_executable: PathBuf,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XemuLaunchPreflightErrorKind {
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
    /// The requested content path is not a direct `.iso`/`.xiso` disc image
    /// - a loose `.xbe` (xemu cannot boot one directly) is refused here too.
    ContentFormatUnsupported,
    /// Fresh re-inspection produced `Unknown` or `Conflicting` identity -
    /// never resolved to one trustworthy answer.
    IdentityUnresolved,
    /// Fresh identity resolved, but its platform or game key differs from
    /// what the request expected - the content at this path is not the game
    /// the user approved, or it is not `Xbox`.
    IdentityMismatch,
    /// Fresh re-inspection found no verified original-Xbox XBE title ID for
    /// this content at all - this launch slice always requires one.
    XboxTitleIdUnavailable,
    /// Fresh re-inspection found a verified XBE title ID, but it differs
    /// from `request.expected_xbox_title_id`.
    XboxTitleIdMismatch,
    /// No discovered xemu profile matches [`XemuLaunchRequest::profile_id`]
    /// - never substituted with a different profile.
    ProfileNotFound,
    /// [`resolve_xemu_native_launch_binding`] itself refused to produce a
    /// binding for the matched profile.
    BindingUnavailable,
    /// The freshly resolved binding's executable no longer matches what the
    /// request expected - the binding drifted between readiness time and
    /// this click, so it is never silently substituted.
    BindingDrift,
    /// No candidate in the freshly rebuilt plan matches the requested xemu
    /// profile.
    RequestedCandidateNotFound,
    /// The matched candidate's own readiness is not exactly
    /// [`LaunchReadiness::Ready`] - covers both `ReadyWithWarnings` and
    /// `Blocked`.
    CandidateNotReady,
    /// The matched candidate's content is not the narrow, direct,
    /// non-mounted plain-file shape this phase supports, even though its
    /// readiness reported `Ready` - defense in depth against a future
    /// planner change silently widening what counts as "Ready".
    CandidateContentUnsupported,
    /// [`build_xemu_command_plan`] itself reported blockers (including a
    /// missing MCPX/flash BIOS/EEPROM/HDD system file).
    CommandBlocked,
    /// [`build_xemu_command_plan`] reported no blockers but also no command
    /// - should be unreachable given the checks above, but never assumed.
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XemuLaunchPreflightError {
    pub kind: XemuLaunchPreflightErrorKind,
    pub detail: String,
}

fn preflight_error(
    kind: XemuLaunchPreflightErrorKind,
    detail: impl Into<String>,
) -> XemuLaunchPreflightError {
    XemuLaunchPreflightError {
        kind,
        detail: detail.into(),
    }
}

#[derive(Debug)]
pub enum XemuLaunchSpawnError {
    Spawn(std::io::Error),
}

#[derive(Debug)]
pub enum XemuLaunchExecutionError {
    Preflight(XemuLaunchPreflightError),
    Spawn(XemuLaunchSpawnError),
}

impl From<XemuLaunchPreflightError> for XemuLaunchExecutionError {
    fn from(error: XemuLaunchPreflightError) -> Self {
        Self::Preflight(error)
    }
}

impl From<XemuLaunchSpawnError> for XemuLaunchExecutionError {
    fn from(error: XemuLaunchSpawnError) -> Self {
        Self::Spawn(error)
    }
}

// ---------------------------------------------------------------------------
// Preflight
// ---------------------------------------------------------------------------

/// Live-revalidates `request` from scratch and returns the exact,
/// freshly-rebuilt [`XemuCommand`] safe to spawn - or refuses with a
/// [`XemuLaunchPreflightError`] naming exactly why.
///
/// # Why nothing from before this call is trusted
///
/// See [`crate::launch::execution::preflight_retroarch_launch`]'s own doc
/// comment for the general rationale; the same reasoning applies here - the
/// content file, the xemu installation, and even the profile's system-file
/// health can all have changed between whenever the user was shown "Ready"
/// and the moment they click Launch.
///
/// # Sequence
///
/// 1. `request.selected_content_path` must be absolute.
/// 2. The content must exist, not be a symlink, be a regular file, not be
///    an outer archive/mount-input path, and have a `.iso`/`.xiso`
///    extension.
/// 3. A [`CapturedFileIdentity`] is captured from the content's current
///    metadata.
/// 4. The content is freshly re-identified via
///    [`inspect_catalogued_game_identity`] (never a caller-supplied old
///    report); the result must resolve to exactly
///    [`XEMU_SUPPORTED_PLATFORM_ID`]/`request.expected_game_key`, and a
///    verified original-Xbox XBE title ID matching
///    `request.expected_xbox_title_id` must be present among the fresh
///    evidence.
/// 5. xemu profiles are freshly rediscovered via [`discover_xemu_profiles`]
///    - never a caller's cached discovery.
/// 6. The profile whose id exactly equals `request.profile_id` is found -
///    never substituted with a different one.
/// 7. [`resolve_xemu_native_launch_binding`] is called fresh against that
///    profile; its executable must exactly equal
///    `request.expected_executable`.
/// 8. The standalone launch plan is rebuilt via the existing
///    [`build_launch_plan_from_results`] integration entry point (a single
///    [`DiscoveredStandaloneProfile::xemu`] projected from the matched
///    profile). The resulting candidate must be exactly
///    [`LaunchReadiness::Ready`] and still the narrow direct-plain-file
///    shape this phase supports.
/// 9. [`inspect_xemu_game`] is called fresh against the matched profile to
///    obtain current system-file health, and
///    [`build_xemu_command_plan`] is rebuilt from the fresh identity/title
///    id/candidate/binding/health; it must report no blockers and a
///    command.
/// 10. Immediately before returning: the executable is re-checked to still
///     exist, not be a symlink, be a regular file, and be marked
///     executable; the content is re-inspected once more and its
///     [`CapturedFileIdentity`] must still equal the one captured in step 3.
pub fn preflight_xemu_launch(
    request: &XemuLaunchRequest,
    roots: &XemuProfileDiscoveryRoots,
) -> Result<XemuCommand, XemuLaunchPreflightError> {
    // --- 1-3: content path facts + identity capture ---
    let content_path = &request.selected_content_path;
    if !content_path.is_absolute() {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::ContentPathNotAbsolute,
            "requested content path is not absolute",
        ));
    }
    let content_identity = inspect_and_capture_content_identity(content_path)?;

    // --- 4: fresh identity re-inspection + verified Xbox title ID ---
    let (identity_status, facts, verified_title_id) = fresh_identity_status(content_path, request)?;

    // --- 5-6: fresh profile discovery, find the exact requested profile ---
    let discovery = discover_xemu_profiles(roots);
    let profile = discovery
        .profiles
        .iter()
        .find(|profile| profile.profile_id == request.profile_id)
        .ok_or_else(|| {
            preflight_error(
                XemuLaunchPreflightErrorKind::ProfileNotFound,
                "no freshly discovered xemu profile matches the requested profile id",
            )
        })?;

    // --- 7: fresh launch binding, refuse silent substitution ---
    let binding_result = resolve_xemu_native_launch_binding(profile);
    let binding = binding_result.as_ref().map_err(|error| {
        preflight_error(
            XemuLaunchPreflightErrorKind::BindingUnavailable,
            format!("{:?}: {}", error.kind, error.detail),
        )
    })?;
    if binding.executable != request.expected_executable {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::BindingDrift,
            "the freshly resolved launch binding no longer matches the user-authorized executable",
        ));
    }

    // --- 8: rebuild the plan via the existing integration entry point ---
    let content_ref = LaunchContentRef {
        kind: Some(LaunchContentKind::OpticalDisc),
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(content_path.clone()),
        requires_mount: false,
        provenance: "xemu launch execution preflight: revalidated direct regular file".to_string(),
    };
    let standalone_profiles = [DiscoveredStandaloneProfile::xemu(profile)];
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
            } => *adapter_id == "xemu" && *profile_id == request.profile_id,
            LaunchTarget::RetroArchCore { .. } => false,
        })
        .ok_or_else(|| {
            preflight_error(
                XemuLaunchPreflightErrorKind::RequestedCandidateNotFound,
                "no candidate in the freshly rebuilt plan matches the requested xemu profile",
            )
        })?;

    // --- strict readiness + content-shape gate ---
    if candidate.readiness != LaunchReadiness::Ready {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::CandidateNotReady,
            format!(
                "requested candidate readiness is {:?}, not exactly Ready",
                candidate.readiness
            ),
        ));
    }
    if candidate.content.container != Some(LaunchContainerKind::PlainFile)
        || candidate.content.requires_mount
        || !candidate.content.has_runnable_path()
    {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::CandidateContentUnsupported,
            "candidate content is not a direct, non-mounted plain file",
        ));
    }

    // --- 9: fresh system-file health + rebuild the command plan ---
    let inspection = inspect_xemu_game(
        profile,
        &XemuGameRequest {
            verified_xbox_title_id: Some(verified_title_id.clone()),
            ..Default::default()
        },
    );
    let command_plan = build_xemu_command_plan(
        &identity_status,
        Some(&verified_title_id),
        candidate,
        &binding_result,
        &inspection.health,
    );
    if !command_plan.blockers.is_empty() {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::CommandBlocked,
            format!(
                "command plan reported {} blocker(s)",
                command_plan.blockers.len()
            ),
        ));
    }
    let command = command_plan.command.ok_or_else(|| {
        preflight_error(
            XemuLaunchPreflightErrorKind::CommandMissing,
            "command plan reported no blockers but also no command",
        )
    })?;

    // --- 10: recheck immediately before spawn ---
    recheck_executable(&command.executable)?;
    let current_identity = inspect_and_capture_content_identity(&command.selection.content_path)?;
    if current_identity != content_identity {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::ContentChangedBeforeSpawn,
            "content file changed during preflight",
        ));
    }

    Ok(command)
}

fn inspect_and_capture_content_identity(
    path: &Path,
) -> Result<CapturedFileIdentity, XemuLaunchPreflightError> {
    let metadata = fs::symlink_metadata(path).map_err(|io_error| {
        preflight_error(
            XemuLaunchPreflightErrorKind::ContentNotFound,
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
            preflight_error(XemuLaunchPreflightErrorKind::ContentIsSymlink, detail)
        })?;
    if linked.is_none() && !metadata.is_file() {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::ContentNotRegularFile,
            "content path is not a regular file",
        ));
    }
    if crate::archive_kind(path).is_some_and(|kind| kind.is_mount_input()) {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::ContentRequiresMount,
            "content path is an outer archive/mount-input path, not direct content",
        ));
    }
    if !direct_xbox_disc_extension(path) {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::ContentFormatUnsupported,
            "only a direct .iso/.xiso original-Xbox disc image is supported by this native xemu \
             launch slice",
        ));
    }
    Ok(linked.unwrap_or_else(|| CapturedFileIdentity::capture(&metadata)))
}

fn fresh_identity_status(
    content_path: &Path,
    request: &XemuLaunchRequest,
) -> Result<(CanonicalIdentityStatus, Vec<VerifiedIdentityFact>, String), XemuLaunchPreflightError>
{
    // `inspect_catalogued_game_identity`, not the plain `inspect_game_identity` -
    // this request only ever exists because the game was already
    // catalogued/identified earlier; the platform hint here is fixed to
    // this slice's own supported platform, never derived from this path's
    // name or extension.
    let report = crate::launch::linked_content::inspect_row_identity(
        content_path,
        Some(XEMU_SUPPORTED_PLATFORM_ID),
    );
    let (identity_status, facts) = canonical_identity_from_game_report(&report);
    match &identity_status {
        CanonicalIdentityStatus::Resolved(resolved) => {
            if resolved.platform_id != XEMU_SUPPORTED_PLATFORM_ID
                || resolved.platform_id != request.expected_platform_id
                || resolved.game_key != request.expected_game_key
            {
                return Err(preflight_error(
                    XemuLaunchPreflightErrorKind::IdentityMismatch,
                    format!(
                        "resolved identity {}/{} does not match expected {}/{}",
                        resolved.platform_id,
                        resolved.game_key,
                        request.expected_platform_id,
                        request.expected_game_key
                    ),
                ));
            }
        }
        CanonicalIdentityStatus::Unknown | CanonicalIdentityStatus::Conflicting => {
            return Err(preflight_error(
                XemuLaunchPreflightErrorKind::IdentityUnresolved,
                format!("fresh identity re-inspection produced {identity_status:?}"),
            ));
        }
    }
    let title_id = facts.iter().find_map(|fact| match fact {
        VerifiedIdentityFact::XboxTitleId(value) => Some(value.clone()),
        _ => None,
    });
    let Some(title_id) = title_id else {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::XboxTitleIdUnavailable,
            "fresh identity re-inspection found no verified original-Xbox XBE title ID for this \
             content",
        ));
    };
    if title_id != request.expected_xbox_title_id {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::XboxTitleIdMismatch,
            format!(
                "resolved Xbox title ID {title_id} does not match expected {}",
                request.expected_xbox_title_id
            ),
        ));
    }
    Ok((identity_status, facts, title_id))
}

fn recheck_executable(path: &Path) -> Result<(), XemuLaunchPreflightError> {
    let metadata = fs::symlink_metadata(path).map_err(|io_error| {
        preflight_error(
            XemuLaunchPreflightErrorKind::ExecutableMissing,
            format!("{}: {io_error}", path.display()),
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(preflight_error(
            XemuLaunchPreflightErrorKind::ExecutableUnsafe,
            "executable is a symlink or not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(preflight_error(
                XemuLaunchPreflightErrorKind::ExecutableNotExecutable,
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
pub struct XemuLaunchCommandFacts {
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
    pub working_directory: Option<PathBuf>,
    pub profile_id: String,
    pub platform_id: String,
    pub verified_xbox_title_id: String,
    pub content_path: PathBuf,
}

fn command_facts(command: &XemuCommand) -> XemuLaunchCommandFacts {
    XemuLaunchCommandFacts {
        executable: command.executable.clone(),
        arguments: command.arguments.clone(),
        working_directory: command.working_directory.clone(),
        profile_id: command.selection.profile_id.clone(),
        platform_id: command.selection.platform_id.clone(),
        verified_xbox_title_id: command.selection.verified_xbox_title_id.clone(),
        content_path: command.selection.content_path.clone(),
    }
}

/// What the background watcher thread reports once the process has exited.
pub use crate::launch::process_spawn::ProcessExitReport as XemuLaunchExitReport;

/// A spawned, still-owned xemu process. Never automatically killed, timed
/// out, or relaunched by this module - xemu is a long-running, user-facing
/// program the caller (a future GUI) owns for as long as the user wants it
/// running. [`Self::poll`] is the narrow, non-blocking way to notice it has
/// exited.
pub struct LaunchedXemuProcess {
    pub pid: u32,
    pub command_facts: XemuLaunchCommandFacts,
    /// The game this start was for (its request's key), so a success can be
    /// matched with a one-time choice, also for a game from a ZIP.
    pub game_key: String,
    started: std::time::Instant,
    /// How long it ran, once it has ended.
    ran: Option<std::time::Duration>,
    watched: WatchedProcess,
    /// A disc taken out of a ZIP, kept for as long as the emulator runs.
    staged: Option<crate::zip_cartridge_stage::StagedCartridge>,
}

impl Drop for LaunchedXemuProcess {
    fn drop(&mut self) {
        // Never pull the disc from under a game that is still running; the
        // next unpack or mount clears up after it.
        if self.watched.poll().is_none()
            && let Some(staged) = self.staged.take()
        {
            staged.keep();
        }
    }
}

impl LaunchedXemuProcess {
    /// Non-blocking: returns the exit report once the background watcher
    /// thread has observed the process exit, `None` while it is still
    /// running. Safe to call every GUI frame.
    pub fn poll(&mut self) -> Option<&ProcessExitReport> {
        if self.watched.poll().is_some() {
            self.staged = None;
            self.ran.get_or_insert_with(|| self.started.elapsed());
        }
        self.watched.poll()
    }

    /// Why it closed almost at once, once it has.
    pub fn stopped_early(&self) -> Option<String> {
        crate::launch::process_spawn::early_exit_explanation(
            "xemu",
            self.ran?,
            self.watched.exit_report()?,
        )
    }

    /// The exit report, when it closed almost at once (see
    /// [`Self::stopped_early`]): for a caller that words it itself and keeps
    /// the program's own text out of plain sentences.
    pub fn stopped_early_report(&self) -> Option<&ProcessExitReport> {
        let report = self.watched.exit_report()?;
        crate::launch::process_spawn::early_exit_explanation("xemu", self.ran?, report)?;
        Some(report)
    }

    pub fn is_running(&self) -> bool {
        self.watched.is_running()
    }
}

/// Spawns exactly the process `command` describes - never a shell. `command`
/// must already have passed [`preflight_xemu_launch`]; this function
/// performs no further validation of its own beyond what
/// [`crate::launch::process_spawn::spawn_watched_process`] itself requires
/// to spawn. See that function's own doc comment for the exact lifecycle
/// policy (stdin/stdout/stderr, environment, no timeout/kill).
pub fn spawn_xemu(command: XemuCommand) -> Result<LaunchedXemuProcess, XemuLaunchSpawnError> {
    let facts = command_facts(&command);
    let prepared = PreparedProcessCommand {
        executable: command.executable,
        arguments: command.arguments,
        working_directory: command.working_directory,
    };
    let watched = process_spawn::spawn_watched_process_captured(
        &prepared,
        process_spawn::OutputCapture::Diagnostic,
    )
    .map_err(XemuLaunchSpawnError::Spawn)?;
    Ok(LaunchedXemuProcess {
        pid: watched.pid,
        command_facts: facts,
        game_key: String::new(),
        watched,
        started: std::time::Instant::now(),
        ran: None,
        staged: None,
    })
}

// ---------------------------------------------------------------------------
// Convenience: preflight + spawn in one call
// ---------------------------------------------------------------------------

/// Composes [`preflight_xemu_launch`] and [`spawn_xemu`] - the single call a
/// future GUI Launch button would make. Kept as two separate public
/// functions above so preflight-only rejection scenarios can be tested
/// without ever spawning a real process.
pub fn preflight_and_launch_xemu(
    request: &XemuLaunchRequest,
    roots: &XemuProfileDiscoveryRoots,
) -> Result<LaunchedXemuProcess, XemuLaunchExecutionError> {
    let command = preflight_xemu_launch(request, roots)?;
    let mut process = spawn_xemu(command)?;
    process.game_key = request.expected_game_key.clone();
    Ok(process)
}

/// What every route (Play, Play from ZIP, the card, saves and drive pages,
/// Cheat Finder, Mr Wizzy) is told about which xemu starts: ONE answer
/// worked out in one place ([`decide_xemu`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XemuDecision {
    /// Start exactly this xemu setup with exactly this program.
    Start {
        profile_id: String,
        program: PathBuf,
    },
    /// More than one xemu and none chosen: the person is asked. The words
    /// name every xemu, xemu-kvm first and "(Recommended)".
    Ask(String),
    /// The xemu that was chosen (or the only one) cannot start. Nothing else
    /// is started in its place; `others` are the xemus that could, offered
    /// only as "Play once".
    CannotStart {
        reason: String,
        others: Vec<crate::patch_manager::XemuOnce>,
    },
}

/// What [`decide_xemu`] reads besides `roots` (the older program setting is
/// in `roots.explicit_executables`, managed copies in
/// `roots.candidate_executables`, a one-time choice in `roots.once`).
#[derive(Debug, Clone, Copy, Default)]
pub struct XemuDecisionInputs<'a> {
    /// The settings folder named by the player's emulator choice for this
    /// game or its system ("standalone/xemu/<profile>").
    pub choice_profile: Option<&'a str>,
    /// The setup Play remembers for xemu.
    pub remembered: Option<&'a str>,
}

/// One xemu setup that can start (its program and settings were checked).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XemuSetupFact {
    pub profile_id: String,
    pub program: PathBuf,
    /// The folder with its settings file.
    pub folder: PathBuf,
    /// The folder is under the user's data folder, where xemu itself keeps
    /// its settings and drive (its SDL preference path, read in xemu's and
    /// SDL's documentation, not in xemu's source).
    pub in_data_home: bool,
}

/// The one setup to start from `setups` (all of one program): the only one,
/// else the only one in the data folder xemu itself uses; with two folders
/// and no certainty nothing is guessed (never the wrong drive or EEPROM).
fn pick_setup(setups: &[XemuSetupFact]) -> Result<Option<&XemuSetupFact>, String> {
    match setups {
        [] => Ok(None),
        [one] => Ok(Some(one)),
        many => {
            let mut home = many.iter().filter(|one| one.in_data_home);
            match (home.next(), home.next()) {
                (Some(one), None) => Ok(Some(one)),
                _ => Err(format!(
                    "this xemu has settings in more than one folder ({}), each with its own \
                     virtual hard drive and saves, and EmuWiz cannot tell which one it uses. \
                     Nothing was started; choose one in Emulator Setup",
                    many.iter()
                        .map(|one| one.folder.display().to_string())
                        .collect::<Vec<_>>()
                        .join(" and ")
                )),
            }
        }
    }
}

/// Everything [`decide_xemu_from`] needs, looked up beforehand (off the
/// window thread): the decision itself touches no disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XemuFacts {
    /// Play once: this xemu for this start alone.
    pub once: bool,
    /// The setup named by the choice for this game or system.
    pub game_choice: Option<String>,
    /// The installation chosen in Emulator Setup (or choices that cannot be
    /// read, so one may have been chosen).
    pub saved_choice: bool,
    /// The older program setting names a program.
    pub older_setting: bool,
    /// The remembered setup.
    pub remembered: Option<String>,
    /// The remembered setup exists but two programs could start it.
    pub remembered_ambiguous: bool,
    /// Every setup that can start, whatever is chosen.
    pub setups: Vec<XemuSetupFact>,
    /// The setups of the chosen program (or the chosen Flatpak) alone.
    pub chosen_setups: Vec<XemuSetupFact>,
    /// Every xemu program found, once each, whatever is chosen.
    pub programs: Vec<PathBuf>,
    /// Whether the Flatpak can start.
    pub flatpak: bool,
    /// Why the chosen copy cannot start (checked on disk beforehand).
    pub chosen_problem: Option<crate::emulator_install_choice::ChosenCopyProblem>,
    /// The program that is chosen, for leaving it out of `others`.
    pub chosen_program: Option<PathBuf>,
    /// Whether the chosen copy is the Flatpak.
    pub chosen_flatpak: bool,
    /// Emulator Setup's saved choices cannot be read.
    pub choices_unreadable: bool,
    /// Every xemu that can start for Play once, whatever is chosen: what a
    /// refused game or system choice offers (the chosen program is not
    /// left out, as it is for an installation choice that cannot start).
    pub all_startable: Vec<crate::patch_manager::XemuOnce>,
    /// The other xemus that could start once, each proved alone.
    pub others: Vec<crate::patch_manager::XemuOnce>,
}

/// Every xemu that can be found, once each, by real path: programs found
/// anywhere (`xemu` and `xemu-kvm` on PATH, the home folders, managed copies)
/// and whether the Flatpak can start. Settings folders alone never count (an
/// xemu-kvm never opened has none). Whatever is chosen is ignored here.
#[must_use]
pub fn xemu_everything_found(roots: &XemuProfileDiscoveryRoots) -> (Vec<PathBuf>, bool) {
    let mut open = roots.clone();
    open.explicit_executables.clear();
    open.once = None;
    // The candidates (managed copies) stay: they are found, never chosen.
    let programs = crate::emulator_install_choice::without_choice(|| {
        crate::patch_manager::xemu_programs_found(&open)
    });
    // AppImages under other names (xemu-0.8.5-x86_64.AppImage) in the same
    // home folders: for counting and offering only, so the Flatpak is never
    // taken silently beside one.
    let mut programs = programs;
    for directory in [
        "Applications",
        ".local/bin",
        ".local/share/applications",
        "AppImages",
        "bin",
    ] {
        let Ok(entries) = fs::read_dir(roots.home.join(directory)) else {
            continue;
        };
        for entry in entries.flatten().take(512) {
            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("xemu") && lower.ends_with(".appimage") {
                programs.push(entry.path());
            }
        }
    }
    // Only programs that may be run count (a fresh download without the
    // right to run does not make a question), each real file once even when
    // reached through a link.
    let mut seen: Vec<PathBuf> = Vec::new();
    let programs: Vec<PathBuf> = programs
        .into_iter()
        .filter(|program| {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(program).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
        })
        .filter(|program| {
            let real = fs::canonicalize(program).unwrap_or_else(|_| program.clone());
            if seen.contains(&real) {
                false
            } else {
                seen.push(real);
                true
            }
        })
        .collect();
    let mut flatpak = open;
    flatpak.once = Some(crate::patch_manager::XemuOnce::Flatpak);
    (programs, can_start(&flatpak))
}

/// Whether `roots` (with their one-time xemu) can start something.
#[must_use]
pub fn can_start(roots: &XemuProfileDiscoveryRoots) -> bool {
    discover_xemu_profiles(roots)
        .profiles
        .iter()
        .any(|profile| {
            profile.eligible
                && crate::patch_manager::resolve_xemu_native_launch_binding(profile).is_ok()
        })
}

/// The xemus other than `chosen_program` (and the Flatpak, when it is the
/// chosen one) that can start a game once, each proved by a discovery with
/// that one alone. Programs first, the Flatpak last.
#[must_use]
pub fn xemu_other_startables(
    roots: &XemuProfileDiscoveryRoots,
    chosen_program: Option<&std::path::Path>,
    chosen_flatpak: bool,
) -> Vec<crate::patch_manager::XemuOnce> {
    use crate::patch_manager::XemuOnce;
    let (programs, _) = xemu_everything_found(roots);
    let mut base = roots.clone();
    base.explicit_executables.clear();
    let mut found = Vec::new();
    for program in programs {
        if chosen_program
            .is_some_and(|chosen| crate::emulator_install_choice::same_program(chosen, &program))
        {
            continue;
        }
        let mut once = base.clone();
        once.once = Some(XemuOnce::Program(program.clone()));
        if can_start(&once) {
            found.push(XemuOnce::Program(program));
        }
    }
    if !chosen_flatpak {
        let mut once = base;
        once.once = Some(XemuOnce::Flatpak);
        if can_start(&once) {
            found.push(XemuOnce::Flatpak);
        }
    }
    found
}

/// Looks everything up on disk. Blocking: never on the window thread.
#[must_use]
pub fn xemu_facts(roots: &XemuProfileDiscoveryRoots, inputs: XemuDecisionInputs<'_>) -> XemuFacts {
    use crate::emulator_install_choice::{Choice, chosen_copy_problem, get_in_force as get};
    let startable = |roots: &XemuProfileDiscoveryRoots| -> Vec<XemuSetupFact> {
        discover_xemu_profiles(roots)
            .profiles
            .iter()
            .filter_map(|profile| {
                let binding =
                    crate::patch_manager::resolve_xemu_native_launch_binding(profile).ok()?;
                Some(XemuSetupFact {
                    profile_id: profile.profile_id.clone(),
                    program: binding.executable,
                    folder: profile
                        .configuration_path
                        .parent()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| profile.configuration_path.clone()),
                    in_data_home: profile.configuration_path.starts_with(&roots.xdg_data_home),
                })
            })
            .collect()
    };
    // Every setup that can start, whatever is chosen: a choice for the game
    // or the remembered setup is judged against these, not against the
    // installation choice.
    let mut open = roots.clone();
    open.explicit_executables.clear();
    let setups = crate::emulator_install_choice::without_choice(|| startable(&open));
    let as_given = startable(roots);
    let remembered_ambiguous = inputs.remembered.is_some_and(|id| {
        !setups.iter().any(|one| one.profile_id == id)
            && discover_xemu_profiles(&open)
                .profiles
                .iter()
                .any(|profile| profile.profile_id == id && profile.eligible)
    });
    let saved = get("xemu");
    let chosen_flatpak = matches!(saved, Some(Choice::Flatpak { .. }));
    let chosen_program = match &saved {
        Some(Choice::Path { path }) => Some(path.clone()),
        _ => roots.explicit_executables.first().cloned(),
    };
    let saved_choice =
        saved.is_some() || crate::emulator_install_choice::choices_unreadable_in_force().is_some();
    let older_setting = !saved_choice && chosen_program.is_some();
    let chosen_setups: Vec<XemuSetupFact> = as_given
        .into_iter()
        .filter(|one| {
            if chosen_flatpak {
                is_flatpak_launcher(&one.program)
            } else {
                chosen_program.as_deref().is_some_and(|chosen| {
                    !is_flatpak_launcher(&one.program)
                        && crate::emulator_install_choice::same_program(chosen, &one.program)
                })
            }
        })
        .collect();
    let chosen_problem = if saved.is_some()
        || crate::emulator_install_choice::choices_unreadable_in_force().is_some()
    {
        chosen_copy_problem("xemu")
    } else {
        chosen_program
            .as_deref()
            .map(crate::emulator_install_choice::program_problem)
    };
    let (programs, flatpak) = xemu_everything_found(roots);
    XemuFacts {
        once: roots.once.is_some(),
        game_choice: inputs.choice_profile.map(str::to_owned),
        saved_choice,
        older_setting,
        remembered: inputs.remembered.map(str::to_owned),
        remembered_ambiguous,
        setups,
        chosen_setups,
        programs,
        flatpak,
        chosen_problem,
        others: xemu_other_startables(roots, chosen_program.as_deref(), chosen_flatpak),
        all_startable: xemu_other_startables(roots, None, false),
        choices_unreadable: crate::emulator_install_choice::choices_unreadable_in_force().is_some(),
        chosen_program,
        chosen_flatpak,
    }
}

/// Why a chosen copy cannot start, in the cards' words: a drive that does
/// not answer is "isn't available", never "gone".
fn chosen_problem_words(
    problem: Option<&crate::emulator_install_choice::ChosenCopyProblem>,
) -> String {
    use crate::emulator_install_choice::ChosenCopyProblem;
    match problem {
        Some(ChosenCopyProblem::PlaceUnavailable { folder }) => format!(
            "the xemu you chose is in {}, which isn't available",
            folder.display()
        ),
        Some(ChosenCopyProblem::NotReady) => "the xemu you chose isn't ready to play yet".into(),
        Some(ChosenCopyProblem::Gone) => "the xemu you chose can't be found".into(),
        Some(ChosenCopyProblem::ChoicesUnreadable { kept_copy }) => {
            crate::emulator_install_choice::choices_unreadable_sentence("xemu", kept_copy)
        }
        _ => CHOSEN_XEMU_CANNOT_START.into(),
    }
}

/// THE decision, from facts already looked up. Order: Play once, the choice
/// for the game or system, the choice of installation, the older program
/// setting, the remembered setup, else the only xemu there is; with more than
/// one and nothing chosen: ask. A choice that cannot start STOPS there with
/// its reason; a lower one never takes its place. Touches no disk.
#[must_use]
pub fn decide_xemu_from(facts: &XemuFacts) -> XemuDecision {
    let start = |one: &XemuSetupFact| XemuDecision::Start {
        profile_id: one.profile_id.clone(),
        program: one.program.clone(),
    };
    let cannot = |reason: String| XemuDecision::CannotStart {
        reason,
        others: facts.others.clone(),
    };
    // 1. Play once.
    if facts.once {
        // The one-time program's setups: one, or the one in xemu's own data
        // folder when it has two (never a guess between two drives).
        return match pick_setup(&facts.setups) {
            Ok(Some(one)) => start(one),
            Ok(None) => XemuDecision::CannotStart {
                reason: "the xemu you picked for this start can't be started".into(),
                others: Vec::new(),
            },
            Err(reason) => XemuDecision::CannotStart {
                reason,
                others: Vec::new(),
            },
        };
    }
    // 2. The choice for this game or its system.
    if let Some(id) = &facts.game_choice {
        // A refusal here offers every xemu that can start once.
        let cannot = |reason: String| XemuDecision::CannotStart {
            reason,
            others: facts.all_startable.clone(),
        };
        let mut fits: Vec<XemuSetupFact> = facts
            .setups
            .iter()
            .filter(|one| &one.profile_id == id)
            .cloned()
            .collect();
        // Settings that two programs share are ambiguous without a pinned
        // program, so only the pinned (chosen) program finds them startable.
        for one in facts
            .chosen_setups
            .iter()
            .filter(|one| &one.profile_id == id)
        {
            if !fits.contains(one) {
                fits.push(one.clone());
            }
        }
        // The settings the choice names may fit more than one program (xemu
        // and xemu-kvm in one folder): the program chosen in Emulator Setup
        // is the one that starts; with none chosen the programs' own
        // settings folders decide, else nothing is guessed.
        // Every native setup that reaches this decision is xemu's standard
        // (shared) location: the binding refuses portable AppImage folders and
        // caller-supplied configuration roots (`resolve_xemu_native_launch_binding`),
        // so only `Native` and the Flatpak ever are in `fits`. A program chosen
        // in Emulator Setup (saved or the older setting) is therefore the only
        // program that starts on native settings: when it is gone, no other
        // program takes its place and its own problem is said. Emulator
        // Setup's choices file unreadable counts the same: no program is
        // taken as "the only one found". A choice naming the Flatpak is
        // independent of all this.
        // The same program found by a link and by its real path is one
        // program, not two.
        let mut unique: Vec<XemuSetupFact> = Vec::new();
        for one in fits.drain(..) {
            if !unique.iter().any(|seen| {
                seen.profile_id == one.profile_id
                    && crate::emulator_install_choice::same_program(&seen.program, &one.program)
            }) {
                unique.push(one);
            }
        }
        fits = unique;
        if (facts.chosen_program.is_some() || facts.choices_unreadable) && !facts.chosen_flatpak {
            let of_chosen: Vec<XemuSetupFact> = fits
                .iter()
                .filter(|one| {
                    facts.chosen_program.as_ref().is_some_and(|chosen| {
                        crate::emulator_install_choice::same_program(chosen, &one.program)
                    })
                })
                .cloned()
                .collect();
            if !of_chosen.is_empty() {
                fits = of_chosen;
            } else {
                let had_native = fits.iter().any(|one| !is_flatpak_launcher(&one.program));
                fits.retain(|one| is_flatpak_launcher(&one.program));
                if fits.is_empty() && had_native {
                    return cannot(chosen_problem_words(facts.chosen_problem.as_ref()));
                }
            }
        }
        let one_program = fits
            .windows(2)
            .all(|pair| pair[0].program == pair[1].program);
        return match fits.as_slice() {
            [] if id.contains("app.xemu.xemu") => cannot(
                "the Flatpak xemu you chose for this game or for Xbox can't be started (it may have been removed)"
                    .into(),
            ),
            [] => cannot("the xemu you chose for this game can't be started".into()),
            [one] => start(one),
            _ if one_program => match pick_setup(&fits) {
                Ok(Some(one)) => start(one),
                Ok(None) => cannot("the xemu you chose for this game can't be started".into()),
                Err(reason) => cannot(reason),
            },
            _ => cannot(
                "more than one xemu program uses the settings you chose for this game; choose \
                 which program in Emulator Setup"
                    .into(),
            ),
        };
    }
    // 3. The installation chosen in Emulator Setup: only that program (or
    // the chosen Flatpak); the remembered setup counts among them.
    if facts.saved_choice {
        let remembered_here = facts
            .remembered
            .as_ref()
            .and_then(|id| facts.chosen_setups.iter().find(|one| &one.profile_id == id));
        return match remembered_here
            .map(Some)
            .map(Ok)
            .unwrap_or_else(|| pick_setup(&facts.chosen_setups))
        {
            Ok(Some(one)) => start(one),
            Ok(None) => cannot(chosen_problem_words(facts.chosen_problem.as_ref())),
            Err(reason) => cannot(reason),
        };
    }
    // 4. The older program setting: only that program, even beside a
    // remembered setup of another drive (the owner's xemu-kvm).
    if facts.older_setting {
        return match pick_setup(&facts.chosen_setups) {
            Ok(Some(one)) => start(one),
            Ok(None) => cannot(chosen_problem_words(facts.chosen_problem.as_ref())),
            Err(reason) => cannot(reason),
        };
    }
    // 5. The remembered setup (below the older program setting).
    if let Some(id) = &facts.remembered {
        return match facts.setups.iter().find(|one| &one.profile_id == id) {
            Some(one) => start(one),
            None if facts.remembered_ambiguous
                && facts.programs.len() + usize::from(facts.flatpak) > 1 =>
            {
                XemuDecision::Ask(which_xemu_question_for(&facts.programs, facts.flatpak))
            }
            None => cannot(
                "the xemu you chose to use cannot be started; choose again in Emulator Setup"
                    .into(),
            ),
        };
    }
    // 6. Nothing chosen: the only xemu there is, else ask.
    match facts.programs.len() + usize::from(facts.flatpak) {
        0 => cannot("no xemu that can be started was found; set it up in Emulator Setup".into()),
        1 => match pick_setup(&facts.setups) {
            Ok(Some(one)) => start(one),
            Ok(None) => cannot("the only xemu found isn't ready to play yet".into()),
            Err(reason) => cannot(reason),
        },
        _ => XemuDecision::Ask(which_xemu_question_for(&facts.programs, facts.flatpak)),
    }
}

/// [`xemu_facts`] then [`decide_xemu_from`]. Blocking: off the window thread.
#[must_use]
pub fn decide_xemu(
    roots: &XemuProfileDiscoveryRoots,
    inputs: XemuDecisionInputs<'_>,
) -> XemuDecision {
    decide_xemu_from(&xemu_facts(roots, inputs))
}

/// The xemu that Play from ZIP would start. It has to be the one ordinary
/// Play uses: each xemu setup has its own virtual hard drive, and Xbox saves
/// are inside it. Asked before a disc is unpacked, so a missing or unclear
/// choice costs no time or disk space.
pub fn xemu_for_disc(
    roots: &XemuProfileDiscoveryRoots,
    remembered: Option<&str>,
) -> Result<(String, PathBuf), String> {
    xemu_for_disc_with(
        roots,
        XemuDecisionInputs {
            choice_profile: None,
            remembered,
        },
    )
}

/// The roots for starting exactly the xemu that was decided (as a one-time
/// choice is): discovery, binding and preflight then follow the decision and
/// not the installation choice, which would refuse a game's or the system's
/// own choice of another xemu. A one-time choice already in `roots` stands.
#[must_use]
pub fn roots_for_decided(
    roots: &XemuProfileDiscoveryRoots,
    decision: &XemuDecision,
) -> XemuProfileDiscoveryRoots {
    let mut decided = roots.clone();
    if let XemuDecision::Start {
        profile_id,
        program,
    } = decision
        && decided.once.is_none()
    {
        decided.once = Some(once_for_start(roots, profile_id, program));
    }
    decided
}

/// [`roots_for_decided`] for a start given as profile and program.
#[must_use]
pub fn roots_for_start(
    roots: &XemuProfileDiscoveryRoots,
    profile_id: &str,
    program: &std::path::Path,
) -> XemuProfileDiscoveryRoots {
    roots_for_decided(
        roots,
        &XemuDecision::Start {
            profile_id: profile_id.to_owned(),
            program: program.to_path_buf(),
        },
    )
}

fn once_for_start(
    roots: &XemuProfileDiscoveryRoots,
    profile_id: &str,
    program: &std::path::Path,
) -> crate::patch_manager::XemuOnce {
    let flatpak = discover_xemu_profiles(roots)
        .profiles
        .iter()
        .any(|profile| {
            profile.profile_id == profile_id
                && profile.installation_type
                    == crate::patch_manager::XemuInstallationType::FlatpakUser
        });
    if flatpak {
        crate::patch_manager::XemuOnce::Flatpak
    } else {
        crate::patch_manager::XemuOnce::Program(program.to_path_buf())
    }
}

/// [`xemu_for_disc`] with the choice for the system, so a ZIP starts the
/// xemu the same game as a .iso would.
pub fn xemu_for_disc_with(
    roots: &XemuProfileDiscoveryRoots,
    inputs: XemuDecisionInputs<'_>,
) -> Result<(String, PathBuf), String> {
    match decide_xemu(roots, inputs) {
        XemuDecision::Start {
            profile_id,
            program,
        } => Ok((profile_id, program)),
        XemuDecision::Ask(words) => Err(words),
        XemuDecision::CannotStart { reason, .. } => Err(reason),
    }
}

fn is_flatpak_launcher(executable: &std::path::Path) -> bool {
    executable.file_name().is_some_and(|name| name == "flatpak")
}

/// [`which_xemu_question`] for every program found and whether the Flatpak
/// can be started.
#[must_use]
pub fn which_xemu_question_for(programs: &[PathBuf], flatpak: bool) -> String {
    let mut found: Vec<Startable> = programs
        .iter()
        .map(|program| Startable {
            executable: program.clone(),
        })
        .collect();
    if flatpak {
        found.push(Startable {
            executable: "/usr/bin/flatpak".into(),
        });
    }
    ask_text(&found)
}

fn ask_text(found: &[Startable]) -> String {
    let mut names: Vec<(bool, String)> = found
        .iter()
        .map(|one| {
            let name = if one.executable.file_name().is_some_and(|n| n == "flatpak") {
                "the xemu Flatpak (app.xemu.xemu)".to_string()
            } else {
                one.executable.display().to_string()
            };
            let kvm = one
                .executable
                .file_name()
                .is_some_and(|n| n.to_string_lossy().contains("xemu-kvm"));
            (kvm, name)
        })
        .collect();
    names.sort_by_key(|(kvm, name)| (!*kvm, name.clone()));
    let list: Vec<String> = names
        .into_iter()
        .map(|(kvm, name)| {
            if kvm {
                format!("{name} (Recommended)")
            } else {
                name
            }
        })
        .collect();
    format!(
        "there is more than one xemu here, each with its own virtual hard drive and saves: {}. \
         Choose one in Emulator Setup; nothing is chosen for you",
        list.join(", ")
    )
}

struct Startable {
    executable: PathBuf,
}

/// Why a chosen xemu is not started: never another one in its place.
const CHOSEN_XEMU_CANNOT_START: &str = "the xemu you chose cannot be started, so EmuWiz did not \
     start another one: each xemu has its own virtual hard drive and saves. Fix it, or choose \
     another in Emulator Setup";

#[cfg(test)]
mod once_tests {
    use super::*;
    use crate::patch_manager::XemuOnce;

    fn roots_in(home: &std::path::Path) -> XemuProfileDiscoveryRoots {
        XemuProfileDiscoveryRoots {
            home: home.to_path_buf(),
            xdg_config_home: home.join(".config"),
            xdg_data_home: home.join(".local/share"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            candidate_executables: Vec::new(),
            once: None,
            known_version_outputs: Default::default(),
            appimage_directory: None,
            path_override: Some(Vec::new()),
        }
    }

    fn program_at(home: &std::path::Path, relative: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = home.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn settings_at(folder: &std::path::Path) {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("xemu.toml"), b"[sys]\n").unwrap();
    }

    /// Reviewer A point 2: xemu-kvm is installed but has never been opened
    /// (no settings folder); the Flatpak has settings. Nothing is chosen: the
    /// Flatpak must NOT be taken silently; the question names both, xemu-kvm
    /// first and Recommended.
    #[test]
    fn a_program_never_opened_beside_a_flatpak_with_settings_asks_and_names_both() {
        crate::emulator_install_choice::set_in_memory_for_test("xemu", None);
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        settings_at(&home.join(".var/app/app.xemu.xemu/data/xemu/xemu"));
        std::fs::create_dir_all(home.join(".local/share/flatpak/app/app.xemu.xemu")).unwrap();
        let launcher = program_at(temp.path(), "bin/flatpak");
        crate::patch_manager::set_xemu_flatpak_launcher_for_test(Some(launcher));
        let kvm = program_at(&home, "Applications/xemu-kvm");
        let roots = roots_in(&home);
        let asked = xemu_for_disc(&roots, None);
        crate::patch_manager::set_xemu_flatpak_launcher_for_test(None);
        let asked = asked.expect_err("nothing chosen and two xemus: ask");
        assert!(
            asked.contains(&format!("{} (Recommended)", kvm.display())),
            "{asked}"
        );
        assert!(
            asked.contains("the xemu Flatpak (app.xemu.xemu)"),
            "{asked}"
        );
        assert!(!asked.contains("no xemu"), "{asked}");
    }

    /// Reviewer A point 2: two native programs sharing one settings folder:
    /// the question names both (never "no xemu found").
    #[test]
    fn two_native_programs_in_one_folder_ask_and_name_both() {
        crate::emulator_install_choice::set_in_memory_for_test("xemu", None);
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        settings_at(&home.join(".local/share/xemu/xemu"));
        let kvm = program_at(&home, "Applications/xemu-kvm");
        let plain = program_at(&home, ".local/bin/xemu");
        let asked = xemu_for_disc(&roots_in(&home), None).expect_err("two programs: ask");
        assert!(
            asked.contains(&format!("{} (Recommended)", kvm.display())),
            "{asked}"
        );
        assert!(asked.contains(&plain.display().to_string()), "{asked}");
        assert!(!asked.contains("no xemu"), "{asked}");
    }

    /// Owner rule: Play once never changes what is saved, and the saved
    /// choice does not decide that start. The saved choices file is byte for
    /// byte the same afterwards; the one-time program is the one started.
    #[test]
    fn a_one_time_xemu_is_used_for_that_start_and_nothing_is_saved() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let profile = home.join(".local/share/xemu/xemu");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("xemu.toml"), b"[sys]\n").unwrap();
        let once = temp.path().join("other/xemu-kvm");
        std::fs::create_dir_all(once.parent().unwrap()).unwrap();
        std::fs::write(&once, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&once, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The saved choice names another program that is gone.
        let gone = temp.path().join("gone/xemu-kvm");
        crate::emulator_install_choice::set_in_memory_for_test(
            "xemu",
            Some(crate::emulator_install_choice::Choice::Path { path: gone.clone() }),
        );
        let mut roots = roots_in(&home);
        roots.explicit_executables = vec![gone];
        assert!(
            xemu_for_disc(&roots, None).is_err(),
            "the chosen one is gone"
        );
        let before = format!("{:?}", crate::emulator_install_choice::get("xemu"));
        roots.once = Some(XemuOnce::Program(once.clone()));
        let (_, started) = xemu_for_disc(&roots, None).expect("the one-time xemu starts");
        assert_eq!(started, once);
        assert_eq!(
            before,
            format!("{:?}", crate::emulator_install_choice::get("xemu")),
            "nothing saved or changed"
        );
        crate::emulator_install_choice::set_in_memory_for_test("xemu", None);
    }
}

#[cfg(test)]
mod decision_table_tests {
    use super::*;
    use crate::emulator_install_choice::{Choice, set_in_memory_for_test};
    use crate::patch_manager::XemuOnce;
    use std::os::unix::fs::PermissionsExt;

    #[derive(Default)]
    struct Machine {
        /// Programs, relative to the home folder.
        programs: Vec<&'static str>,
        /// A `xemu` and a `xemu-kvm` in a directory on PATH.
        on_path: Vec<&'static str>,
        /// A settings folder for the native xemu.
        native_settings: bool,
        /// The Flatpak: launcher, install folder and settings.
        flatpak: bool,
        /// Settings of a Flatpak that is not installed.
        flatpak_settings_only: bool,
        /// An EmuWiz-managed copy.
        managed: Option<&'static str>,
        /// The older program setting.
        older: Option<&'static str>,
        /// The installation chosen in Emulator Setup.
        saved: Option<&'static str>,
    }

    fn program_at(base: &std::path::Path, relative: &str) -> PathBuf {
        let path = base.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn settings(folder: PathBuf) {
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("xemu.toml"), b"[sys]\n").unwrap();
    }

    struct Built {
        _temp: tempfile::TempDir,
        home: PathBuf,
        roots: XemuProfileDiscoveryRoots,
    }

    fn build(m: &Machine) -> Built {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        for program in &m.programs {
            program_at(&home, program);
        }
        let mut path_dirs = Vec::new();
        if !m.on_path.is_empty() {
            for name in &m.on_path {
                program_at(temp.path(), &format!("pathdir/{name}"));
            }
            path_dirs.push(temp.path().join("pathdir"));
        }
        if m.native_settings {
            settings(home.join(".local/share/xemu/xemu"));
        }
        if m.flatpak {
            settings(home.join(".var/app/app.xemu.xemu/data/xemu/xemu"));
            std::fs::create_dir_all(home.join(".local/share/flatpak/app/app.xemu.xemu")).unwrap();
            crate::patch_manager::set_xemu_flatpak_launcher_for_test(Some(program_at(
                temp.path(),
                "bin/flatpak",
            )));
        } else {
            crate::patch_manager::set_xemu_flatpak_launcher_for_test(None);
            if m.flatpak_settings_only {
                settings(home.join(".var/app/app.xemu.xemu/data/xemu/xemu"));
            }
        }
        let managed = m.managed.map(|name| program_at(&home, name));
        let older = m.older.map(|name| home.join(name));
        let saved = m.saved.map(|name| home.join(name));
        set_in_memory_for_test("xemu", saved.map(|path| Choice::Path { path }));
        let roots = XemuProfileDiscoveryRoots {
            xdg_config_home: home.join(".config"),
            xdg_data_home: home.join(".local/share"),
            home: home.clone(),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: older.into_iter().collect(),
            candidate_executables: managed.into_iter().collect(),
            once: None,
            known_version_outputs: Default::default(),
            appimage_directory: None,
            path_override: Some(path_dirs),
        };
        Built {
            _temp: temp,
            home,
            roots,
        }
    }

    fn decide(m: &Machine) -> (Built, XemuDecision) {
        let built = build(m);
        let decision = decide_xemu(&built.roots, XemuDecisionInputs::default());
        (built, decision)
    }

    fn started(decision: &XemuDecision) -> String {
        match decision {
            XemuDecision::Start { program, .. } => program.display().to_string(),
            other => panic!("expected a start, got {other:?}"),
        }
    }

    fn asked(decision: &XemuDecision) -> String {
        match decision {
            XemuDecision::Ask(words) => words.clone(),
            other => panic!("expected the question, got {other:?}"),
        }
    }

    fn cannot(decision: &XemuDecision) -> (String, Vec<XemuOnce>) {
        match decision {
            XemuDecision::CannotStart { reason, others } => (reason.clone(), others.clone()),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn setup(id: &str, program: &str) -> XemuSetupFact {
        XemuSetupFact {
            profile_id: id.into(),
            program: program.into(),
            folder: format!("/home/p/.local/share/xemu/{id}").into(),
            in_data_home: true,
        }
    }

    /// A game's choice and the program chosen in Emulator Setup: the chosen
    /// program decides only on SHARED native settings.
    #[test]
    fn the_chosen_program_decides_on_native_settings_but_not_on_the_flatpaks() {
        use crate::emulator_install_choice::ChosenCopyProblem;
        let kvm_path = std::path::PathBuf::from("/home/p/Applications/xemu-kvm");
        let shared_kvm = setup("native", "/home/p/Applications/xemu-kvm");
        let shared_xemu = setup("native", "/usr/bin/xemu");
        // (1) The chosen program found twice (a link and its real path): it
        // still starts; nothing is refused.
        let twice = XemuFacts {
            game_choice: Some("native".into()),
            saved_choice: true,
            chosen_program: Some(kvm_path.clone()),
            chosen_setups: vec![shared_kvm.clone()],
            setups: vec![shared_kvm.clone(), shared_kvm.clone(), shared_xemu.clone()],
            ..XemuFacts::default()
        };
        assert_eq!(
            decide_xemu_from(&twice),
            XemuDecision::Start {
                profile_id: "native".into(),
                program: kvm_path.clone()
            }
        );
        // (2) A portable xemu's own settings folder cannot arise here: the
        // binding refuses Portable and caller-supplied configuration roots, so
        // such a setup never reaches this decision (xemu_local.rs,
        // `resolve_xemu_native_launch_binding`). Any native setup is shared.
        // (2b) A native folder outside xemu's data folder (~/.config/xemu) is
        // as shared as any: the chosen program gone, nothing else takes it.
        let config_folder = XemuSetupFact {
            profile_id: "config".into(),
            program: "/usr/bin/xemu".into(),
            folder: "/home/p/.config/xemu/xemu".into(),
            in_data_home: false,
        };
        let shared_config = XemuFacts {
            game_choice: Some("config".into()),
            saved_choice: true,
            chosen_program: Some(kvm_path.clone()),
            chosen_problem: Some(ChosenCopyProblem::Gone),
            setups: vec![config_folder],
            ..XemuFacts::default()
        };
        assert!(matches!(
            decide_xemu_from(&shared_config),
            XemuDecision::CannotStart { .. }
        ));
        // (2c) Emulator Setup's choices file unreadable: the only xemu found
        // is not taken.
        let unreadable = XemuFacts {
            game_choice: Some("native".into()),
            saved_choice: true,
            choices_unreadable: true,
            setups: vec![shared_xemu.clone()],
            ..XemuFacts::default()
        };
        assert!(matches!(
            decide_xemu_from(&unreadable),
            XemuDecision::CannotStart { .. }
        ));
        // (3) Shared native settings, the chosen program gone: no other
        // program takes its place; its own problem is said.
        let gone = XemuFacts {
            game_choice: Some("native".into()),
            saved_choice: true,
            chosen_program: Some(kvm_path),
            chosen_problem: Some(ChosenCopyProblem::Gone),
            chosen_setups: Vec::new(),
            setups: vec![shared_xemu],
            ..XemuFacts::default()
        };
        let XemuDecision::CannotStart { reason, .. } = decide_xemu_from(&gone) else {
            panic!("the chosen program is gone");
        };
        assert!(reason.contains("you chose"), "{reason}");
    }

    /// Order rules over facts alone (no disk): a chosen copy whose drive does
    /// not answer is "isn't available", never "gone", never the next one; an
    /// invalid choice higher in the order stops with its reason.
    #[test]
    fn an_invalid_choice_stops_and_a_missing_drive_says_so() {
        use crate::emulator_install_choice::ChosenCopyProblem;
        let kvm = setup("native", "/home/p/Applications/xemu-kvm");
        let other = setup("other", "/usr/bin/xemu");
        // (1) the drive does not answer.
        let drive = XemuFacts {
            saved_choice: true,
            chosen_problem: Some(ChosenCopyProblem::PlaceUnavailable {
                folder: "/mnt/usb".into(),
            }),
            setups: Vec::new(),
            programs: vec!["/mnt/usb/xemu-kvm".into(), "/usr/bin/xemu".into()],
            others: vec![XemuOnce::Program("/usr/bin/xemu".into())],
            remembered: Some("other".into()),
            ..XemuFacts::default()
        };
        let XemuDecision::CannotStart { reason, others } = decide_xemu_from(&drive) else {
            panic!("a chosen copy on an absent drive cannot start");
        };
        assert!(
            reason.contains("/mnt/usb") && reason.contains("isn't available"),
            "{reason}"
        );
        assert!(!reason.contains("can't be found"), "{reason}");
        assert_eq!(others, vec![XemuOnce::Program("/usr/bin/xemu".into())]);
        // (2) a game choice that cannot start does not fall to the installation
        // choice or the remembered setup.
        let stuck = XemuFacts {
            game_choice: Some("gone".into()),
            saved_choice: true,
            remembered: Some("other".into()),
            setups: vec![kvm.clone(), other.clone()],
            ..XemuFacts::default()
        };
        assert!(matches!(
            decide_xemu_from(&stuck),
            XemuDecision::CannotStart { .. }
        ));
        // ... and one that can start wins over everything below it.
        let wins = XemuFacts {
            game_choice: Some("other".into()),
            saved_choice: true,
            chosen_setups: vec![kvm.clone()],
            remembered: Some("native".into()),
            setups: vec![kvm.clone(), other.clone()],
            ..XemuFacts::default()
        };
        assert_eq!(
            decide_xemu_from(&wins),
            XemuDecision::Start {
                profile_id: "other".into(),
                program: "/usr/bin/xemu".into()
            }
        );
        // (3) the owner's setup, xemu-kvm: set as the older program, another
        // xemu on PATH, one settings folder: xemu-kvm starts.
        let owners = XemuFacts {
            older_setting: true,
            setups: vec![kvm.clone()],
            chosen_setups: vec![kvm.clone()],
            programs: vec![kvm.program.clone(), "/usr/bin/xemu".into()],
            chosen_program: Some(kvm.program.clone()),
            ..XemuFacts::default()
        };
        assert_eq!(
            decide_xemu_from(&owners),
            XemuDecision::Start {
                profile_id: "native".into(),
                program: "/home/p/Applications/xemu-kvm".into()
            }
        );
        // Blocker 1: the older setting is gone and the Flatpak is opened: the
        // Flatpak is NOT started in its place (another drive and saves).
        let flatpak = setup("flatpak", "/usr/bin/flatpak");
        let gone = XemuFacts {
            older_setting: true,
            setups: vec![flatpak.clone()],
            chosen_setups: Vec::new(),
            programs: vec!["/gone/xemu-kvm".into()],
            flatpak: true,
            others: vec![XemuOnce::Flatpak],
            chosen_problem: Some(ChosenCopyProblem::NotReady),
            ..XemuFacts::default()
        };
        assert!(matches!(
            decide_xemu_from(&gone),
            XemuDecision::CannotStart { .. }
        ));
        // The owner's setup, Flatpak remembered: the older setting (xemu-kvm)
        // still wins over a remembered setup of another drive.
        let remembered = XemuFacts {
            older_setting: true,
            remembered: Some("flatpak".into()),
            setups: vec![flatpak.clone(), kvm.clone()],
            chosen_setups: vec![kvm.clone()],
            ..XemuFacts::default()
        };
        assert_eq!(
            decide_xemu_from(&remembered),
            XemuDecision::Start {
                profile_id: "native".into(),
                program: "/home/p/Applications/xemu-kvm".into()
            }
        );
        // A remembered folder that two programs could start: asked.
        let two = XemuFacts {
            remembered: Some("native".into()),
            remembered_ambiguous: true,
            programs: vec!["/a/xemu-kvm".into(), "/b/xemu".into()],
            ..XemuFacts::default()
        };
        assert!(matches!(decide_xemu_from(&two), XemuDecision::Ask(_)));
        // Two settings folders for one program: the one in the data folder xemu
        // itself uses starts; with no certainty nothing is guessed and both
        // folders are named.
        let mut config = setup("config", "/home/p/Applications/xemu-kvm");
        config.folder = "/home/p/.config/xemu".into();
        config.in_data_home = false;
        let data = setup("data", "/home/p/Applications/xemu-kvm");
        let two = XemuFacts {
            programs: vec![data.program.clone()],
            setups: vec![config.clone(), data.clone()],
            ..XemuFacts::default()
        };
        assert_eq!(
            decide_xemu_from(&two),
            XemuDecision::Start {
                profile_id: "data".into(),
                program: data.program.clone()
            }
        );
        let mut other_config = config.clone();
        other_config.profile_id = "config2".into();
        other_config.folder = "/home/p/portable".into();
        let unclear = XemuFacts {
            programs: vec![data.program.clone()],
            setups: vec![config, other_config],
            ..XemuFacts::default()
        };
        let XemuDecision::CannotStart { reason, .. } = decide_xemu_from(&unclear) else {
            panic!("two folders and no certainty must hold");
        };
        assert!(reason.contains("/home/p/.config/xemu") && reason.contains("/home/p/portable"));
        // Unreadable choices: their own sentence.
        let unreadable = XemuFacts {
            saved_choice: true,
            chosen_problem: Some(ChosenCopyProblem::ChoicesUnreadable {
                kept_copy: "/c/choices.bad".into(),
            }),
            ..XemuFacts::default()
        };
        let XemuDecision::CannotStart { reason, .. } = decide_xemu_from(&unreadable) else {
            panic!("unreadable choices cannot start");
        };
        assert!(reason.contains("/c/choices.bad"), "{reason}");
    }

    /// One table over the one decision: reviewer A's cases A to G, the owner's
    /// own setup, only the Flatpak, only xemu-kvm and nothing installed.
    #[test]
    fn the_one_decision_answers_every_case() {
        let _guard = crate::emulator_install_choice::test_guard();

        // Nothing installed: nothing to start, nothing offered.
        let (_, d) = decide(&Machine::default());
        let (reason, others) = cannot(&d);
        assert!(reason.contains("no xemu"), "{reason}");
        assert!(others.is_empty());

        // Only xemu-kvm (with its settings): it starts.
        let (_, d) = decide(&Machine {
            programs: vec!["Applications/xemu-kvm"],
            native_settings: true,
            ..Machine::default()
        });
        assert!(started(&d).ends_with("Applications/xemu-kvm"));

        // Only the Flatpak: it starts (the only xemu there is).
        let (_, d) = decide(&Machine {
            flatpak: true,
            ..Machine::default()
        });
        assert!(matches!(d, XemuDecision::Start { .. }), "{d:?}");

        // C: exactly ONE working xemu, with the settings of a Flatpak that is
        // not installed lying about: a working setup keeps working, no question.
        let (_, d) = decide(&Machine {
            programs: vec!["Applications/xemu-kvm"],
            native_settings: true,
            flatpak_settings_only: true,
            ..Machine::default()
        });
        assert!(started(&d).ends_with("Applications/xemu-kvm"));

        // A never-opened xemu-kvm beside a Flatpak with settings: asked, both
        // named, xemu-kvm first and Recommended, the Flatpak not taken.
        let (b, d) = decide(&Machine {
            programs: vec!["Applications/xemu-kvm"],
            flatpak: true,
            ..Machine::default()
        });
        let words = asked(&d);
        let kvm = b.home.join("Applications/xemu-kvm");
        assert!(
            words.contains(&format!("{} (Recommended)", kvm.display())),
            "{words}"
        );
        assert!(
            words.contains("the xemu Flatpak (app.xemu.xemu)"),
            "{words}"
        );
        assert!(words.find("(Recommended)") < words.find("the xemu Flatpak"));

        // G: xemu-kvm on PATH beside the Flatpak: seen, asked, never silent.
        let (_, d) = decide(&Machine {
            on_path: vec!["xemu-kvm"],
            flatpak: true,
            ..Machine::default()
        });
        assert!(asked(&d).contains("xemu-kvm (Recommended)"));

        // Two native programs, one settings folder: asked, both named.
        let (_, d) = decide(&Machine {
            programs: vec!["Applications/xemu-kvm", ".local/bin/xemu"],
            native_settings: true,
            ..Machine::default()
        });
        let words = asked(&d);
        assert!(words.contains(".local/bin/xemu") && words.contains("xemu-kvm (Recommended)"));

        // F: nothing chosen, an xemu on PATH and an EmuWiz-managed copy: asked,
        // the managed copy is never started by itself.
        let (_, d) = decide(&Machine {
            on_path: vec!["xemu"],
            managed: Some("Managed/xemu.AppImage"),
            native_settings: true,
            ..Machine::default()
        });
        assert!(asked(&d).contains("Managed/xemu.AppImage"));

        // The owner's setup: the older setting names xemu-kvm, another xemu is
        // on PATH, one settings folder: xemu-kvm starts, no question.
        let (_, d) = decide(&Machine {
            programs: vec!["Applications/xemu-kvm"],
            on_path: vec!["xemu"],
            native_settings: true,
            older: Some("Applications/xemu-kvm"),
            ..Machine::default()
        });
        assert!(started(&d).ends_with("Applications/xemu-kvm"));

        // A: the chosen program is gone; the xemu on PATH and the Flatpak are
        // offered for a single start, nothing is started by itself.
        let (b, d) = decide(&Machine {
            on_path: vec!["xemu"],
            flatpak: true,
            native_settings: true,
            older: Some("Gone/xemu-kvm"),
            ..Machine::default()
        });
        let (_, others) = cannot(&d);
        assert!(
            others
                .iter()
                .any(|o| matches!(o, XemuOnce::Program(p) if p.ends_with("pathdir/xemu"))),
            "{others:?}"
        );
        assert!(others.contains(&XemuOnce::Flatpak));
        drop(b);

        // The saved installation choice is gone: refusal, the one other
        // xemu offered by name.
        let (b, d) = decide(&Machine {
            programs: vec!["Applications/xemu-kvm"],
            native_settings: true,
            saved: Some("Gone/xemu-kvm"),
            ..Machine::default()
        });
        let (_, others) = cannot(&d);
        assert_eq!(
            others,
            vec![XemuOnce::Program(b.home.join("Applications/xemu-kvm"))]
        );

        // D: the choice for this game or system names a setup: it starts, with
        // two xemus found and nothing else chosen.
        let (b, d) = decide(&Machine {
            programs: vec!["Applications/xemu-kvm"],
            native_settings: true,
            flatpak: true,
            ..Machine::default()
        });
        assert!(matches!(d, XemuDecision::Ask(_)));
        let native = discover_xemu_profiles(&b.roots)
            .profiles
            .into_iter()
            .find(|p| {
                p.installation_type != crate::patch_manager::XemuInstallationType::FlatpakUser
            })
            .expect("a native setup")
            .profile_id;
        let chosen = decide_xemu(
            &b.roots,
            XemuDecisionInputs {
                choice_profile: Some(&native),
                remembered: None,
            },
        );
        assert!(started(&chosen).ends_with("Applications/xemu-kvm"));
        // A remembered setup counts the same way when nothing else is chosen;
        // one that is gone is a refusal that names the others.
        let kept = decide_xemu(
            &b.roots,
            XemuDecisionInputs {
                choice_profile: None,
                remembered: Some(&native),
            },
        );
        assert!(started(&kept).ends_with("Applications/xemu-kvm"));
        let lost = decide_xemu(
            &b.roots,
            XemuDecisionInputs {
                choice_profile: None,
                remembered: Some("xemu:gone"),
            },
        );
        assert!(!cannot(&lost).1.is_empty());

        // Blocker 1: the older setting names an xemu-kvm that was never opened
        // (no settings folder) and the Flatpak is opened: nothing starts by
        // itself, the Flatpak is only offered for one start.
        let (_, d) = decide(&Machine {
            programs: vec!["Applications/xemu-kvm"],
            flatpak: true,
            older: Some("Applications/xemu-kvm"),
            ..Machine::default()
        });
        let (_, others) = cannot(&d);
        assert_eq!(others, vec![XemuOnce::Flatpak]);

        // The owner's setup WITH the Flatpak installed: xemu-kvm starts.
        let (_, d) = decide(&Machine {
            programs: vec!["Applications/xemu-kvm"],
            native_settings: true,
            flatpak: true,
            older: Some("Applications/xemu-kvm"),
            ..Machine::default()
        });
        assert!(started(&d).ends_with("Applications/xemu-kvm"));

        // The Flatpak beside the settings of a native xemu that is gone: the
        // Flatpak is the only xemu there is.
        let (_, d) = decide(&Machine {
            flatpak: true,
            native_settings: true,
            ..Machine::default()
        });
        assert!(matches!(d, XemuDecision::Start { .. }), "{d:?}");

        // A renamed AppImage beside the gone one is offered for one start.
        let (b, d) = decide(&Machine {
            programs: vec!["Applications/xemu-0.8.5-x86_64.AppImage"],
            native_settings: true,
            saved: Some("Applications/xemu.AppImage"),
            ..Machine::default()
        });
        let (_, _others) = cannot(&d);
        drop(b);

        // Owner's setup, Flatpak remembered: the older setting (xemu-kvm)
        // starts, never the remembered Flatpak with its other drive.
        let (b, _) = decide(&Machine {
            programs: vec!["Applications/xemu-kvm"],
            native_settings: true,
            flatpak: true,
            older: Some("Applications/xemu-kvm"),
            ..Machine::default()
        });
        let flatpak_id = discover_xemu_profiles(&b.roots)
            .profiles
            .into_iter()
            .find(|p| {
                p.installation_type == crate::patch_manager::XemuInstallationType::FlatpakUser
            })
            .expect("the Flatpak setup")
            .profile_id;
        let d = decide_xemu(
            &b.roots,
            XemuDecisionInputs {
                choice_profile: None,
                remembered: Some(&flatpak_id),
            },
        );
        assert!(started(&d).ends_with("Applications/xemu-kvm"), "{d:?}");

        // An AppImage under another name beside the Flatpak: asked, never silent.
        let (_, d) = decide(&Machine {
            programs: vec!["Applications/xemu-0.8.5-x86_64.AppImage"],
            flatpak: true,
            ..Machine::default()
        });
        assert!(asked(&d).contains("xemu-0.8.5-x86_64.AppImage"));

        // Play once beats everything saved: this one, for this start.
        let (b, _) = decide(&Machine {
            programs: vec!["Applications/xemu-kvm"],
            native_settings: true,
            saved: Some("Gone/xemu-kvm"),
            ..Machine::default()
        });
        let mut once = b.roots.clone();
        once.once = Some(XemuOnce::Program(b.home.join("Applications/xemu-kvm")));
        let d = decide_xemu(&once, XemuDecisionInputs::default());
        assert!(started(&d).ends_with("Applications/xemu-kvm"));

        set_in_memory_for_test("xemu", None);
        crate::patch_manager::set_xemu_flatpak_launcher_for_test(None);
    }
}

/// The xemu that Play would start and the virtual hard drive named in its
/// settings, which is where its Xbox saves are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XemuChoice {
    pub profile_id: String,
    pub program: PathBuf,
    pub drive: Option<PathBuf>,
}

/// One xemu settings folder, with the virtual hard drive named in its own
/// settings (where its Xbox saves are) and the programs that use it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XemuInstall {
    pub profile_id: String,
    /// The program that starts it when exactly one does; otherwise every
    /// program found for it (none: no program found). Shown only: starting
    /// and binding keep their exactly-one rule.
    pub programs: Vec<PathBuf>,
    pub flatpak: bool,
    pub drive: Option<PathBuf>,
    /// The console identity file (EEPROM) named in its settings. Saves the
    /// console signed are tied to it.
    pub eeprom: Option<PathBuf>,
}

/// Every xemu that could be started from `roots`, each with its own drive,
/// the one in use (`in_use`, a profile id) first. Reads settings files only.
///
/// Every copy is listed whatever is chosen in Emulator Setup, so the saves
/// on a copy Play does not use are still shown; a copy is listed with the
/// program Play starts it with when it is the chosen one. A settings folder
/// with a drive is listed even when no single program starts it (two
/// programs, or none left), so its saves are never hidden.
pub fn xemu_installs(roots: &XemuProfileDiscoveryRoots, in_use: Option<&str>) -> Vec<XemuInstall> {
    use crate::emulator_install_choice::without_choice;
    use crate::patch_manager::{XemuInstallationType, resolve_xemu_native_launch_binding};
    let chosen = discover_xemu_profiles(roots);
    let discovered = without_choice(|| discover_xemu_profiles(roots));
    let mut installs: Vec<XemuInstall> = discovered
        .profiles
        .iter()
        .filter_map(|profile| {
            let binding = chosen
                .profiles
                .iter()
                .find(|own| own.profile_id == profile.profile_id)
                .and_then(|own| resolve_xemu_native_launch_binding(own).ok())
                .or_else(|| without_choice(|| resolve_xemu_native_launch_binding(profile).ok()));
            let bound = binding.is_some();
            let programs: Vec<PathBuf> = match binding {
                Some(binding) => vec![binding.executable],
                // Every program that could use this folder, for the label.
                None => profile
                    .executable_candidates
                    .iter()
                    .filter(|candidate| {
                        candidate.installation_type == profile.installation_type
                            || (profile.installation_type == XemuInstallationType::Native
                                && candidate.installation_type == XemuInstallationType::Explicit)
                    })
                    .map(|candidate| candidate.path.clone())
                    .collect(),
            };
            let files = crate::patch_manager::inspect_xemu_game(
                profile,
                &crate::patch_manager::XemuGameRequest::default(),
            )
            .config
            .system_files;
            let path_of = |kind| {
                files
                    .iter()
                    .find(|file| file.kind == kind)
                    .and_then(|file| file.configured_path.clone())
            };
            let drive = path_of(crate::patch_manager::XemuSystemFileKind::HddImage);
            let eeprom = path_of(crate::patch_manager::XemuSystemFileKind::Eeprom);
            // Listed when a program really starts it, or its settings name a
            // drive.
            if !bound && drive.is_none() {
                return None;
            }
            Some(XemuInstall {
                profile_id: profile.profile_id.clone(),
                programs,
                flatpak: profile.installation_type
                    == crate::patch_manager::XemuInstallationType::FlatpakUser,
                drive,
                eeprom,
            })
        })
        .collect();
    in_use_first(&mut installs, in_use);
    installs
}

/// Puts the xemu in use first; the rest keep their order.
fn in_use_first(installs: &mut [XemuInstall], in_use: Option<&str>) {
    installs.sort_by_key(|install| Some(install.profile_id.as_str()) != in_use);
}

#[cfg(test)]
mod install_list_tests {
    use super::*;

    fn install(id: &str, flatpak: bool, drive: &str) -> XemuInstall {
        XemuInstall {
            profile_id: id.into(),
            programs: vec!["/p/xemu".into()],
            flatpak,
            drive: Some(drive.into()),
            eeprom: None,
        }
    }

    #[test]
    fn the_xemu_in_use_comes_first_and_each_keeps_its_own_drive() {
        let mut all = vec![
            install("flatpak", true, "/f/xbox_hdd.qcow2"),
            install("native", false, "/n/xbox_hdd.qcow2"),
        ];
        in_use_first(&mut all, Some("native"));
        assert_eq!(all[0].profile_id, "native");
        assert_eq!(
            all[0].drive.as_deref(),
            Some(Path::new("/n/xbox_hdd.qcow2"))
        );
        assert_eq!(
            all[1].drive.as_deref(),
            Some(Path::new("/f/xbox_hdd.qcow2"))
        );
        // Nothing in use: the order found is kept.
        in_use_first(&mut all, None);
        assert_eq!(all[0].profile_id, "native");
    }
}

/// [`xemu_for_disc`], with the drive. Reads settings files; changes nothing.
pub fn xemu_choice(
    roots: &XemuProfileDiscoveryRoots,
    remembered: Option<&str>,
) -> Result<XemuChoice, String> {
    xemu_choice_with(
        roots,
        XemuDecisionInputs {
            choice_profile: None,
            remembered,
        },
    )
}

/// [`xemu_choice`] with the player's choice for the system (or the game).
pub fn xemu_choice_with(
    roots: &XemuProfileDiscoveryRoots,
    inputs: XemuDecisionInputs<'_>,
) -> Result<XemuChoice, String> {
    let (profile_id, program) = xemu_for_disc_with(roots, inputs)?;
    let drive = discover_xemu_profiles(roots)
        .profiles
        .iter()
        .find(|profile| profile.profile_id == profile_id)
        .and_then(|profile| {
            crate::patch_manager::inspect_xemu_game(
                profile,
                &crate::patch_manager::XemuGameRequest::default(),
            )
            .config
            .system_files
            .into_iter()
            .find(|file| file.kind == crate::patch_manager::XemuSystemFileKind::HddImage)
            .and_then(|file| file.configured_path)
        });
    Ok(XemuChoice {
        profile_id,
        program,
        drive,
    })
}

/// The xemu a disc unpacked from a ZIP starts. The game is only known now,
/// so a choice saved for this very game (`choice_for(game_key)`, which falls
/// back to the system's choice) is used here, before the start; a choice that
/// cannot start holds with its reason and never gives another program.
pub fn xemu_for_unpacked_disc(
    roots: &XemuProfileDiscoveryRoots,
    remembered: Option<&str>,
    choice_for: &dyn Fn(&str) -> Result<Option<String>, String>,
    game_key: &str,
) -> Result<(String, PathBuf), String> {
    // Choices that cannot be read are an error, never "no choice": nothing
    // starts and the xemu found is not taken as the only one.
    let choice = choice_for(game_key)?;
    xemu_for_disc_with(
        roots,
        XemuDecisionInputs {
            choice_profile: choice.as_deref(),
            remembered,
        },
    )
}

/// Starts xemu on a disc image staged from a ZIP (see
/// [`crate::disc_zip_stage`]). The staged file goes through the same checks as
/// any `.iso`; its identity is read from it here, because a ZIP's cannot be.
pub fn launch_xemu_from_zip(
    staged: crate::zip_cartridge_stage::StagedCartridge,
    roots: &XemuProfileDiscoveryRoots,
    remembered: Option<&str>,
    choice_for: &dyn Fn(&str) -> Result<Option<String>, String>,
) -> Result<LaunchedXemuProcess, String> {
    let (request, decided) = xemu_zip_request(staged.path(), roots, remembered, choice_for)?;
    let mut process =
        preflight_and_launch_xemu(&request, &decided).map_err(|error| format!("{error:?}"))?;
    process.staged = Some(staged);
    Ok(process)
}

/// The launch request for a disc image unpacked from a ZIP, and the roots
/// that start exactly the xemu decided for it (see [`roots_for_decided`]).
/// Starts nothing.
pub fn xemu_zip_request(
    path: &std::path::Path,
    roots: &XemuProfileDiscoveryRoots,
    remembered: Option<&str>,
    choice_for: &dyn Fn(&str) -> Result<Option<String>, String>,
) -> Result<(XemuLaunchRequest, XemuProfileDiscoveryRoots), String> {
    let path = path.to_path_buf();
    let report = crate::launch::linked_content::inspect_row_identity(
        &path,
        Some(XEMU_SUPPORTED_PLATFORM_ID),
    );
    let (CanonicalIdentityStatus::Resolved(identity), _) =
        canonical_identity_from_game_report(&report)
    else {
        return Err("the disc in this ZIP could not be identified as an Xbox game".into());
    };
    let title_id = report
        .verified_xbox_title_id()
        .ok_or("the disc in this ZIP has no readable Xbox title ID")?;
    let (profile_id, expected_executable) =
        xemu_for_unpacked_disc(roots, remembered, choice_for, &identity.game_key)?;
    let decided = roots_for_start(roots, &profile_id, &expected_executable);
    let request = XemuLaunchRequest {
        selected_content_path: path,
        expected_platform_id: identity.platform_id.clone(),
        expected_game_key: identity.game_key.clone(),
        expected_xbox_title_id: title_id.to_string(),
        profile_id,
        expected_executable,
    };
    Ok((request, decided))
}

#[cfg(test)]
mod tests;
