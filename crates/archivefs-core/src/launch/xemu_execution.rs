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
    Ok(spawn_xemu(command)?)
}

/// The xemu that Play from ZIP would start. It has to be the one ordinary
/// Play uses: each xemu setup has its own virtual hard drive, and Xbox saves
/// are inside it. Asked before a disc is unpacked, so a missing or unclear
/// choice costs no time or disk space.
pub fn xemu_for_disc(
    roots: &XemuProfileDiscoveryRoots,
    remembered: Option<&str>,
) -> Result<(String, PathBuf), String> {
    let discovery = discover_xemu_profiles(roots);
    let eligible = discovery.profiles.iter().filter(|p| p.eligible).count();
    let found: Vec<Startable> = discovery
        .profiles
        .iter()
        .filter_map(|profile| {
            let binding = crate::patch_manager::resolve_xemu_native_launch_binding(profile).ok()?;
            Some(Startable {
                profile_id: profile.profile_id.clone(),
                executable: binding.executable,
            })
        })
        .collect();
    // A one-time choice names the xemu for this start alone: the one it can
    // start, whatever is saved or remembered (nothing is changed).
    if roots.once.is_some() {
        let mut found = found;
        return match (found.pop(), found.is_empty()) {
            (Some(one), true) => Ok((one.profile_id, one.executable)),
            _ => Err("the xemu you picked for this start can't be started".into()),
        };
    }
    // Nothing chosen or remembered: "the only one" only when no other xemu
    // exists at all, counting PROGRAMS (an xemu-kvm that has never been opened
    // has no settings folder yet) and the Flatpak; otherwise the person is
    // asked, with every xemu named (owner rule 2026-12-22).
    let nothing_chosen = remembered.is_none()
        && roots.explicit_executables.is_empty()
        && crate::emulator_install_choice::get("xemu").is_none()
        && crate::emulator_install_choice::choices_unreadable().is_none();
    if nothing_chosen {
        let programs = crate::patch_manager::xemu_programs_found(roots);
        let flatpak = found.iter().any(|one| is_flatpak_launcher(&one.executable));
        let everything = programs.len() + usize::from(flatpak);
        if everything > 1 || (eligible > 1 && found.len() <= 1 && !found.is_empty()) {
            return Err(which_xemu_question_for(&programs, flatpak));
        }
    }
    pick_xemu(found, remembered, &roots.explicit_executables)
}

/// The question when there is more than one xemu and none is chosen: every
/// one by its name and place, xemu-kvm first and marked "Recommended"
/// (owner's preference); nothing is chosen or saved by this.
fn which_xemu_question(found: &[Startable]) -> String {
    let programs: Vec<PathBuf> = found
        .iter()
        .filter(|one| !is_flatpak_launcher(&one.executable))
        .map(|one| one.executable.clone())
        .collect();
    let flatpak = found.iter().any(|one| is_flatpak_launcher(&one.executable));
    which_xemu_question_for(&programs, flatpak)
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
            profile_id: String::new(),
            executable: program.clone(),
        })
        .collect();
    if flatpak {
        found.push(Startable {
            profile_id: String::new(),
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
    profile_id: String,
    executable: PathBuf,
}

/// Why a chosen xemu is not started: never another one in its place.
const CHOSEN_XEMU_CANNOT_START: &str = "the xemu you chose cannot be started, so EmuWiz did not \
     start another one: each xemu has its own virtual hard drive and saves. Fix it, or choose \
     another in Emulator Setup";

/// The remembered xemu for this game, else the chosen one (a program in
/// `chosen`, or the saved choice, which the finder has already narrowed
/// `found` to), else the only one there is. With a choice that cannot be
/// started: a refusal, never another copy. With none chosen and more than one
/// xemu: no guess (and no preference for the Flatpak): the player picks.
fn pick_xemu(
    mut found: Vec<Startable>,
    remembered: Option<&str>,
    chosen: &[PathBuf],
) -> Result<(String, PathBuf), String> {
    let has_choice = !chosen.is_empty()
        || crate::emulator_install_choice::get("xemu").is_some()
        || crate::emulator_install_choice::choices_unreadable().is_some();
    let index = match remembered {
        Some(id) => found
            .iter()
            .position(|one| one.profile_id == id)
            .ok_or("the xemu you chose to use cannot be started; choose again in Emulator Setup")?,
        None => match found
            .iter()
            .position(|one| chosen.contains(&one.executable))
        {
            Some(index) => index,
            None if has_choice && found.len() != 1 => {
                return Err(CHOSEN_XEMU_CANNOT_START.into());
            }
            None if !chosen.is_empty() => return Err(CHOSEN_XEMU_CANNOT_START.into()),
            None if found.is_empty() => {
                return Err(
                    "no xemu that can be started was found; set it up in Emulator Setup".into(),
                );
            }
            None if found.len() == 1 => 0,
            None => return Err(which_xemu_question(&found)),
        },
    };
    let one = found.swap_remove(index);
    Ok((one.profile_id, one.executable))
}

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
mod disc_choice_tests {
    use super::*;

    fn two() -> Vec<Startable> {
        [
            ("native", "/a/xemu-kvm", false),
            ("flatpak", "/usr/bin/flatpak", true),
        ]
        .map(|(id, executable, _flatpak)| Startable {
            profile_id: id.into(),
            executable: executable.into(),
        })
        .into()
    }

    /// Owner rule (2026-12-22, point 8): never a silent switch to another
    /// installation, and no preference for the Flatpak. Before this change the
    /// Flatpak was taken when nothing was chosen and when the chosen program
    /// was missing; a ZIP then used a different drive from the player's own xemu.
    #[test]
    fn a_zip_never_switches_xemu_and_never_prefers_the_flatpak() {
        crate::emulator_install_choice::set_in_memory_for_test("xemu", None);
        // Nothing chosen and two xemus: ask, do not take the Flatpak.
        let asked = pick_xemu(two(), None, &[]).unwrap_err();
        assert!(asked.contains("more than one xemu"), "{asked}");
        // Every xemu by name and place, xemu-kvm first and "Recommended",
        // nothing chosen by the question itself.
        let kvm_first = which_xemu_question(&[
            Startable {
                profile_id: "flatpak".into(),
                executable: "/usr/bin/flatpak".into(),
            },
            Startable {
                profile_id: "native".into(),
                executable: "/home/p/Applications/xemu-kvm".into(),
            },
        ]);
        let kvm_at = kvm_first
            .find("/home/p/Applications/xemu-kvm (Recommended)")
            .unwrap();
        let flatpak_at = kvm_first.find("the xemu Flatpak (app.xemu.xemu)").unwrap();
        assert!(kvm_at < flatpak_at, "{kvm_first}");
        assert!(!kvm_first.contains("xemu Flatpak (app.xemu.xemu) (Recommended)"));
        // Exactly one: that one, Flatpak or not.
        let only_flatpak = two()
            .into_iter()
            .filter(|one| one.profile_id == "flatpak")
            .collect();
        assert_eq!(pick_xemu(only_flatpak, None, &[]).unwrap().0, "flatpak");
        let only_native = two()
            .into_iter()
            .filter(|one| one.profile_id != "flatpak")
            .collect();
        assert_eq!(pick_xemu(only_native, None, &[]).unwrap().0, "native");
        // A remembered one is kept; a remembered one that is gone is a refusal.
        assert_eq!(pick_xemu(two(), Some("native"), &[]).unwrap().0, "native");
        assert!(pick_xemu(two(), Some("gone"), &[]).is_err());
        // A chosen program wins; a chosen program that is not startable is a
        // refusal that names no other xemu, even with a Flatpak beside it.
        let chosen = [PathBuf::from("/a/xemu-kvm")];
        assert_eq!(pick_xemu(two(), None, &chosen).unwrap().0, "native");
        let missing = [PathBuf::from("/gone/xemu-kvm")];
        let refused = pick_xemu(two(), None, &missing).unwrap_err();
        assert!(refused.contains("did not start another one"), "{refused}");
        let only_flatpak = two()
            .into_iter()
            .filter(|one| one.profile_id == "flatpak")
            .collect();
        assert!(pick_xemu(only_flatpak, None, &missing).is_err());
        // Nothing found at all.
        assert!(pick_xemu(Vec::new(), None, &[]).is_err());
    }

    /// A saved choice (a program or a Flatpak) that finds nothing is a
    /// refusal in the same words; a saved Flatpak choice counts as a choice.
    #[test]
    fn a_saved_choice_that_cannot_start_is_a_refusal_not_another_xemu() {
        use crate::emulator_install_choice::{Choice, set_in_memory_for_test};
        set_in_memory_for_test(
            "xemu",
            Some(Choice::Flatpak {
                app_id: "app.xemu.xemu".into(),
            }),
        );
        // The finder has kept only the Flatpak, so it is the one.
        let only_flatpak = two()
            .into_iter()
            .filter(|one| one.profile_id == "flatpak")
            .collect();
        let picked = pick_xemu(only_flatpak, None, &[]);
        let nothing = pick_xemu(Vec::new(), None, &[]);
        set_in_memory_for_test("xemu", None);
        assert_eq!(picked.unwrap().0, "flatpak");
        assert!(nothing.unwrap_err().contains("did not start another one"));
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
    let (profile_id, program) = xemu_for_disc(roots, remembered)?;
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

/// Starts xemu on a disc image staged from a ZIP (see
/// [`crate::disc_zip_stage`]). The staged file goes through the same checks as
/// any `.iso`; its identity is read from it here, because a ZIP's cannot be.
pub fn launch_xemu_from_zip(
    staged: crate::zip_cartridge_stage::StagedCartridge,
    roots: &XemuProfileDiscoveryRoots,
    remembered: Option<&str>,
) -> Result<LaunchedXemuProcess, String> {
    let path = staged.path().to_path_buf();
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
    let (profile_id, expected_executable) = xemu_for_disc(roots, remembered)?;
    let request = XemuLaunchRequest {
        selected_content_path: path,
        expected_platform_id: identity.platform_id.clone(),
        expected_game_key: identity.game_key.clone(),
        expected_xbox_title_id: title_id.to_string(),
        profile_id,
        expected_executable,
    };
    let mut process =
        preflight_and_launch_xemu(&request, roots).map_err(|error| format!("{error:?}"))?;
    process.staged = Some(staged);
    Ok(process)
}

#[cfg(test)]
mod tests;
