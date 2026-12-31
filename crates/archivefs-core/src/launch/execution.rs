//! First supported slice of real RetroArch launch execution: safely
//! revalidating and spawning exactly one native or verified AppImage
//! RetroArch process for one direct, loose, regular content file.
//!
//! # Scope (Phase 1)
//!
//! - Native or verified AppImage RetroArch profiles ([`ProfileKind::Native`]
//!   and [`ProfileKind::AppImage`]) - Flatpak is refused outright, never
//!   attempted.
//! - One direct loose regular content file
//!   ([`LaunchContainerKind::PlainFile`], `requires_mount == false`) - no
//!   archive members, no mounted content, no CUE/BIN multi-file handling.
//! - `LaunchReadiness::Ready`, or `ReadyWithWarnings` whose ONLY warnings
//!   are allow-listed ([`crate::launch::planning::LaunchCandidate::retroarch_play_eligible`]: a
//!   readable but unhashed required firmware file); any other warning kind,
//!   any blocker and `Blocked` are refused, never silently accepted.
//! - Exactly one requested RetroArch core candidate, matched by profile +
//!   core stem + platform id - never a silent substitution of a different
//!   candidate the plan happened to also find.
//!
//! # What this module is not
//!
//! - It never builds a GUI Launch button and is not wired to one yet.
//! - It never launches a standalone emulator.
//! - It never touches Dolphin mods, cheats, RomM, DAT, Library View
//!   History, ES-DE writes, or the shared transaction system.
//! - It never interprets a shell: every process is spawned via
//!   [`std::process::Command::new`] plus [`std::process::Command::args`],
//!   never `sh -c` and never one concatenated command string. See
//!   [`spawn_retroarch`].
//! - It never re-derives argv itself - the exact executable/`-L`/core/
//!   content argument list always comes from
//!   [`crate::launch::retroarch_command::build_retroarch_command_plan`],
//!   rebuilt fresh from a freshly re-validated identity/content/environment
//!   (see [`preflight_retroarch_launch`]'s own doc comment for exactly why
//!   the old readiness report is never trusted alone).
//! - It never adds an automatic timeout, kill, or relaunch - RetroArch is a
//!   long-running, user-facing process the caller owns; see
//!   [`LaunchedRetroArchProcess`]'s own doc comment.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::emulator_environment::ReadOnlyHostFilesystem;
use crate::emulator_environment::retroarch::{
    AppImageIdentificationConfidence, DiscoveryEnvironment, DiscoveryError, ExecutableState,
    ProfileKind, ProfileRef, RetroArchEnvironmentReport, discover_retroarch_environment,
};
use crate::game_identity::inspect_catalogued_game_identity;
use crate::launch::evidence_bridge::canonical_identity_from_game_report;
use crate::launch::planning::{
    CanonicalIdentityStatus, LaunchContainerKind, LaunchContentRef, LaunchTarget, ResolvedIdentity,
    build_launch_plan,
};
use crate::launch::process_spawn::{self, WatchedProcess};

#[cfg(test)]
use crate::launch::readiness::LaunchReadiness;
use crate::launch::retroarch_command::{
    RetroArchCommand, build_retroarch_command_plan_with_grants,
};

/// Replaces the one argv entry naming `content` with `replacement`. Fails
/// closed when the content argument cannot be found exactly once.
fn swap_content_argument(
    arguments: &mut [std::ffi::OsString],
    content: &std::path::Path,
    replacement: &std::path::Path,
) -> Result<(), String> {
    let wanted = content.as_os_str();
    let positions: Vec<usize> = arguments
        .iter()
        .enumerate()
        .filter(|(_, arg)| arg.as_os_str() == wanted)
        .map(|(index, _)| index)
        .collect();
    match positions.as_slice() {
        [index] => {
            arguments[*index] = replacement.as_os_str().to_owned();
            Ok(())
        }
        _ => Err("the emulator command does not name the game file exactly once".into()),
    }
}

/// Caps how much of the *start* of a launched process's output this module
/// retains in memory - a diagnostic aid for a failed/crashed launch, never a
/// full log. Re-exports [`process_spawn::PROCESS_STDERR_CAPTURE_LIMIT`] under
/// this module's existing name. A launch that asks RetroArch for detailed
/// logging also keeps up to
/// [`process_spawn::DIAGNOSTIC_TAIL_CAPTURE_LIMIT`] bytes from the end, plus
/// one marker line: see [`process_spawn::OutputCapture::Diagnostic`].
pub const LAUNCH_STDERR_CAPTURE_LIMIT: usize = process_spawn::PROCESS_STDERR_CAPTURE_LIMIT;

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

/// The narrow, immutable set of facts identifying exactly which
/// user-authorized RetroArch launch is being requested. Never an arbitrary
/// command string - every field here only ever *selects* which
/// already-existing, already-reviewed [`crate::launch::planning::LaunchCandidate`]
/// to revalidate and launch; none of it is ever passed to a shell or used
/// to build argv directly (see [`preflight_retroarch_launch`]).
///
/// `expected_platform_id` and `expected_game_key` together are the
/// "expected canonical identity" the caller already approved (typically
/// from an earlier [`crate::launch::planning::CanonicalIdentityStatus::Resolved`]
/// the user was shown) - re-checked fresh at preflight time, never trusted
/// from the moment this request was built. `expected_platform_id` doubles
/// as the platform the requested candidate's own
/// [`LaunchTarget::RetroArchCore::platform_id`] must match: in this
/// single-resolved-identity pipeline the two are always the same value by
/// construction, so this module deliberately carries one field rather than
/// two that could silently drift apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetroArchLaunchRequest {
    /// Explicit native Saturn authority; absent for every other platform.
    pub saturn_core_selection: Option<super::saturn_core_selection::SaturnCoreSelection>,
    /// The launch option id the user explicitly chose for this game or system
    /// (see [`super::launch_choice`]). Preflight re-applies it to the freshly
    /// rebuilt plan; it can only make the candidate it names usable, never
    /// bypass another check.
    pub launch_choice: Option<String>,
    /// Source-aware snapshot authority shown at readiness; absent on other platforms.
    pub expected_snapshot_evidence:
        Option<crate::classic_trainer_evidence::snapshot::SnapshotEvidence>,
    /// The exact, direct content file the user selected - never an outer
    /// archive path and never a mount point.
    pub selected_content_path: PathBuf,
    pub expected_platform_id: String,
    pub expected_game_key: String,
    /// Which discovered RetroArch profile (native/AppImage/Flatpak x
    /// user/system) the candidate must belong to.
    pub profile: ProfileRef,
    /// Which discovered core (by its `.info`/library stem) the candidate
    /// must use.
    pub core_stem: String,
    /// The exact AppImage executable selected from the reviewed discovery
    /// report. Native requests leave this unset. An AppImage request without
    /// this binding is refused rather than selecting a replacement path.
    pub expected_appimage_executable: Option<PathBuf>,
    /// Exact program shown when this request was created, with freshness identity.
    pub expected_executable_binding: Option<RetroArchExecutableBinding>,
    /// Settings scope shown for that installation, never a replacement profile.
    pub expected_configuration_file: Option<PathBuf>,
}

/// An executable shown to the user, including its filesystem identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetroArchExecutableBinding {
    pub path: PathBuf,
    pub identity: LaunchContentIdentity,
}

impl RetroArchExecutableBinding {
    pub fn capture(path: PathBuf) -> std::io::Result<Self> {
        let metadata = fs::symlink_metadata(&path)?;
        if !metadata.is_file() {
            return Err(std::io::Error::other(
                "RetroArch program is not a regular file",
            ));
        }
        Ok(Self {
            path,
            identity: LaunchContentIdentity::capture(&metadata),
        })
    }
    fn matches(&self, path: &Path) -> bool {
        self.path == path
            && fs::symlink_metadata(path).is_ok_and(|metadata| {
                metadata.is_file() && LaunchContentIdentity::capture(&metadata) == self.identity
            })
    }
}

// ---------------------------------------------------------------------------
// Content identity
// ---------------------------------------------------------------------------

/// A launch-specific, point-in-time filesystem identity for the content
/// file being launched - captured once during preflight and re-checked
/// immediately before spawn (step 9), so a swap of the file at the same
/// path between those two moments is detected rather than silently
/// launched. Mirrors the `(device, inode, size, mtime)` shape this crate
/// already uses for the same purpose elsewhere (`shared_transaction`'s
/// `same_file`, `SharedDirectoryIdentity`; `dolphin_local`'s
/// `DolphinDirectoryIdentity`) - device/inode are the *only* platform-
/// specific part (`0` on non-Unix, where they carry no comparable meaning),
/// size and modification time are always real.
pub use crate::launch::process_spawn::CapturedFileIdentity as LaunchContentIdentity;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchPreflightErrorKind {
    /// The requested content path is not absolute.
    ContentPathNotAbsolute,
    /// The requested content path does not exist or could not be
    /// inspected.
    ContentNotFound,
    /// The requested content path is a symlink.
    ContentIsSymlink,
    /// The requested content path is not a regular file (directory,
    /// device, etc).
    ContentNotRegularFile,
    /// The requested content path is itself a mount-input archive
    /// (zip/7z/rar) - an outer archive path is never a runnable content
    /// path in this module, exactly like the rest of the launch pipeline.
    ContentRequiresMount,
    /// The requested profile kind is not supported by the route that asked.
    /// A Flatpak profile is accepted for plain Play
    /// ([`prepare_retroarch_launch_with_playlist`], which also serves
    /// multi-disc playlists, the Saturn core choice and the read-only launch
    /// check a per-game bezel is planned from); every route that needs
    /// RetroArch's own program on the host (cheats, trainers, the Cheat
    /// Finder) still refuses it. AppImage is authorized only by this
    /// RetroArch-specific preflight path.
    UnsupportedProfileKind,
    /// The selected AppImage is no longer present in fresh discovery.
    AppImageMissing,
    /// The selected AppImage no longer has exact RetroArch identity evidence,
    /// or fresh discovery resolves its profile to a different executable.
    AppImageVerificationStale,
    /// The selected AppImage is a symlink or is no longer a regular file.
    AppImageUnsafe,
    /// The selected AppImage no longer has an execute bit. EmuWiz never
    /// changes permissions automatically.
    AppImageNotExecutable,
    /// Fresh re-inspection produced `Unknown` or `Conflicting` identity -
    /// never resolved to one trustworthy answer.
    IdentityUnresolved,
    /// Fresh identity resolved, but its platform id or game key differs
    /// from what the request expected - the content at this path is not
    /// the game the user approved.
    IdentityMismatch,
    /// Fresh RetroArch environment discovery itself failed (e.g. no home
    /// directory could be determined).
    DiscoveryFailed,
    /// No candidate in the freshly rebuilt plan matches the requested
    /// profile/core stem/platform id - never substituted with a different
    /// candidate the plan happened to also contain.
    RequestedCandidateNotFound,
    /// The matched candidate is not Play-eligible
    /// ([`crate::launch::planning::LaunchCandidate::retroarch_play_eligible`]) - `Blocked`, or
    /// `ReadyWithWarnings` with a warning that is not allow-listed.
    CandidateNotReady,
    /// The matched candidate's content is not the narrow, direct,
    /// non-mounted plain-file shape this phase supports, even though its
    /// readiness reported `Ready` - defense in depth against a future
    /// planner change silently widening what counts as "Ready".
    CandidateContentUnsupported,
    /// [`build_retroarch_command_plan_with_grants`] itself reported blockers.
    CommandBlocked,
    /// More than one distinct RetroArch executable serves the selected
    /// profile, so none is started; `detail` names them.
    ExecutableAmbiguous,
    /// The explicit installation, executable identity or settings scope changed.
    ExecutableSelectionStale,
    /// [`build_retroarch_command_plan_with_grants`] reported no blockers but also no
    /// command - should be unreachable given the checks above, but never
    /// assumed.
    CommandMissing,
    /// The resolved executable no longer exists.
    ExecutableMissing,
    /// The resolved executable is a symlink or not a regular file.
    ExecutableUnsafe,
    /// The resolved executable is not marked executable.
    ExecutableNotExecutable,
    /// The resolved core library no longer exists.
    CoreMissing,
    /// The resolved core library is a symlink or not a regular file.
    CoreUnsafe,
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
pub struct LaunchPreflightError {
    pub kind: LaunchPreflightErrorKind,
    pub detail: String,
}

fn preflight_error(
    kind: LaunchPreflightErrorKind,
    detail: impl Into<String>,
) -> LaunchPreflightError {
    LaunchPreflightError {
        kind,
        detail: detail.into(),
    }
}

#[derive(Debug)]
pub enum LaunchSpawnError {
    Spawn(std::io::Error),
}

#[derive(Debug)]
pub enum LaunchExecutionError {
    Preflight(LaunchPreflightError),
    Spawn(LaunchSpawnError),
}

impl From<LaunchPreflightError> for LaunchExecutionError {
    fn from(error: LaunchPreflightError) -> Self {
        Self::Preflight(error)
    }
}

impl From<LaunchSpawnError> for LaunchExecutionError {
    fn from(error: LaunchSpawnError) -> Self {
        Self::Spawn(error)
    }
}

// ---------------------------------------------------------------------------
// Preflight
// ---------------------------------------------------------------------------

/// Live-revalidates `request` from scratch and returns the exact,
/// freshly-rebuilt [`RetroArchCommand`] safe to spawn - or refuses with a
/// [`LaunchPreflightError`] naming exactly why.
///
/// # Why nothing from before this call is trusted
///
/// A [`crate::launch::planning::LaunchPlan`]/readiness report the user saw
/// earlier (e.g. on the Selected page) may be arbitrarily stale by the time
/// they click Launch: the content file could have been deleted, replaced,
/// or moved; RetroArch could have been uninstalled, updated, or had a core
/// removed; the disc/cartridge identity itself could have changed if the
/// path was reused for different content. This function repeats every
/// identity/content/environment inspection fresh, using exactly the same
/// authoritative machinery the rest of this crate already trusts
/// ([`inspect_game_identity`], [`discover_retroarch_environment`],
/// [`build_launch_plan`], [`build_retroarch_command_plan_with_grants`]) - it never
/// re-derives or shortcuts any of their own logic.
///
/// # Sequence
///
/// 1. `request.selected_content_path` must be absolute.
/// 2. The content must exist, not be a symlink, be a regular file, and not
///    be an outer archive/mount-input path (`crate::archive_kind` reports
///    a mount-input [`crate::ArchiveKind`]).
/// 3. A [`LaunchContentIdentity`] is captured from the content's current
///    metadata.
/// 4. `request.profile.profile_kind` must be Native or a freshly verified,
///    exact-path-bound AppImage profile. Flatpak is refused here before any
///    plan exists: the command this function returns is used by routes that
///    rewrite it for RetroArch's own program (cheats, trainers, the Cheat
///    Finder). Plain Play accepts a Flatpak profile through
///    [`prepare_retroarch_launch_with_playlist`], which runs these same
///    steps and returns the `flatpak run` command unmodified.
/// 5. The content is freshly re-identified via [`inspect_game_identity`]
///    (never the caller's old report) and converted through
///    [`canonical_identity_from_game_report`]; the result must be
///    `Resolved` with exactly `request.expected_platform_id`/
///    `expected_game_key` - `Unknown`, `Conflicting`, or any mismatch is
///    refused.
/// 6. The RetroArch environment is freshly rediscovered via
///    [`discover_retroarch_environment`] - never the caller's cached
///    discovery.
/// 7. [`build_launch_plan`] is rebuilt from the fresh identity, a
///    [`LaunchContentRef`] describing exactly this direct, non-mounted
///    plain file, the fresh environment, and no standalone profiles/
///    remembered preferences (out of scope for this phase). The candidate
///    matching `request.profile`/`core_stem`/`expected_platform_id` is
///    found - never substituted with a different one.
/// 8. That candidate must be [`crate::launch::planning::LaunchCandidate::retroarch_play_eligible`]
///    (Ready, or ReadyWithWarnings carrying only the allow-listed
///    unverified-firmware warning, re-derived from the fresh firmware probe
///    in step 7) and its content must still be the narrow direct-plain-file shape
///    this phase supports.
/// 9. [`build_retroarch_command_plan_with_grants`] is rebuilt from the fresh identity/
///    candidate/environment; it must report no blockers and a command.
/// 10. Immediately before returning: the executable and core library are
///     re-checked to still exist, not be symlinks, and be regular files
///     (the executable must also still be marked executable); the content
///     is re-inspected once more and its [`LaunchContentIdentity`] must
///     still equal the one captured in step 3.
pub fn preflight_retroarch_launch(
    request: &RetroArchLaunchRequest,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> Result<RetroArchCommand, LaunchPreflightError> {
    preflight_retroarch_launch_for(
        request,
        filesystem,
        environment,
        FlatpakProfiles::Refused,
        &[],
    )
}

/// [`preflight_retroarch_launch`] for a launch with cheats, which accepts a
/// Flatpak RetroArch too: the command's `executable` is then the `flatpak`
/// program ([`own_program`] names RetroArch itself), and the caller shows
/// the sandbox its own launch folder
/// ([`super::retroarch_command::flatpak_arguments_with_launch_folder`]).
///
/// [`own_program`]: crate::cheat_finder::retroarch_stdin::flatpak::own_program
pub fn preflight_retroarch_cheat_launch(
    request: &RetroArchLaunchRequest,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> Result<RetroArchCommand, LaunchPreflightError> {
    preflight_retroarch_launch_for(
        request,
        filesystem,
        environment,
        FlatpakProfiles::PlainPlay,
        &[],
    )
}

/// Whether a preflight may return a command for a Flatpak RetroArch.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FlatpakProfiles {
    /// The caller goes on to use `command.executable` as RetroArch itself or
    /// to rewrite its arguments; for a Flatpak launch the executable is the
    /// `flatpak` program and every path must stay inside what the sandbox is
    /// shown, so such a caller is refused.
    Refused,
    /// Plain Play, where the command is started exactly as planned, and
    /// launches with cheats, which only add to it.
    PlainPlay,
}

/// What RetroArch's own settings say about keeping saves beside the game.
enum SavesBesideGame {
    No,
    /// Save files or save states (`what`) are kept in the game's folder,
    /// turned on in the settings file `file`.
    Yes {
        what: &'static str,
        file: PathBuf,
    },
    /// Where saves go cannot be proved; the launch is refused with this.
    Unprovable(String),
}

/// Whether the Flatpak RetroArch keeps save files or states beside the game.
///
/// Reads `retroarch.cfg` and the default-location override files for this
/// core and game; never writes. A settings file that includes others cannot
/// be proved.
fn flatpak_saves_beside_game(
    profile: &crate::emulator_environment::retroarch::RetroArchProfile,
    core_stem: &str,
    content_path: &Path,
) -> SavesBesideGame {
    use crate::cheat_finder::play_protect::content_dir_settings;
    if profile.config_file.path.lossy || profile.config_directory.path.lossy {
        return SavesBesideGame::Unprovable(
            "the Flatpak RetroArch's settings path is not exact".into(),
        );
    }
    let core_name = profile
        .cores
        .iter()
        .find(|core| core.core_stem == core_stem)
        .and_then(|core| match &core.info {
            crate::emulator_environment::retroarch::CoreInfoFinding::Found {
                core_name, ..
            } => core_name.clone(),
            _ => None,
        })
        .filter(|name| !name.is_empty() && !name.contains(['/', '\\', '\0']) && name != "..");
    let mut files = vec![PathBuf::from(&profile.config_file.path.display)];
    if let Some(name) = &core_name {
        let folder = Path::new(&profile.config_directory.path.display)
            .join("config")
            .join(name);
        files.push(folder.join(format!("{name}.cfg")));
        for part in [
            content_path.file_stem(),
            content_path.parent().and_then(Path::file_name),
        ]
        .into_iter()
        .flatten()
        {
            let mut file_name = part.to_os_string();
            file_name.push(".cfg");
            files.push(folder.join(file_name));
        }
    }
    for file in files {
        match fs::symlink_metadata(&file) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            _ => {}
        }
        match content_dir_settings(&file) {
            Ok((saves, states)) if saves == Some(true) || states == Some(true) => {
                return SavesBesideGame::Yes {
                    what: if saves == Some(true) {
                        "save files"
                    } else {
                        "save states"
                    },
                    file,
                };
            }
            Ok(_) => {}
            Err(detail) => {
                return SavesBesideGame::Unprovable(format!(
                    "where the Flatpak RetroArch keeps saves cannot be proved ({detail})"
                ));
            }
        }
    }
    SavesBesideGame::No
}

/// The filesystem type of the mount `folder` is on, from the text of
/// `/proc/self/mountinfo`: the longest mount point that contains it.
fn mount_type_of(mountinfo: &str, folder: &Path) -> Option<String> {
    let mut best: Option<(usize, String)> = None;
    for line in mountinfo.lines() {
        let Some((before, after)) = line.split_once(" - ") else {
            continue;
        };
        let (Some(point), Some(kind)) = (before.split(' ').nth(4), after.split(' ').next()) else {
            continue;
        };
        // The kernel writes space, tab, newline and backslash as octal.
        let point = point
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\");
        if folder.starts_with(&point) && best.as_ref().is_none_or(|(len, _)| point.len() >= *len) {
            best = Some((point.len(), kind.to_string()));
        }
    }
    best.map(|(_, kind)| kind)
}

/// Why an emulator's saves must not, or cannot, be written into `folder`:
/// `None` for an ordinary writable folder of the person's own library.
///
/// EmuWiz itself never writes there in any case. This only decides whether a
/// Flatpak RetroArch that is set to keep saves beside the game may be shown
/// the folder read-write, as a native RetroArch already has it. An archive
/// EmuWiz opened for this launch, a read-only drive or mount, an archive or
/// remote mount (any FUSE filesystem other than a plain disk or a union of
/// disks) and a folder the person cannot write to are all refused.
fn game_folder_cannot_take_saves(folder: &Path, mountinfo: &str) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    let temp = std::env::temp_dir();
    if folder.strip_prefix(&temp).is_ok_and(|inside| {
        inside.components().next().is_some_and(|first| {
            let name = first.as_os_str().to_string_lossy();
            name.starts_with(crate::zip_cartridge_stage::STAGE_PREFIX)
                || name.starts_with(crate::archive_mount_stage::MOUNT_PREFIX)
        })
    }) {
        return Some("the game is played from inside an archive, which is opened read-only".into());
    }
    match mount_type_of(mountinfo, folder) {
        None => return Some("what kind of drive the game's folder is on could not be read".into()),
        Some(kind)
            if (kind == "fuse" || kind.starts_with("fuse."))
                && !matches!(
                    kind.as_str(),
                    "fuse.mergerfs" | "fuse.unionfs" | "fuse.unionfs-fuse"
                ) =>
        {
            return Some(format!(
                "the game's folder is on an archive or remote mount ({kind}), which is never written to"
            ));
        }
        Some(_) => {}
    }
    let Ok(name) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else {
        return Some("the game's folder has a name that cannot be checked".into());
    };
    // SAFETY: `name` is a valid NUL-terminated path and `stats` is a
    // zero-initialised plain struct the call only writes into.
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(name.as_ptr(), &mut stats) } != 0 {
        return Some("the game's folder could not be inspected".into());
    }
    if stats.f_flag & libc::ST_RDONLY != 0 {
        return Some("the game's folder is on a read-only drive or mount".into());
    }
    // SAFETY: `name` is a valid NUL-terminated path.
    if unsafe { libc::access(name.as_ptr(), libc::W_OK) } != 0 {
        return Some("you do not have permission to write to the game's folder".into());
    }
    None
}

/// The extra access a Flatpak RetroArch launch needs because of where its
/// own settings keep saves, or why the launch would lose them.
///
/// Normally none: the game's folder is shown read-only. When RetroArch is set
/// to keep save files or states beside the game, the folder is shown
/// read-write instead, exactly as a native RetroArch has it, but only for a
/// loose game in a folder that can take them. A game played from a private
/// copy keeps such saves beside the copy, so its library folder stays
/// read-only.
fn flatpak_save_access(
    profile: &crate::emulator_environment::retroarch::RetroArchProfile,
    core_stem: &str,
    platform_id: &str,
    content_path: &Path,
) -> Result<Vec<crate::launch::installation::VisibilityGrant>, String> {
    let (what, file) = match flatpak_saves_beside_game(profile, core_stem, content_path) {
        SavesBesideGame::No => return Ok(Vec::new()),
        SavesBesideGame::Unprovable(detail) => return Err(detail),
        SavesBesideGame::Yes { what, file } => (what, file),
    };
    if super::amiga_hdf_working_copy::applies(platform_id, content_path)
        || super::game_working_copy::applies(platform_id, content_path)
    {
        return Ok(Vec::new());
    }
    let Some(folder) = content_path.parent() else {
        return Err("the game file has no containing folder".into());
    };
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    if let Some(why) = game_folder_cannot_take_saves(folder, &mountinfo) {
        return Err(format!(
            "the Flatpak RetroArch is set to keep {what} beside the game ({}), but {why}, so they would be lost. Set a save folder in RetroArch instead (Settings > Saving: turn off writing saves and save states to the content folder), or use a native RetroArch",
            file.display()
        ));
    }
    Ok(vec![crate::launch::installation::VisibilityGrant {
        path: folder.to_path_buf(),
        access: crate::launch::installation::Access::ReadWrite,
        reason: "RetroArch's own settings keep saves beside the game",
    }])
}

/// The extra folders Play shows a Flatpak RetroArch for this game because of
/// where its own settings keep saves (the game's folder read-write when they
/// are kept beside the game), or why Play refuses: exactly what the launch
/// computes, for the launch command preview.
///
/// It reads RetroArch's settings files, the mount table and the game's folder
/// (which may be on slow storage), so it must never run on the GUI thread.
pub fn flatpak_play_save_grants(
    profile: &crate::emulator_environment::retroarch::RetroArchProfile,
    core_stem: &str,
    platform_id: &str,
    content_path: &Path,
) -> Result<Vec<crate::launch::installation::VisibilityGrant>, String> {
    flatpak_save_access(profile, core_stem, platform_id, content_path)
}

/// A multi-disc playlist for a Flatpak RetroArch: RetroArch keeps saves
/// "beside the game" beside the playlist it was given, which is EmuWiz's own
/// playlist file, shown to the sandbox read-only. Such saves would be lost,
/// so that combination is refused with the reason and what works instead.
fn flatpak_playlist_save_access(
    profile: &crate::emulator_environment::retroarch::RetroArchProfile,
    core_stem: &str,
    content_path: &Path,
) -> Result<(), String> {
    match flatpak_saves_beside_game(profile, core_stem, content_path) {
        SavesBesideGame::No => Ok(()),
        SavesBesideGame::Unprovable(detail) => Err(detail),
        SavesBesideGame::Yes { what, file } => Err(format!(
            "the Flatpak RetroArch is set to keep {what} beside the game ({}); with a multi-disc playlist RetroArch would put them beside EmuWiz's playlist, which its sandbox is shown read-only, so they would be lost. Set a save folder in RetroArch instead (Settings > Saving: turn off writing saves and save states to the content folder), or use a native RetroArch",
            file.display()
        )),
    }
}

/// `playlist_grants` is empty unless a Flatpak RetroArch is about to be
/// handed a multi-disc playlist: then it is what that playlist needs shown
/// ([`crate::launch::multidisc_launch::flatpak_playlist_grants`]).
fn preflight_retroarch_launch_for(
    request: &RetroArchLaunchRequest,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
    flatpak: FlatpakProfiles,
    playlist_grants: &[crate::launch::installation::VisibilityGrant],
) -> Result<RetroArchCommand, LaunchPreflightError> {
    // --- 1-3: content path facts + identity capture ---
    let content_path = &request.selected_content_path;
    if !content_path.is_absolute() {
        return Err(preflight_error(
            LaunchPreflightErrorKind::ContentPathNotAbsolute,
            "requested content path is not absolute",
        ));
    }
    let content_identity = inspect_and_capture_content_identity(content_path)?;
    // A file inside EmuWiz's prepared-media store is started only as the
    // launch file of a prepared copy that still passes its receipt checks
    // (never a track, a work-in-progress folder, or a copy that changed).
    if let Some(detail) = crate::recovery::prepared_media::launch_refusal(content_path) {
        return Err(preflight_error(
            LaunchPreflightErrorKind::CandidateContentUnsupported,
            detail,
        ));
    }

    // A disc sheet reached through a library link is checked where it really
    // is: its tracks are beside the real sheet, not beside the link.
    let real_sheet = if super::linked_media::is_linked_descriptor(content_path) {
        Some(
            crate::scan_links::linked_game_binding(content_path)
                .map_err(|detail| {
                    preflight_error(
                        LaunchPreflightErrorKind::CandidateContentUnsupported,
                        detail,
                    )
                })?
                .target,
        )
    } else {
        None
    };
    if let Some(detail) = crate::ingestion::disc_sheet::launch_refusal(
        real_sheet.as_deref().unwrap_or(content_path),
        &request.expected_platform_id,
    ) {
        return Err(preflight_error(
            LaunchPreflightErrorKind::CandidateContentUnsupported,
            detail,
        ));
    }

    // A prepared Saturn copy is removed or replaced as a whole, so saves must
    // not be kept beside it: the same check a game inside an archive passes.
    if request.expected_platform_id == crate::recovery::capability::SATURN
        && crate::recovery::prepared_media::is_prepared_launch(content_path)
    {
        staged_launch_is_safe(request, filesystem, environment).map_err(|detail| {
            preflight_error(
                LaunchPreflightErrorKind::CandidateContentUnsupported,
                format!("the prepared copy cannot be launched: {detail}"),
            )
        })?;
    }

    // --- 4: RetroArch-specific profile kind gate ---
    if request.profile.profile_kind == ProfileKind::Flatpak && flatpak == FlatpakProfiles::Refused {
        return Err(preflight_error(
            LaunchPreflightErrorKind::UnsupportedProfileKind,
            "this kind of launch needs RetroArch's own program on this computer; the Flatpak RetroArch is supported for Play, with or without cheats",
        ));
    }

    // --- 5: fresh identity re-inspection ---
    // An owner-approved unverified launch (a ZX tape, or since 2026-11-09 any
    // single-file game whose system is established) carries no DAT snapshot;
    // its identity is re-derived from the file below instead.
    let unverified_media = super::unverified_media::is_unverified_key(&request.expected_game_key);
    let snapshot_evidence = if unverified_media {
        if request.expected_snapshot_evidence.is_some() {
            return Err(preflight_error(
                LaunchPreflightErrorKind::IdentityMismatch,
                "An unverified tape launch must not carry snapshot evidence.",
            ));
        }
        None
    } else if request.expected_platform_id == "ZX Spectrum" {
        let evidence = request
            .expected_snapshot_evidence
            .as_ref()
            .filter(|e| e.path() == content_path)
            .ok_or_else(|| {
                preflight_error(
                    LaunchPreflightErrorKind::IdentityUnresolved,
                    "Missing snapshot readiness authority; recheck this game.",
                )
            })?;
        let current = evidence.revalidate().map_err(|detail| {
            preflight_error(LaunchPreflightErrorKind::IdentityUnresolved, detail)
        })?;
        Some(current)
    } else {
        if request.expected_snapshot_evidence.is_some() {
            return Err(preflight_error(
                LaunchPreflightErrorKind::IdentityMismatch,
                "Snapshot evidence does not match the selected platform.",
            ));
        }
        None
    };
    let identity_status = if let Some(evidence) = &snapshot_evidence {
        let identity = evidence.identity();
        if !matches!(&identity, CanonicalIdentityStatus::Resolved(r) if r.game_key == request.expected_game_key)
        {
            return Err(preflight_error(
                LaunchPreflightErrorKind::IdentityMismatch,
                "Snapshot identity changed since readiness.",
            ));
        }
        identity
    } else if unverified_media {
        match super::unverified_media::platform_media_identity_fresh(
            content_path,
            &request.expected_platform_id,
        ) {
            Some(identity) if identity.game_key == request.expected_game_key => {
                CanonicalIdentityStatus::Resolved(identity)
            }
            _ => {
                return Err(preflight_error(
                    LaunchPreflightErrorKind::IdentityUnresolved,
                    "The game file changed or is no longer a format this system accepts; recheck this game.",
                ));
            }
        }
    } else {
        fresh_identity_status(content_path, request)?
    };
    // Whatever route identified it, a file whose own header names another
    // system is never started as this one (owner policy 2026-11-09).
    if let super::unverified_media::MediaSystemEvidence::Contradicts(other) =
        super::unverified_media::media_system_evidence(content_path, &request.expected_platform_id)
    {
        return Err(preflight_error(
            LaunchPreflightErrorKind::IdentityUnresolved,
            format!(
                "The game file's own header says it is for {}, not {}; EmuWiz will not start it with this system.",
                crate::platform::display_name_for(other),
                crate::platform::display_name_for(&request.expected_platform_id),
            ),
        ));
    }
    super::nkit_readiness::check_raw_nkit_launch(&request.expected_platform_id, content_path)
        .map_err(|detail| {
            preflight_error(
                LaunchPreflightErrorKind::CandidateContentUnsupported,
                detail,
            )
        })?;

    // --- 6: fresh environment discovery ---
    let fresh_environment = discover_retroarch_environment(filesystem, environment).map_err(
        |error: DiscoveryError| {
            let kind = if error == DiscoveryError::ExecutableSelectionUnavailable {
                LaunchPreflightErrorKind::ExecutableSelectionStale
            } else {
                LaunchPreflightErrorKind::DiscoveryFailed
            };
            preflight_error(kind, error.to_string())
        },
    )?;

    if let Some(expected) = &request.expected_configuration_file {
        let profile = fresh_environment.profiles.iter().find(|profile| {
            profile.profile_kind == request.profile.profile_kind
                && profile.scope == request.profile.scope
        });
        if !profile.is_some_and(|profile| {
            !profile.config_file.path.lossy
                && Path::new(&profile.config_file.path.display) == expected
        }) {
            return Err(preflight_error(
                LaunchPreflightErrorKind::ExecutableSelectionStale,
                "The RetroArch settings scope changed; recheck the selected installation in Emulator Setup.",
            ));
        }
    }

    if let Some((kind, detail)) = crate::satellaview::launch_refusal(
        content_path,
        &request.expected_platform_id,
        &request.core_stem,
        &fresh_environment,
        request.profile,
    ) {
        let kind = if kind == super::readiness::LaunchBlockerKind::RequiredFirmwareMissing {
            LaunchPreflightErrorKind::CandidateNotReady
        } else {
            LaunchPreflightErrorKind::CandidateContentUnsupported
        };
        return Err(preflight_error(kind, detail));
    }

    if request.profile.profile_kind == ProfileKind::AppImage {
        revalidate_appimage_profile(
            &fresh_environment,
            request.profile,
            request.expected_appimage_executable.as_deref(),
        )?;
    }
    let flatpak_grants = match fresh_environment.profiles.iter().find(|profile| {
        request.profile.profile_kind == ProfileKind::Flatpak
            && profile.profile_kind == request.profile.profile_kind
            && profile.scope == request.profile.scope
    }) {
        Some(profile) if !playlist_grants.is_empty() => {
            flatpak_playlist_save_access(profile, &request.core_stem, content_path).map_err(
                |detail| {
                    preflight_error(LaunchPreflightErrorKind::MultiDiscPlaylistRefused, detail)
                },
            )?;
            playlist_grants.to_vec()
        }
        Some(profile) => flatpak_save_access(
            profile,
            &request.core_stem,
            &request.expected_platform_id,
            content_path,
        )
        .map_err(|detail| preflight_error(LaunchPreflightErrorKind::CandidateNotReady, detail))?,
        None => Vec::new(),
    };

    // --- 7: rebuild the plan, find the exact requested candidate ---
    let content_ref = LaunchContentRef {
        kind: None,
        container: Some(LaunchContainerKind::PlainFile),
        resolved_path: Some(content_path.clone()),
        requires_mount: false,
        provenance: "launch execution preflight: revalidated direct regular file".to_string(),
    };
    let mut plan = build_launch_plan(&identity_status, &content_ref, &[], &fresh_environment, &[]);
    if request.expected_platform_id != "Saturn" && request.saturn_core_selection.is_some() {
        return Err(preflight_error(
            LaunchPreflightErrorKind::IdentityMismatch,
            "Saturn core authority does not match this platform.",
        ));
    }
    super::saturn_core_selection::apply(
        &mut plan,
        &fresh_environment,
        Ok(request.saturn_core_selection.as_ref()),
    );
    // A chosen Saturn core that is no longer there is refused with its own
    // reason (for a Flatpak: which core, and how to install it there), not as
    // a missing candidate. Nothing else is ever started instead.
    if request.expected_platform_id == "Saturn"
        && let Some(selected) = &request.saturn_core_selection
    {
        selected
            .validate(&fresh_environment)
            .map_err(|detail| preflight_error(LaunchPreflightErrorKind::CoreUnsafe, detail))?;
    }
    // The user's explicit choice is re-applied to the fresh plan. It can only
    // make the one candidate it names usable; a choice naming anything else
    // leaves the requested candidate tied or held, and it is refused below.
    if let Some(option_id) = &request.launch_choice {
        if *option_id
            != super::launch_choice::retroarch_option_id(request.profile, &request.core_stem)
        {
            return Err(preflight_error(
                LaunchPreflightErrorKind::IdentityMismatch,
                "The chosen emulator does not match the requested launch option.",
            ));
        }
        let once = super::launch_choice::LaunchOnceChoice {
            platform_id: request.expected_platform_id.clone(),
            game_key: request.expected_game_key.clone(),
            option_id: option_id.clone(),
        };
        super::launch_choice::apply(
            &mut plan,
            super::launch_choice::LaunchChoiceInputs {
                once: Some(&once),
                preferences: Ok(&[]),
            },
        );
    }
    let candidate = plan
        .candidates
        .iter()
        .find(|candidate| match &candidate.target {
            LaunchTarget::RetroArchCore {
                profile,
                core_stem,
                platform_id,
            } => {
                *profile == request.profile
                    && *core_stem == request.core_stem
                    && *platform_id == request.expected_platform_id
            }
            LaunchTarget::Standalone { .. } => false,
        })
        .ok_or_else(|| {
            preflight_error(
                LaunchPreflightErrorKind::RequestedCandidateNotFound,
                "no candidate in the freshly rebuilt plan matches the requested profile/core/\
                 platform",
            )
        })?;

    // --- 8: strict readiness + content-shape gate ---
    if !candidate.retroarch_play_eligible() {
        return Err(preflight_error(
            LaunchPreflightErrorKind::CandidateNotReady,
            format!(
                "requested candidate is not eligible to play (readiness {:?}; it is blocked or carries a warning other than unverified firmware)",
                candidate.readiness
            ),
        ));
    }
    if candidate.content.container != Some(LaunchContainerKind::PlainFile)
        || candidate.content.requires_mount
        || !candidate.content.has_runnable_path()
    {
        return Err(preflight_error(
            LaunchPreflightErrorKind::CandidateContentUnsupported,
            "candidate content is not a direct, non-mounted plain file",
        ));
    }

    // An Amiga IPF floppy only boots with the CAPS/SPS plugin (`capsimg.so`)
    // in RetroArch's system folder; without it PUAE shows an empty drive.
    if super::amiga_caps_plugin::needs_caps_plugin(&request.expected_platform_id, content_path) {
        let system_directory = fresh_environment
            .profiles
            .iter()
            .find(|profile| {
                profile.profile_kind == request.profile.profile_kind
                    && profile.scope == request.profile.scope
            })
            .and_then(|profile| {
                profile.paths.iter().find(|p| {
                    p.purpose == crate::emulator_environment::retroarch::PathPurpose::System
                })
            })
            .and_then(|finding| finding.resolved_path.as_ref())
            .filter(|path| !path.lossy)
            .map(|path| PathBuf::from(&path.display));
        super::amiga_caps_plugin::require_caps_plugin(system_directory.as_deref()).map_err(
            |detail| preflight_error(LaunchPreflightErrorKind::CandidateNotReady, detail),
        )?;
    }

    // --- 9: rebuild the command plan ---
    // The grants are empty except for a Flatpak RetroArch that keeps saves
    // beside the game or is handed a multi-disc playlist; native and
    // AppImage commands ignore them.
    let command_plan = build_retroarch_command_plan_with_grants(
        &identity_status,
        candidate,
        &fresh_environment,
        &flatpak_grants,
    );
    if let Some(ambiguous) = command_plan.blockers.iter().find(|blocker| {
        blocker.kind == crate::launch::readiness::LaunchBlockerKind::AmbiguousRetroArchExecutable
    }) {
        return Err(preflight_error(
            LaunchPreflightErrorKind::ExecutableAmbiguous,
            ambiguous.detail.clone(),
        ));
    }
    if !command_plan.blockers.is_empty() {
        return Err(preflight_error(
            LaunchPreflightErrorKind::CommandBlocked,
            if request.profile.profile_kind == ProfileKind::Flatpak {
                // The reason is the whole point of a Flatpak refusal (what
                // cannot be shown to the sandbox, or what is not installed).
                command_plan
                    .blockers
                    .iter()
                    .map(|blocker| blocker.detail.as_str())
                    .collect::<Vec<_>>()
                    .join("; ")
            } else {
                format!(
                    "command plan reported {} blocker(s)",
                    command_plan.blockers.len()
                )
            },
        ));
    }
    let mut command = command_plan.command.ok_or_else(|| {
        preflight_error(
            LaunchPreflightErrorKind::CommandMissing,
            "command plan reported no blockers but also no command",
        )
    })?;
    if super::amiga_caps_plugin::needs_caps_plugin(&request.expected_platform_id, content_path) {
        super::amiga_caps_plugin::require_caps_core(&command.selection.core_stem).map_err(
            |detail| preflight_error(LaunchPreflightErrorKind::CandidateNotReady, detail),
        )?;
    }

    if request.expected_platform_id == "Saturn" {
        let selected = request.saturn_core_selection.as_ref().ok_or_else(|| {
            preflight_error(
                LaunchPreflightErrorKind::CandidateNotReady,
                "Select a Saturn core first.",
            )
        })?;
        selected
            .validate(&fresh_environment)
            .map_err(|detail| preflight_error(LaunchPreflightErrorKind::CoreUnsafe, detail))?;
        if !selected.matches_command(&command) {
            return Err(preflight_error(
                LaunchPreflightErrorKind::CoreUnsafe,
                "The Saturn command differs from the selected core or installation.",
            ));
        }
        command.saturn_core_selection = Some(selected.clone());
    }
    // --- 10: recheck immediately before spawn ---
    if request.profile.profile_kind == ProfileKind::AppImage
        && request.expected_appimage_executable.as_deref() != Some(command.executable.as_path())
    {
        return Err(preflight_error(
            LaunchPreflightErrorKind::AppImageVerificationStale,
            "fresh RetroArch command planning selected a different AppImage executable",
        ));
    }
    if request
        .expected_executable_binding
        .as_ref()
        .is_some_and(|expected| !expected.matches(&command.executable))
    {
        return Err(preflight_error(
            LaunchPreflightErrorKind::ExecutableSelectionStale,
            "The RetroArch installation changed; recheck the game and choose the installation in Emulator Setup.",
        ));
    }
    recheck_selected_executable(&command.executable, request.profile.profile_kind)?;
    recheck_core_library(&command.selection.core_library)?;
    super::nkit_readiness::check_raw_nkit_launch(
        &command.selection.platform_id,
        &command.selection.content_path,
    )
    .map_err(|detail| {
        preflight_error(
            LaunchPreflightErrorKind::CandidateContentUnsupported,
            detail,
        )
    })?;
    let current_identity = inspect_and_capture_content_identity(&command.selection.content_path)?;
    if current_identity != content_identity {
        return Err(preflight_error(
            LaunchPreflightErrorKind::ContentChangedBeforeSpawn,
            "content file changed during preflight",
        ));
    }

    command.snapshot_evidence = snapshot_evidence;
    command.unverified_game_key = unverified_media.then(|| request.expected_game_key.clone());
    Ok(command)
}

fn revalidate_appimage_profile(
    environment: &RetroArchEnvironmentReport,
    requested_profile: ProfileRef,
    expected_executable: Option<&Path>,
) -> Result<(), LaunchPreflightError> {
    let expected_executable = expected_executable.ok_or_else(|| {
        preflight_error(
            LaunchPreflightErrorKind::AppImageVerificationStale,
            "AppImage launch request has no exact executable binding",
        )
    })?;
    let profiles: Vec<_> = environment
        .profiles
        .iter()
        .filter(|profile| {
            profile.profile_kind == requested_profile.profile_kind
                && profile.scope == requested_profile.scope
        })
        .collect();
    let [profile] = profiles.as_slice() else {
        return Err(preflight_error(
            LaunchPreflightErrorKind::AppImageMissing,
            "the selected RetroArch AppImage profile is no longer discovered",
        ));
    };
    let matching: Vec<_> = profile
        .app_images
        .iter()
        .filter(|candidate| {
            !candidate.path.lossy && Path::new(&candidate.path.display) == expected_executable
        })
        .collect();
    let [candidate] = matching.as_slice() else {
        return Err(preflight_error(
            LaunchPreflightErrorKind::AppImageMissing,
            "the selected RetroArch AppImage is no longer present at its verified path",
        ));
    };
    if candidate.confidence != AppImageIdentificationConfidence::Exact {
        return Err(preflight_error(
            LaunchPreflightErrorKind::AppImageVerificationStale,
            "the selected RetroArch AppImage no longer has exact identity evidence",
        ));
    }
    match candidate.executable {
        Some(ExecutableState::Executable) => Ok(()),
        Some(ExecutableState::NotExecutable) => Err(preflight_error(
            LaunchPreflightErrorKind::AppImageNotExecutable,
            "the selected RetroArch AppImage is not executable; restore its execute permission and try again",
        )),
        None => Err(preflight_error(
            LaunchPreflightErrorKind::AppImageUnsafe,
            "the selected RetroArch AppImage is no longer a regular, non-symlink file",
        )),
    }
}

fn inspect_and_capture_content_identity(
    path: &Path,
) -> Result<LaunchContentIdentity, LaunchPreflightError> {
    let metadata = fs::symlink_metadata(path).map_err(|io_error| {
        preflight_error(
            LaunchPreflightErrorKind::ContentNotFound,
            format!("{}: {io_error}", path.display()),
        )
    })?;
    if metadata.file_type().is_symlink() || crate::scan_links::runs_through_link(path) {
        // A library link (the file, or a followed folder above it): the game
        // is read through it (never written), and
        // the identity bound is the opened target's, so the re-check before
        // spawn compares the game's bytes, not the link. The emulator is
        // still given the link path, so saves are named after it.
        if crate::archive_kind(path).is_some_and(|kind| kind.is_mount_input()) {
            return Err(preflight_error(
                LaunchPreflightErrorKind::ContentRequiresMount,
                "content path is an outer archive/mount-input path, not direct content",
            ));
        }
        let binding = crate::scan_links::linked_game_binding(path).map_err(|detail| {
            preflight_error(LaunchPreflightErrorKind::ContentIsSymlink, detail)
        })?;
        return Ok(binding.captured_identity());
    }
    if !metadata.is_file() {
        return Err(preflight_error(
            LaunchPreflightErrorKind::ContentNotRegularFile,
            "content path is not a regular file",
        ));
    }
    if crate::archive_kind(path).is_some_and(|kind| kind.is_mount_input()) {
        return Err(preflight_error(
            LaunchPreflightErrorKind::ContentRequiresMount,
            "content path is an outer archive/mount-input path, not direct content",
        ));
    }
    Ok(LaunchContentIdentity::capture(&metadata))
}

fn fresh_identity_status(
    content_path: &Path,
    request: &RetroArchLaunchRequest,
) -> Result<CanonicalIdentityStatus, LaunchPreflightError> {
    // `inspect_catalogued_game_identity`, not the plain `inspect_game_identity` -
    // this request only ever exists because the game was already
    // catalogued/identified earlier (that identification is exactly what
    // `expected_platform_id`/`expected_game_key` came from); re-inspecting
    // with `trusted_platform = true` is the same "explicit opt-in at the
    // catalogue boundary" its own doc comment requires, not a filename
    // guess - the platform hint here is the caller's already-approved
    // identity, never derived from this path's name or extension.
    // The general identity inspector does not parse Nintendo DS, so a DS
    // game would always come back Unknown here although it was verified.
    // Its verified key is the cartridge game code, re-read from the file.
    let identity_status = if request.expected_platform_id == "Nintendo DS" {
        match nds_cartridge_key(content_path) {
            Some(game_key) => CanonicalIdentityStatus::Resolved(ResolvedIdentity {
                platform_id: "Nintendo DS".into(),
                game_key,
            }),
            None => CanonicalIdentityStatus::Unknown,
        }
    } else {
        let report = crate::game_identity::inspect_library_game_identity(
            content_path,
            Some(&request.expected_platform_id),
        );
        canonical_identity_from_game_report(&report).0
    };
    match &identity_status {
        CanonicalIdentityStatus::Resolved(resolved) => {
            if resolved.platform_id != request.expected_platform_id
                || resolved.game_key != request.expected_game_key
            {
                return Err(preflight_error(
                    LaunchPreflightErrorKind::IdentityMismatch,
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
                LaunchPreflightErrorKind::IdentityUnresolved,
                format!("fresh identity re-inspection produced {identity_status:?}"),
            ));
        }
    }
    Ok(identity_status)
}

/// The `NTR-XXXX` key of a Nintendo DS cartridge read from the header of
/// `path`; `None` when the file has no valid game code.
fn nds_cartridge_key(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut header = [0_u8; 0x200];
    fs::File::open(path).ok()?.read_exact(&mut header).ok()?;
    let code = &header[0x0c..0x10];
    code.iter()
        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        .then(|| format!("NTR-{}", String::from_utf8_lossy(code)))
}

fn recheck_executable(path: &Path) -> Result<(), LaunchPreflightError> {
    let metadata = fs::symlink_metadata(path).map_err(|io_error| {
        preflight_error(
            LaunchPreflightErrorKind::ExecutableMissing,
            format!("{}: {io_error}", path.display()),
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(preflight_error(
            LaunchPreflightErrorKind::ExecutableUnsafe,
            "executable is a symlink or not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(preflight_error(
                LaunchPreflightErrorKind::ExecutableNotExecutable,
                "executable has no execute bit set",
            ));
        }
    }
    Ok(())
}

fn recheck_selected_executable(
    path: &Path,
    profile_kind: ProfileKind,
) -> Result<(), LaunchPreflightError> {
    recheck_executable(path).map_err(|error| {
        if profile_kind != ProfileKind::AppImage {
            return error;
        }
        match error.kind {
            LaunchPreflightErrorKind::ExecutableMissing => preflight_error(
                LaunchPreflightErrorKind::AppImageMissing,
                format!("verified RetroArch AppImage is no longer present: {}", error.detail),
            ),
            LaunchPreflightErrorKind::ExecutableUnsafe => preflight_error(
                LaunchPreflightErrorKind::AppImageUnsafe,
                format!("verified RetroArch AppImage is unsafe: {}", error.detail),
            ),
            LaunchPreflightErrorKind::ExecutableNotExecutable => preflight_error(
                LaunchPreflightErrorKind::AppImageNotExecutable,
                format!(
                    "verified RetroArch AppImage is no longer executable; restore its execute permission and try again: {}",
                    error.detail
                ),
            ),
            _ => error,
        }
    })?;
    use crate::emulator_environment::retroarch::installation_selection::{
        InstallationExecutable, classify_installation_executable,
    };
    if classify_installation_executable(&crate::emulator_environment::HostReadOnlyFilesystem, path)
        != InstallationExecutable::Native
    {
        return Err(preflight_error(
            LaunchPreflightErrorKind::ExecutableSelectionStale,
            if profile_kind == ProfileKind::Flatpak {
                // For a Flatpak profile `path` is the `flatpak` program.
                "The `flatpak` program is now a script or cannot be verified, so the Flatpak RetroArch was not started; check the Flatpak installation."
            } else {
                "The chosen RetroArch program is now a launcher script or cannot be verified; choose a supported installation in Emulator Setup."
            },
        ));
    }
    Ok(())
}

fn recheck_core_library(path: &Path) -> Result<(), LaunchPreflightError> {
    let metadata = fs::symlink_metadata(path).map_err(|io_error| {
        preflight_error(
            LaunchPreflightErrorKind::CoreMissing,
            format!("{}: {io_error}", path.display()),
        )
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(preflight_error(
            LaunchPreflightErrorKind::CoreUnsafe,
            "core library is a symlink or not a regular file",
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Spawn
// ---------------------------------------------------------------------------

/// The exact facts about a launched process a future GUI needs to render
/// state with, captured once at spawn time - never re-derived from the
/// live process afterward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchCommandFacts {
    pub executable: PathBuf,
    pub arguments: Vec<OsString>,
    pub working_directory: Option<PathBuf>,
    pub profile: ProfileRef,
    pub core_stem: String,
    pub platform_id: String,
    pub content_path: PathBuf,
}

fn command_facts(command: &RetroArchCommand) -> LaunchCommandFacts {
    LaunchCommandFacts {
        executable: command.executable.clone(),
        arguments: command.arguments.clone(),
        working_directory: command.working_directory.clone(),
        profile: command.selection.profile,
        core_stem: command.selection.core_stem.clone(),
        platform_id: command.selection.platform_id.clone(),
        content_path: command.selection.content_path.clone(),
    }
}

/// What the background reaper thread reports once the process has exited.
/// Re-exports [`process_spawn::ProcessExitReport`] under this module's
/// existing name.
pub use crate::launch::process_spawn::ProcessExitReport as LaunchExitReport;

/// A spawned, still-owned RetroArch process. Never automatically killed,
/// timed out, or relaunched by this module; only an explicit
/// [`Self::request_graceful_stop`] sends it a signal - RetroArch is a long-running,
/// user-facing program the caller (a future GUI) owns for as long as the
/// user wants it running. [`Self::poll`] is the narrow, non-blocking way to
/// notice it has exited, backed by a background thread (see
/// [`process_spawn::spawn_watched_process`]) that only ever drains stderr
/// and waits - it never sends a signal.
pub struct LaunchedRetroArchProcess {
    pub pid: u32,
    pub command_facts: LaunchCommandFacts,
    /// Play with cheats only: whether this session is observed so its saves
    /// are recorded as made with cheats, is not tracked because tracking
    /// does not exist for this system yet, or failed (the last two are
    /// shown; the game still runs). `None` for plain Play.
    pub cheat_tracking: Option<crate::sram_provenance::CheatTracking>,
    watched: WatchedProcess,
    /// The launched file as it was when the launch started. `None` refuses Stop.
    launched_file: Option<process_spawn::ExecutableFile>,
    /// A zipped cartridge's private extracted copy; removed when the process
    /// has exited or this value is dropped.
    staged_cartridge: Option<crate::zip_cartridge_stage::StagedCartridge>,
    /// A linked disc's launch layout (links to its real tracks); retired when
    /// the process has exited.
    linked_media: Option<super::linked_media::StagedLinkedMedia>,
    /// While the game may use its kept disk, nothing moves it.
    kept_disk_turn: Option<super::kept_disk_turns::Turn>,
}

impl Drop for LaunchedRetroArchProcess {
    fn drop(&mut self) {
        // The emulator may still be reading a linked disc's layout: keep the
        // layout and its lock (so nothing retires it underneath the game);
        // it is retired from its own record once no launch holds it.
        if self.watched.is_running()
            && let Some(layout) = self.linked_media.take()
        {
            std::mem::forget(layout);
        }
        // Never delete a zipped cartridge's copy while the emulator may still
        // be reading it: keep the directory instead.
        if self.watched.is_running()
            && let Some(staged) = self.staged_cartridge.take()
        {
            staged.keep();
        }
    }
}

impl LaunchedRetroArchProcess {
    /// The short command connection asked for at spawn, once.
    pub(crate) fn take_command_channel(&mut self) -> Option<super::process_spawn::CommandChannel> {
        self.watched.take_command_channel()
    }

    /// How the process ended, when it has: read only, no polling.
    pub fn exit_report(&self) -> Option<&LaunchExitReport> {
        self.watched.exit_report()
    }

    /// Non-blocking: returns the exit report once the background reaper
    /// thread has observed the process exit, `None` while it is still
    /// running. Safe to call every GUI frame.
    pub fn poll(&mut self) -> Option<&LaunchExitReport> {
        if self.watched.poll().is_some() {
            self.staged_cartridge = None;
            self.kept_disk_turn = None;
            if let Some(layout) = self.linked_media.take() {
                // Removes only the links EmuWiz made; anything else in the
                // folder (a save the core wrote there) stays.
                super::linked_media::retire_linked_media_in_background(layout);
            }
        }
        self.watched.poll()
    }

    pub fn is_running(&self) -> bool {
        self.watched.is_running()
    }

    /// Let go of what RetroArch printed, keeping how it ended: see
    /// [`WatchedProcess::discard_captured_output`].
    pub fn discard_captured_output(&mut self) {
        self.watched.discard_captured_output();
    }

    /// Whether a stop request would reach RetroArch itself. Only a native
    /// profile whose owned child is executing the file it launched qualifies:
    /// an AppImage or other launcher may exit while the emulator keeps
    /// running, or take the emulator down before it writes saves.
    pub fn stop_target(&self) -> process_spawn::OwnedExecutable {
        let Some(file) = self.launched_file else {
            return process_spawn::OwnedExecutable::Unavailable;
        };
        match self.watched.owned_executable(file) {
            process_spawn::OwnedExecutable::Matches
                if self.command_facts.profile.profile_kind != ProfileKind::Native =>
            {
                process_spawn::OwnedExecutable::Differs
            }
            target => target,
        }
    }

    /// Requests one graceful stop of this launch's own child; see
    /// [`WatchedProcess::request_graceful_stop`]. Never a PID lookup, a
    /// second signal or an escalation, and refused for any [`Self::stop_target`]
    /// other than RetroArch itself.
    pub fn request_graceful_stop(
        &mut self,
        scope: process_spawn::GracefulStopScope,
        grace_period: std::time::Duration,
    ) -> process_spawn::GracefulStopOutcome {
        use process_spawn::{GracefulStopOutcome, GracefulStopRefusal, OwnedExecutable};
        match self.stop_target() {
            OwnedExecutable::Matches | OwnedExecutable::Exited => {
                self.watched.request_graceful_stop(scope, grace_period)
            }
            OwnedExecutable::Differs | OwnedExecutable::Unavailable => {
                GracefulStopOutcome::Refused(GracefulStopRefusal::TargetNotEmulator)
            }
        }
    }

    /// The player's confirmed follow-up when RetroArch did not close after
    /// [`Self::request_graceful_stop`]: one more SIGTERM to the same child,
    /// which RetroArch takes as "exit now" while it is already closing. Its
    /// own shutdown can stall after a save state it could not write
    /// (RetroArch 1.21.0 and 1.22.2, issue #528); it then writes nothing
    /// more, including the in-game save. Same target check as the first
    /// request; see [`WatchedProcess::request_second_stop`].
    pub fn request_second_stop(
        &mut self,
        grace_period: std::time::Duration,
    ) -> process_spawn::GracefulStopOutcome {
        use process_spawn::{GracefulStopOutcome, GracefulStopRefusal, OwnedExecutable};
        match self.stop_target() {
            OwnedExecutable::Matches | OwnedExecutable::Exited => {
                self.watched.request_second_stop(grace_period)
            }
            OwnedExecutable::Differs | OwnedExecutable::Unavailable => {
                GracefulStopOutcome::Refused(GracefulStopRefusal::TargetNotEmulator)
            }
        }
    }
}

/// Spawns exactly the process `command` describes - never a shell, never
/// one concatenated command string. `command` must already have passed
/// [`preflight_retroarch_launch`]; this function performs no further
/// validation of its own beyond what [`std::process::Command`] itself
/// requires to spawn.
///
/// - `Command::new(&command.executable)` + `.args(&command.arguments)` -
///   every argument (including the content path) is passed as its own
///   `OsString`, so spaces, quotes, and shell metacharacters in a path are
///   inert data, never re-parsed as syntax.
/// - `stdin` is `Stdio::null()`, unless a Play with cheats launch asked
///   for its short command connection ([`spawn_retroarch_attested`] with
///   `command_channel`: Game Boy work RAM bank 1 cheats, turned on after a
///   memory-map check and then closed; see
///   [`super::process_spawn::OutputCapture::CommandChannel`]).
/// - `stdout` and `stderr`: RetroArch is asked for detailed logging and
///   both go through one pipe into a bounded capture (the first
///   [`LAUNCH_STDERR_CAPTURE_LIMIT`] bytes and the last
///   [`process_spawn::DIAGNOSTIC_TAIL_CAPTURE_LIMIT`]); see
///   [`super::retroarch_launch_diagnostics`]. With the quiet switch, or when
///   RetroArch's arguments cannot be located, `stdout` is `Stdio::null()`
///   and only the start of `stderr` is kept. Either way the output is
///   drained on a background thread and is purely a diagnostic aid if the
///   launch fails or crashes; neither stream is inherited, which would tie
///   this process's terminal to RetroArch's for no benefit.
/// - Display/XDG/RetroArch settings are inherited. A supported native SRAM
///   observer adds only private per-child loader/IPC variables; the parent
///   environment and emulator configuration are unchanged. Native sessions
///   must retain save-session coordination before child creation.
/// - The working directory is exactly `command.working_directory` (`None`
///   today, per the command planner - inherited from this process, not set
///   to some new directory).
/// - No timeout, no automatic kill: see [`LaunchedRetroArchProcess`]'s own
///   doc comment.
pub fn spawn_retroarch(
    command: RetroArchCommand,
) -> Result<LaunchedRetroArchProcess, LaunchSpawnError> {
    spawn_retroarch_guarded(command, || Ok(()))
}

/// Bind the selected backend objects across snapshot/DAT resolution. Ordinary
/// non-snapshot launch behavior remains unchanged.
#[derive(PartialEq, Eq)]
struct SnapshotBackendStamp {
    identity: process_spawn::CapturedFileIdentity,
    changed: (i64, i64),
    mode: u32,
    links: u64,
}
impl SnapshotBackendStamp {
    fn capture(path: &Path) -> Result<Self, LaunchSpawnError> {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(path).map_err(LaunchSpawnError::Spawn)?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(LaunchSpawnError::Spawn(std::io::Error::other(
                "Unsafe snapshot backend object.",
            )));
        }
        Ok(Self {
            identity: process_spawn::CapturedFileIdentity::capture(&metadata),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
            mode: metadata.mode(),
            links: metadata.nlink(),
        })
    }
}

pub(crate) fn spawn_retroarch_guarded(
    command: RetroArchCommand,
    final_sources: impl FnOnce() -> Result<(), String>,
) -> Result<LaunchedRetroArchProcess, LaunchSpawnError> {
    spawn_retroarch_inner(command, None, false, final_sources)
}

/// [`spawn_retroarch_guarded`] for a Play with cheats launch: its attestation
/// lets the save observer witness the run (the attested settings are checked,
/// not trusted), so its saves are recorded as this game's, made with cheats.
/// Plain Play never calls this. Its caller is the Play with cheats runtime
/// (EXCALIBUR #626), which lands after this PR.
/// `command_channel`: also open the short command connection
/// ([`LaunchedRetroArchProcess::take_command_channel`]); every check below
/// and the save observer apply unchanged.
pub(crate) fn spawn_retroarch_attested(
    command: RetroArchCommand,
    attestation: &crate::sram_provenance::CheatRunAttestation,
    command_channel: bool,
    final_sources: impl FnOnce() -> Result<(), String>,
) -> Result<LaunchedRetroArchProcess, LaunchSpawnError> {
    spawn_retroarch_inner(command, Some(attestation), command_channel, final_sources)
}

fn spawn_retroarch_inner(
    command: RetroArchCommand,
    attestation: Option<&crate::sram_provenance::CheatRunAttestation>,
    command_channel: bool,
    final_sources: impl FnOnce() -> Result<(), String>,
) -> Result<LaunchedRetroArchProcess, LaunchSpawnError> {
    if command.selection.platform_id == "Saturn" {
        let selected = command.saturn_core_selection.as_ref().ok_or_else(|| {
            LaunchSpawnError::Spawn(std::io::Error::other(
                "Missing explicit Saturn core authority.",
            ))
        })?;
        if !selected.matches_command(&command) {
            return Err(LaunchSpawnError::Spawn(std::io::Error::other(
                "Saturn core authority changed.",
            )));
        }
        selected
            .revalidate_files()
            .map_err(|e| LaunchSpawnError::Spawn(std::io::Error::other(e)))?;
    }
    // The same prepared-copy check as preflight, repeated at the last moment.
    if let Some(detail) =
        crate::recovery::prepared_media::launch_refusal(&command.selection.content_path)
    {
        return Err(LaunchSpawnError::Spawn(std::io::Error::other(detail)));
    }
    // Starting now: the ZIP the copy came from must still be that disc.
    if let Some(detail) =
        crate::recovery::prepared_media::source_refusal(&command.selection.content_path)
    {
        return Err(LaunchSpawnError::Spawn(std::io::Error::other(detail)));
    }
    let mut backend_stamps = None;
    let current_snapshot = if let Some(expected_key) = &command.unverified_game_key {
        // An unverified launch must still be the same accepted file now (the
        // content-bound key it was checked with), and never carries snapshot
        // evidence.
        if command.snapshot_evidence.is_some()
            || super::unverified_media::platform_media_identity_fresh(
                &command.selection.content_path,
                &command.selection.platform_id,
            )
            .is_none_or(|identity| &identity.game_key != expected_key)
            || matches!(
                super::unverified_media::media_system_evidence(
                    &command.selection.content_path,
                    &command.selection.platform_id,
                ),
                super::unverified_media::MediaSystemEvidence::Contradicts(_)
            )
        {
            return Err(LaunchSpawnError::Spawn(std::io::Error::other(
                "The game file changed since it was checked; recheck this game.",
            )));
        }
        // Owner-approved unverified tape launch: no DAT snapshot exists, and
        // the tape was just re-validated from the file itself.
        None
    } else if command.selection.platform_id == "ZX Spectrum" {
        let evidence = command
            .snapshot_evidence
            .as_ref()
            .filter(|e| e.path() == command.selection.content_path)
            .ok_or_else(|| {
                LaunchSpawnError::Spawn(std::io::Error::other(
                    "Missing bound snapshot launch evidence.",
                ))
            })?;
        backend_stamps = Some((
            SnapshotBackendStamp::capture(&command.executable)?,
            SnapshotBackendStamp::capture(&command.selection.core_library)?,
        ));
        Some(
            evidence
                .revalidate()
                .map_err(|e| LaunchSpawnError::Spawn(std::io::Error::other(e)))?,
        )
    } else if command.snapshot_evidence.is_some() {
        return Err(LaunchSpawnError::Spawn(std::io::Error::other(
            "Snapshot evidence does not match launch platform.",
        )));
    } else {
        None
    };
    let facts = command_facts(&command);
    let mut prepared = command.command_spec();
    let flatpak = command.selection.profile.profile_kind == ProfileKind::Flatpak;
    let observation = crate::sram_provenance::prepare_attested(&command, attestation)
        .map_err(LaunchSpawnError::Spawn)?;
    final_sources().map_err(|e| LaunchSpawnError::Spawn(std::io::Error::other(e)))?;
    // An Amiga hard-disk image is mounted read-write by the emulator, so it is
    // started from EmuWiz's private working copy, never the library file. Made
    // here, after every check, so a preview or refused launch writes nothing.
    super::amiga_hdf_working_copy::redirect_for_launch(
        &command.selection.platform_id,
        &command.selection.content_path,
        &mut prepared.arguments,
    )
    .map_err(|detail| {
        LaunchSpawnError::Spawn(std::io::Error::other(format!(
            "The Amiga hard-disk game could not be prepared: {detail}"
        )))
    })?;
    // Taken before the game is pointed at its kept disk and held until it has
    // ended: a Reset that has begun is not started into, and none begins.
    let kept_disk_turn = if super::game_working_copy::applies(
        &command.selection.platform_id,
        &command.selection.content_path,
    ) {
        let taken = super::game_working_copy::root()
            .and_then(|root| super::kept_disk_turns::Turn::start(&root))
            .map_err(|reason| LaunchSpawnError::Spawn(std::io::Error::other(reason)))?;
        Some(taken)
    } else {
        None
    };
    super::game_working_copy::redirect_for_launch(
        &command.selection.platform_id,
        &command.selection.content_path,
        &command.selection.profile,
        &mut prepared.arguments,
    )
    .map_err(|detail| {
        LaunchSpawnError::Spawn(std::io::Error::other(format!(
            "The private copy that keeps this game's saves could not be prepared: {detail}"
        )))
    })?;
    if let Some(selected) = &command.saturn_core_selection {
        selected
            .revalidate_files()
            .map_err(|e| LaunchSpawnError::Spawn(std::io::Error::other(e)))?;
    }
    if let Some(evidence) = current_snapshot {
        evidence
            .verify_read_guards()
            .map_err(|e| LaunchSpawnError::Spawn(std::io::Error::other(e)))?;
    }
    if let Some((frontend, core)) = backend_stamps {
        recheck_selected_executable(&command.executable, command.selection.profile.profile_kind)
            .map_err(|e| LaunchSpawnError::Spawn(std::io::Error::other(e.detail)))?;
        recheck_core_library(&command.selection.core_library)
            .map_err(|e| LaunchSpawnError::Spawn(std::io::Error::other(e.detail)))?;
        if frontend != SnapshotBackendStamp::capture(&command.executable)?
            || core != SnapshotBackendStamp::capture(&command.selection.core_library)?
        {
            return Err(LaunchSpawnError::Spawn(std::io::Error::other(
                "The selected snapshot frontend or core changed during verification; recheck the installation.",
            )));
        }
    }
    // A Flatpak RetroArch sees only what its `flatpak run` command shows it.
    // When the game was just pointed at EmuWiz's private writable copy, that
    // copy's own folders are shown read-write as well, and nothing else: any
    // other difference from the planned command is refused.
    if flatpak && prepared.arguments != command.arguments {
        prepared.arguments = flatpak_private_copy_arguments(
            &command.arguments,
            &prepared.arguments,
            &command.selection.content_path,
            super::game_working_copy::root().ok().as_deref(),
        )
        .map_err(|detail| {
            LaunchSpawnError::Spawn(std::io::Error::other(format!(
                "The Flatpak RetroArch cannot be shown this game's private copy ({detail}); nothing was started. Use a native RetroArch for this game."
            )))
        })?;
    }
    let launched_file = process_spawn::ExecutableFile::of(&command.executable).ok();
    // Asked for last, after every check above: the planned and verified
    // command is untouched, and the only difference from a quiet launch is
    // one argument. See the module for what was verified about it.
    let capture = super::retroarch_launch_diagnostics::prepare_launch(&mut prepared.arguments);
    // The command replies need standard output to themselves.
    let capture = if command_channel {
        super::process_spawn::OutputCapture::CommandChannel
    } else {
        capture
    };
    let (watched, cheat_tracking) = observation
        .spawn(&prepared, capture)
        .map_err(LaunchSpawnError::Spawn)?;
    Ok(LaunchedRetroArchProcess {
        staged_cartridge: None,
        linked_media: None,
        kept_disk_turn,
        pid: watched.pid,
        command_facts: facts,
        cheat_tracking,
        watched,
        launched_file,
    })
}

/// The folders of EmuWiz's private copy `started` that an emulator in a
/// sandbox must be shown: the copy's own folder; for a name that is a link to
/// the copy, the copy's folder too; and for a disk list, the folder of every
/// disk it names. Anything a link or a list names must be inside EmuWiz's own
/// store of private copies. Reads only; nothing is written.
fn private_copy_folders(started: &Path, store: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    fn add(folders: &mut Vec<PathBuf>, file: &Path) -> Result<(), String> {
        let folder = file
            .parent()
            .ok_or("a private copy has no containing folder")?
            .to_path_buf();
        if !folders.contains(&folder) {
            folders.push(folder);
        }
        Ok(())
    }
    let add_named = |folders: &mut Vec<PathBuf>, file: &Path| -> Result<(), String> {
        let inside = |path: &Path| store.is_some_and(|store| path.starts_with(store));
        if !file.is_absolute() || !inside(file) {
            return Err("it names a file outside EmuWiz's private copies".into());
        }
        add(folders, file)?;
        if let Ok(target) = fs::read_link(file) {
            if !target.is_absolute() || !inside(&target) {
                return Err("it links to a file outside EmuWiz's private copies".into());
            }
            add(folders, &target)?;
        }
        Ok(())
    };
    let mut folders = Vec::new();
    add(&mut folders, started)?;
    if let Ok(target) = fs::read_link(started) {
        add_named(&mut folders, &target)?;
    }
    let is_list = started
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("m3u") || extension.eq_ignore_ascii_case("vfl")
        });
    if is_list {
        use std::io::Read as _;
        let mut text = String::new();
        fs::File::open(started)
            .and_then(|file| file.take(1024 * 1024).read_to_string(&mut text))
            .map_err(|error| format!("its disk list could not be read: {error}"))?;
        for line in text.lines().map(str::trim) {
            if line.starts_with('/') {
                add_named(&mut folders, Path::new(line))?;
            }
        }
    }
    Ok(folders)
}

/// The planned `flatpak run` command for a launch whose game was just
/// pointed at a private copy: `redirected` must be `planned` with the game
/// file, and only it, replaced.
fn flatpak_private_copy_arguments(
    planned: &[std::ffi::OsString],
    redirected: &[std::ffi::OsString],
    content: &Path,
    store: Option<&Path>,
) -> Result<Vec<std::ffi::OsString>, String> {
    let changed: Vec<usize> = (0..planned.len().max(redirected.len()))
        .filter(|at| planned.get(*at) != redirected.get(*at))
        .collect();
    let [at] = changed.as_slice() else {
        return Err("more than the game file changed in the command".into());
    };
    let (Some(before), Some(started)) = (planned.get(*at), redirected.get(*at)) else {
        return Err("more than the game file changed in the command".into());
    };
    if before.as_os_str() != content.as_os_str() {
        return Err("something other than the game file changed in the command".into());
    }
    let folders = private_copy_folders(Path::new(started), store)?;
    let mut arguments =
        super::retroarch_command::flatpak_arguments_with_private_copy(planned, &folders)?;
    let last = arguments
        .iter()
        .rposition(|argument| argument.as_os_str() == content.as_os_str())
        .ok_or("the planned command does not name the game file")?;
    arguments[last] = started.clone();
    Ok(arguments)
}

// ---------------------------------------------------------------------------
// Convenience: preflight + spawn in one call
// ---------------------------------------------------------------------------

/// Composes [`preflight_retroarch_launch`] and [`spawn_retroarch`] - the
/// single call a future GUI Launch button would make. Kept as two separate
/// public functions above so preflight-only rejection scenarios can be
/// tested without ever spawning a real process.
pub fn preflight_and_launch_retroarch(
    request: &RetroArchLaunchRequest,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> Result<LaunchedRetroArchProcess, LaunchExecutionError> {
    let mut command = preflight_retroarch_launch(request, filesystem, environment)?;
    let style = add_picture_style(&mut command, request, filesystem, environment);
    let process = spawn_with_style(command, style)?;
    Ok(process)
}

/// [`spawn_retroarch`], then (when a picture style runs RetroArch on a copy
/// of the person's settings) keeps what they change during play once it exits.
pub(super) fn spawn_with_style(
    command: RetroArchCommand,
    style: Option<crate::apollo::retroarch::PendingStyleWriteback>,
) -> Result<LaunchedRetroArchProcess, LaunchSpawnError> {
    let mut style = style;
    let recorded = style.as_mut().map(|style| {
        // The RetroArch program itself; the Flatpak launcher names every
        // Flatpak app, so then the launch folder alone tells.
        let program = Some(command.executable.clone())
            .filter(|program| program.file_name().is_none_or(|name| name != "flatpak"));
        style.record(
            program.as_deref(),
            crate::cheat_finder::running_guard::LaunchMoment::now(),
        )
    });
    // No record, no copy: nothing would remember a copy that holds the
    // player's sign-in and the changes they make, so the styled start is not
    // made (the person can start once without the style).
    if recorded.is_some_and(|result| result.is_err()) {
        if let Some(style) = style.take() {
            style.discard();
        }
        return Err(LaunchSpawnError::Spawn(std::io::Error::other(
            "The picture style could not be prepared safely, so the game was not started. \
             Start it once without the style; nothing of your settings was changed.",
        )));
    }
    match spawn_retroarch(command) {
        Ok(process) => {
            if let Some(style) = style {
                style.watch(process.pid);
            }
            Ok(process)
        }
        Err(error) => {
            if let Some(style) = style {
                style.discard();
            }
            Err(error)
        }
    }
}

/// Where APOLLO keeps picture styles, and this launch's own settings file
/// and shader folder. `None` when no style was ever chosen.
struct StylePlaces {
    store: PathBuf,
    output_dir: PathBuf,
    backup_dir: PathBuf,
    config: PathBuf,
    shaders: Option<PathBuf>,
}

fn style_places(
    command: &RetroArchCommand,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> Option<StylePlaces> {
    if cfg!(test) {
        return None;
    }
    let (store, output_dir, backup_dir) = match (
        crate::apollo::default_display_presets_path(),
        crate::app_dirs::data_path("apollo"),
        crate::app_dirs::data_path("retroarch-settings-backups"),
    ) {
        (Ok(store), Ok(dir), Ok(backups)) => (store, dir, backups),
        _ => return None,
    };
    if !store.exists() {
        return None;
    }
    match super::cheat_runtime_retroarch::real_retroarch_display_folders(
        command,
        filesystem,
        environment,
    ) {
        Ok((config, shaders)) => Some(StylePlaces {
            store,
            output_dir,
            backup_dir,
            config,
            shaders,
        }),
        Err(error) => {
            log::warn!("APOLLO: picture style not applied: {error}");
            None
        }
    }
}

/// APOLLO: adds the picture style remembered for this game (else for its
/// system) to a plain Play command, after every check and only when the
/// game is really being started, so a preview or a refused launch writes
/// nothing. A launch with cheats has its own settings copy and puts the
/// style there ([`remembered_picture_style`]). Never blocks Play: anything
/// missing is logged and RetroArch then uses the person's own settings.
pub(super) fn add_picture_style(
    command: &mut RetroArchCommand,
    request: &RetroArchLaunchRequest,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> Option<crate::apollo::retroarch::PendingStyleWriteback> {
    let places = style_places(command, filesystem, environment)?;
    // A native RetroArch starts a new settings file from the packaged one;
    // Flatpak and AppImage builds have their own.
    let native = command
        .executable
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name != "flatpak" && !name.to_ascii_lowercase().contains("appimage"));
    let packaged = Path::new("/etc/retroarch.cfg");
    crate::apollo::retroarch::apply_remembered_retroarch_style_with_packaged(
        &places.store,
        &places.output_dir,
        &places.backup_dir,
        &request.expected_platform_id,
        Some(&request.expected_game_key),
        &places.config,
        places.shaders.as_deref(),
        &mut command.arguments,
        native.then_some(packaged),
    )
    .and_then(|applied| applied.writeback)
    .map(|style| {
        let game = request
            .selected_content_path
            .file_stem()
            .map_or_else(|| "this game".into(), |stem| stem.to_string_lossy());
        let style = style.for_game(&game);
        // The override files this start applies need the core's own name
        // (asked once per core file, in the isolated helper and within a
        // time limit). When it cannot be had, no override is looked at and
        // the settings are kept as before.
        match crate::cheat_finder::native_export::core_own_name(
            &command.selection.core_library,
            &super::libretro_probe::CurrentExecutableLauncher,
        ) {
            Ok(core) => style.with_start(&core, &command.selection.content_path),
            Err(why) => {
                log::warn!("APOLLO: the core's name is not known, so its overrides are not looked at: {why}");
                style
            }
        }
    })
}

/// The shader preset of the picture style [`add_picture_style`] would use,
/// for a launch that makes its own settings copy.
pub(super) fn remembered_picture_style(
    command: &RetroArchCommand,
    request: &RetroArchLaunchRequest,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> Option<PathBuf> {
    let places = style_places(command, filesystem, environment)?;
    crate::apollo::retroarch::remembered_retroarch_shader(
        &places.store,
        &request.expected_platform_id,
        Some(&request.expected_game_key),
        &places.config,
        places.shaders.as_deref(),
    )
    .map(|(_, shader)| shader)
}

/// [`preflight_retroarch_launch`] (unchanged) followed, when Preview planned
/// one, by staging the verified managed playlist and handing it to the core in
/// place of the selected disc. `None` is exactly the ordinary preflight.
///
/// This is the plain Play route, so a Flatpak profile is accepted here: the
/// returned command is `flatpak run ...` exactly as
/// [`build_retroarch_command_plan_with_grants`] planned it. With a playlist,
/// that command is also shown the playlist file and the discs' folders,
/// read-only ([`crate::launch::multidisc_launch::flatpak_playlist_grants`]).
pub fn preflight_retroarch_launch_with_playlist(
    request: &RetroArchLaunchRequest,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
    playlist: Option<(
        &[crate::media_set::MediaSet],
        &crate::launch::multidisc_launch::MultiDiscPlaylist,
    )>,
) -> Result<RetroArchCommand, LaunchPreflightError> {
    let playlist_grants = match playlist {
        Some((_, playlist)) if request.profile.profile_kind == ProfileKind::Flatpak => {
            crate::launch::multidisc_launch::flatpak_playlist_grants(playlist)
        }
        _ => Vec::new(),
    };
    let mut command = preflight_retroarch_launch_for(
        request,
        filesystem,
        environment,
        FlatpakProfiles::PlainPlay,
        &playlist_grants,
    )?;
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
        preflight_error(LaunchPreflightErrorKind::MultiDiscPlaylistRefused, detail)
    })?;
    Ok(command)
}

/// Refuses the staged-zip route unless the chosen RetroArch is a native
/// install and the settings it will use for this very start (its own, with
/// the core's, the content folder's and the game's override files over them)
/// name absolute, existing, separate save and state directories and do not
/// store them beside the content. Reads those files; never edits them. Every
/// problem found is reported together (joined with "; "), not just the first.
fn staged_launch_is_safe(
    request: &RetroArchLaunchRequest,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> Result<(), String> {
    staged_content_is_safe(
        request,
        &request.selected_content_path,
        filesystem,
        environment,
    )
}

/// [`staged_launch_is_safe`] for the file RetroArch is really given:
/// `content` is the temporary copy (or the file in the mount), whose name and
/// folder decide which override files RetroArch reads.
fn staged_content_is_safe(
    request: &RetroArchLaunchRequest,
    content: &Path,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> Result<(), String> {
    let findings =
        staged_launch_findings(request, content, filesystem, environment, &|core_file| {
            crate::cheat_finder::native_export::core_own_name(
                core_file,
                &super::libretro_probe::CurrentExecutableLauncher,
            )
        });
    if findings.is_empty() {
        Ok(())
    } else {
        Err(findings.join("; "))
    }
}

/// Every reason the staged-zip route is unsafe for this request; empty means
/// safe. Problems that leave nothing else to inspect (an AppImage, settings
/// not found or unreadable) are reported alone. `own_name` asks a core file
/// for its library name, which RetroArch names the override folder after; it
/// is asked only when the answer matters.
fn staged_launch_findings(
    request: &RetroArchLaunchRequest,
    content: &Path,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
    own_name: &dyn Fn(&Path) -> Result<String, String>,
) -> Vec<String> {
    // Not discovered at all for an AppImage, which is refused as it is.
    let report = if request.profile.profile_kind == ProfileKind::AppImage {
        None
    } else {
        match discover_retroarch_environment(filesystem, environment) {
            Ok(report) => Some(report),
            Err(error) => return vec![format!("RetroArch could not be inspected: {error}")],
        }
    };
    let check = zipped_cartridge_save_findings(report.as_ref(), &request.profile, environment);
    let without = check.findings(&[]);
    let folder = folder_name(&request.selected_content_path);
    // What each core folder's files make of this game's saves. Which of them
    // applies depends on the core's own name, asked only when that matters.
    let by_core: Vec<(&str, Vec<String>)> = check
        .overrides
        .iter()
        .map(|(core, _)| (core.as_str(), check.for_start(core, content, folder)))
        .collect();
    if by_core.iter().all(|(_, findings)| *findings == without) {
        return without;
    }
    let core_file = report
        .iter()
        .flat_map(|report| &report.profiles)
        .filter(|profile| {
            profile.profile_kind == request.profile.profile_kind
                && profile.scope == request.profile.scope
        })
        .flat_map(|profile| &profile.cores)
        .find(|core| core.core_stem == request.core_stem && !core.full_path.lossy)
        .map(|core| PathBuf::from(&core.full_path.display));
    match core_file.map(|file| own_name(&file)) {
        Some(Ok(name)) => by_core
            .into_iter()
            .find(|(core, _)| *core == name)
            .map_or(without, |(_, findings)| findings),
        _ => without
            .into_iter()
            .chain([
                "RetroArch has separate settings (override files) for some cores that change \
                 where saves go, and EmuWiz could not find out whether they apply to this core, so \
                 saves for a game in an archive cannot be proven safe"
                    .to_string(),
            ])
            .collect(),
    }
}

/// Puts a game copied out of its archive into a folder named like the one the
/// archive is in, when RetroArch keeps settings for a folder of that name:
/// RetroArch goes by the name of the folder, so the player's settings for it
/// reach the game exactly as they reach an unpacked one.
fn with_folder_settings(
    request: &RetroArchLaunchRequest,
    staged: crate::zip_cartridge_stage::StagedCartridge,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
) -> crate::zip_cartridge_stage::StagedCartridge {
    let Some(folder) =
        folder_name(&request.selected_content_path).filter(|name| can_name_the_copys_folder(name))
    else {
        return staged;
    };
    if request.profile.profile_kind == ProfileKind::AppImage {
        return staged;
    }
    let Ok(report) = discover_retroarch_environment(filesystem, environment) else {
        return staged;
    };
    let check = zipped_cartridge_save_findings(Some(&report), &request.profile, environment);
    if check.folder_files.iter().any(|name| name == folder) {
        staged.in_folder_named(folder)
    } else {
        staged
    }
}

/// Names that mean something else to RetroArch (`#` before a file in an
/// archive) or in a Flatpak folder permission are not used; the save check
/// then says so where it matters.
fn can_name_the_copys_folder(name: &str) -> bool {
    !name.starts_with('.')
        && !name.contains(['#', ':', '\\'])
        && !name.chars().any(char::is_control)
}

/// Readiness projection of the launch-time zipped-cartridge refusal: every
/// RetroArch candidate for zipped content is blocked with exactly the
/// findings [`staged_launch_is_safe`] would refuse the launch with (computed
/// by [`zipped_cartridge_save_findings`] for the same RetroArch scan the
/// plan was built from), so readiness and Play agree. `member` is the name of
/// the game file inside the archive ([`zipped_member_name`]), which RetroArch
/// goes by; when it is not known, the archive's name stands in and the launch
/// decides. Pure: no file access, safe to call every frame. Other content is
/// untouched.
pub fn apply_zipped_cartridge_save_safety(
    plan: &mut super::planning::LaunchPlan,
    findings_by_profile: &[(ProfileRef, ZippedSaveCheck)],
    member: Option<&str>,
) {
    for candidate in &mut plan.candidates {
        if !super::is_staged_provenance(&candidate.content.provenance) {
            continue;
        }
        let LaunchTarget::RetroArchCore {
            profile, core_stem, ..
        } = &candidate.target
        else {
            continue;
        };
        // Not checked (no completed RetroArch scan for this profile): leave
        // readiness as planned; the launch itself still runs the full check.
        let Some((_, check)) = findings_by_profile.iter().find(|(p, _)| p == profile) else {
            continue;
        };
        let findings = check.for_archive(
            core_stem,
            candidate.content.resolved_path.as_deref(),
            member,
            candidate.content.provenance == super::MOUNTED_ARCHIVE_PROVENANCE,
        );
        if findings.is_empty() {
            continue;
        }
        candidate.blockers.push(super::readiness::LaunchBlocker::new(
            super::readiness::LaunchBlockerKind::RetroArchZippedSaveLocationUnsafe,
            format!(
                "This game is inside {}, and RetroArch's save setup would lose your saves: {}. {}",
                if candidate.content.provenance == super::MOUNTED_ARCHIVE_PROVENANCE {
                    "an archive, which EmuWiz opens read-only for as long as you play"
                } else {
                    "a ZIP, so EmuWiz plays a temporary copy that is deleted when you quit"
                },
                findings.join("; "),
                super::planning::RETROARCH_RECHECK_HINT
            ),
        ));
        candidate.readiness = super::readiness::LaunchReadiness::Blocked;
    }
    plan.summary = super::planning::summarize(&plan.candidates);
}

/// The settings that decide where RetroArch keeps saves and save states.
const SAVE_PLACE_KEYS: [&str; 6] = [
    "savefile_directory",
    "savestate_directory",
    "savefiles_in_content_dir",
    "savestates_in_content_dir",
    "sort_savefiles_by_content_enable",
    "sort_savestates_by_content_enable",
];

/// Where one RetroArch profile keeps the saves of a game in an archive: its
/// settings and all its override files that have a say in it, read once. The
/// questions asked of it read no file, so readiness may ask on every frame.
/// The launch reads anew and asks the same questions for the very file it
/// starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ZippedSaveCheck {
    /// Set when nothing else could be looked at.
    refused: Option<String>,
    main: super::retroarch_overrides::SettingsLayer,
    config: PathBuf,
    /// Whether discovery resolved the main file's save and state folders.
    established: [bool; 2],
    /// The home RetroArch expands a leading `~` to.
    home: Option<PathBuf>,
    legacy_settings: bool,
    /// Why the override files could not be found.
    overrides_unknown: Option<String>,
    /// Core name, and its override files by name (or why there is no list).
    overrides: Vec<(String, Result<OverrideFiles, String>)>,
    /// The names of all override files: any may be a folder's.
    folder_files: Vec<String>,
    /// Core file stem and the core name its `.info` gives.
    cores: Vec<(String, String)>,
    /// Save and state folders named by any of the files that do not exist.
    missing: Vec<PathBuf>,
}

/// Override files that have a say in where saves go, or cannot be read.
type OverrideFiles = Vec<(
    String,
    Result<super::retroarch_overrides::SettingsLayer, String>,
)>;

/// The name of the folder `file` is in, which RetroArch names a folder's
/// override file after.
fn folder_name(file: &Path) -> Option<&str> {
    file.parent()?.file_name()?.to_str()
}

/// The name of the one game file inside the ZIP `report` is about.
pub fn zipped_member_name(report: &crate::game_identity::GameIdentityReport) -> Option<&str> {
    let member = report
        .evidence
        .iter()
        .find_map(|evidence| evidence.provenance.member_path.as_deref())?;
    std::str::from_utf8(member).ok()?.rsplit('/').next()
}

/// Reads what [`ZippedSaveCheck`] holds for one RetroArch profile of an
/// already-discovered `report`. Blue calls it once per profile on its
/// RetroArch scan thread, never per frame. `report` may be `None` only for an
/// AppImage profile, which is refused without inspection. Reads the settings
/// file and override files; never writes.
pub fn zipped_cartridge_save_findings(
    report: Option<&RetroArchEnvironmentReport>,
    request_profile: &ProfileRef,
    environment: &DiscoveryEnvironment,
) -> ZippedSaveCheck {
    ZippedSaveCheck::read(report, request_profile, environment).unwrap_or_else(|finding| {
        ZippedSaveCheck {
            refused: Some(finding),
            ..Default::default()
        }
    })
}

impl ZippedSaveCheck {
    fn read(
        report: Option<&RetroArchEnvironmentReport>,
        request_profile: &ProfileRef,
        environment: &DiscoveryEnvironment,
    ) -> Result<Self, String> {
        use super::retroarch_overrides::SettingsLayer;
        use crate::emulator_environment::retroarch::{
            CoreInfoFinding, PathPurpose, ResolutionState,
        };
        use std::io::Read as _;
        // The temporary copy (or read-only mount) is removed when the started
        // program exits. A native RetroArch is that program. So is `flatpak run`
        // for this purpose: it stays until the sandbox ends, and the sandbox is
        // its own process namespace, which the kernel empties when it ends, so
        // nothing can still be reading the copy afterwards. An AppImage launcher
        // gives no such guarantee.
        if request_profile.profile_kind == ProfileKind::AppImage {
            return Err(
                "a game inside an archive can only be launched with a native RetroArch \
                 or the Flatpak RetroArch, because an AppImage launcher may exit while \
                 the game is still running"
                    .into(),
            );
        }
        let report = report.ok_or("RetroArch could not be inspected")?;
        let profile = report
            .profiles
            .iter()
            .find(|profile| {
                profile.profile_kind == request_profile.profile_kind
                    && profile.scope == request_profile.scope
            })
            .ok_or("the selected RetroArch settings could not be found")?;
        let config = PathBuf::from(&profile.config_file.path.display);
        let mut text = String::new();
        fs::File::open(&config)
            .and_then(|file| file.take(1024 * 1024).read_to_string(&mut text))
            .map_err(|error| format!("RetroArch settings could not be read: {error}"))?;
        let given_home = environment.home.as_ref().map(PathBuf::from);
        let keys: Vec<&str> = SAVE_PLACE_KEYS
            .into_iter()
            .chain(["rgui_config_directory", "auto_overrides_enable"])
            .collect();
        let mut check = Self {
            main: SettingsLayer::read(&config, &text, &keys),
            established: [PathPurpose::Saves, PathPurpose::SaveStates].map(|purpose| {
                profile.paths.iter().any(|finding| {
                    finding.purpose == purpose
                        && finding.resolution == ResolutionState::ConfiguredResolved
                        && finding
                            .resolved_path
                            .as_ref()
                            .is_some_and(|path| Path::new(&path.display).is_absolute())
                })
            }),
            home: given_home.clone().filter(|home| home.is_absolute()),
            // A legacy `~/.retroarch.cfg` beside the settings above is ambiguous
            // and refused. The packaged system-wide `/etc/retroarch.cfg` is not:
            // RetroArch only uses it as the template when it has to create a new
            // settings file, never once the user's own file (read above) exists.
            legacy_settings: given_home.is_some_and(|home| {
                let legacy = home.join(".retroarch.cfg");
                legacy != config && fs::symlink_metadata(&legacy).is_ok()
            }),
            config,
            cores: profile
                .cores
                .iter()
                .filter_map(|core| match &core.info {
                    CoreInfoFinding::Found {
                        core_name: Some(name),
                        ..
                    } => Some((core.core_stem.clone(), name.clone())),
                    _ => None,
                })
                .collect(),
            ..Default::default()
        };
        if let Err(finding) = check.read_overrides() {
            check.overrides_unknown = Some(finding);
        }
        // RetroArch ignores a configured directory that does not exist ("is not
        // a directory, ignoring") and then writes beside the content.
        let layers = check.overrides.iter().flat_map(|(_, files)| files);
        let layers = layers
            .flatten()
            .filter_map(|(_, layer)| layer.as_ref().ok());
        let folders: Vec<PathBuf> = std::iter::once(&check.main)
            .chain(layers)
            .flat_map(|layer| {
                let one = super::retroarch_overrides::EffectiveSettings(vec![layer]);
                let of = |key| check.folder(&one, key);
                [of("savefile_directory"), of("savestate_directory")]
            })
            .flatten()
            .collect();
        for folder in folders {
            if !check.missing.contains(&folder)
                && !fs::metadata(&folder).is_ok_and(|meta| meta.is_dir())
            {
                check.missing.push(folder);
            }
        }
        Ok(check)
    }

    /// Reads the override files of every core, from the folder RetroArch keeps
    /// them in. None when RetroArch is set not to load any.
    fn read_overrides(&mut self) -> Result<(), String> {
        use super::retroarch_overrides::{
            EffectiveSettings, SettingsLayer, override_files, override_root,
        };
        let main = EffectiveSettings(vec![&self.main]);
        let of = |key: &str| main.get(key).map(|(value, _)| value);
        if of("auto_overrides_enable")
            .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "false" | "0"))
        {
            return Ok(());
        }
        let configured = of("rgui_config_directory");
        let root = override_root(&self.config, configured, self.home.as_deref()).map_err(|_| {
            "RetroArch's `rgui_config_directory` could not be read, so per-game \
             override settings cannot be checked"
                .to_string()
        })?;
        let Some(root) = root else { return Ok(()) };
        let unreadable = |error: std::io::Error| {
            format!("RetroArch override settings could not be read: {error}")
        };
        let entries = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(unreadable(error)),
        };
        for entry in entries {
            let path = entry.map_err(unreadable)?.path();
            // A name that is not text is no core's: cores give theirs as text.
            let Some(core) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if path.is_file() {
                continue;
            }
            let files = override_files(&path).map(|files| {
                files
                    .into_iter()
                    .filter_map(|(name, path, text)| {
                        self.folder_files.push(name.clone());
                        let layer =
                            text.map(|text| SettingsLayer::read(&path, &text, &SAVE_PLACE_KEYS));
                        let counts = layer.as_ref().map_or(true, SettingsLayer::has_a_say);
                        counts.then_some((name, layer))
                    })
                    .collect::<OverrideFiles>()
            });
            if !files.as_ref().is_ok_and(Vec::is_empty) {
                self.overrides.push((core.to_string(), files));
            }
        }
        self.overrides.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(())
    }

    /// The findings for `archive` played with the core `core_stem`, before
    /// Play: `member` is the game file inside it, `mounted` whether it is
    /// played from a mount instead of a copy.
    fn for_archive(
        &self,
        core_stem: &str,
        archive: Option<&Path>,
        member: Option<&str>,
        mounted: bool,
    ) -> Vec<String> {
        let core = self.cores.iter().find(|(stem, _)| stem == core_stem);
        let (Some((_, core)), Some(archive)) = (core, archive) else {
            return self.findings(&[]);
        };
        let game = match member {
            Some(member) => PathBuf::from(member),
            None => PathBuf::from(archive.file_name().unwrap_or_default()),
        };
        let folder = folder_name(archive);
        // A copy is put in a folder of the same name ([`with_folder_settings`]).
        match folder.filter(|name| !mounted && can_name_the_copys_folder(name)) {
            Some(same) => self.for_start(core, &Path::new(same).join(game), folder),
            None => self.for_start(core, &game, folder),
        }
    }

    /// The override files RetroArch loads for `content` with `core`, in order.
    fn layers(
        &self,
        core: &str,
        content: &Path,
    ) -> Result<Vec<&super::retroarch_overrides::SettingsLayer>, String> {
        let Some((_, files)) = self.overrides.iter().find(|(name, _)| name == core) else {
            return Ok(Vec::new());
        };
        let files = files.as_ref().map_err(String::clone)?;
        super::retroarch_overrides::override_names(core, content)
            .iter()
            .filter_map(|name| files.iter().find(|(file, _)| file == name))
            .map(|(_, layer)| layer.as_ref().map_err(String::clone))
            .collect()
    }

    /// The settings in use with the override files `layers` over the main file.
    fn settings<'a>(
        &'a self,
        layers: &[&'a super::retroarch_overrides::SettingsLayer],
    ) -> super::retroarch_overrides::EffectiveSettings<'a> {
        let mut all = vec![&self.main];
        all.extend_from_slice(layers);
        super::retroarch_overrides::EffectiveSettings(all)
    }

    /// The findings for `content`, as RetroArch is given it, started with the
    /// core that names itself `core`.
    ///
    /// `folder` names the folder the archive itself is in. Where the game
    /// could not be put in a folder of that name (it is in a mount), an
    /// override file for that folder does not reach it. When that file would
    /// send the saves elsewhere, the unpacked game and this one would have
    /// different saves: that is a finding too.
    fn for_start(&self, core: &str, content: &Path, folder: Option<&str>) -> Vec<String> {
        let unreadable = |why: String| {
            vec![format!(
                "{why}, so where saves go for a game in an archive cannot be proven"
            )]
        };
        let layers = match self.layers(core, content) {
            Ok(layers) => layers,
            Err(why) => return unreadable(why),
        };
        let mut findings = self.findings(&layers);
        if let (Some(folder), Some(name)) = (folder, content.file_name()) {
            let own = match self.layers(core, &Path::new(folder).join(name)) {
                Ok(own) => own,
                Err(why) => return unreadable(why),
            };
            let (given, own) = (self.settings(&layers), self.settings(&own));
            if save_place(&own) != save_place(&given)
                || own.with_includes().count() != given.with_includes().count()
            {
                findings.push(format!(
                    "RetroArch's settings for the folder this game is in ({folder}.cfg for {core}) \
                     keep saves in a different place, and they do not reach a game played from \
                     this archive, so it would not use the same saves"
                ));
            }
        }
        findings
    }

    /// A save folder as RetroArch resolves it: a leading `~` (`~` or `~/...`)
    /// is the user's home directory, read with the same resolver and home the
    /// environment discovery used for this profile. Anything else that is not
    /// absolute (`~user`, `:/` aliases, relative values) is refused, as is a
    /// missing home directory.
    fn folder(
        &self,
        settings: &super::retroarch_overrides::EffectiveSettings,
        key: &str,
    ) -> Option<PathBuf> {
        let (raw, _) = settings.get(key)?;
        let resolved = match &self.home {
            Some(home) => {
                crate::emulator_environment::retroarch::resolve_configured_value(raw, home)?
            }
            None => PathBuf::from(raw),
        };
        Some(resolved).filter(|path| path.is_absolute())
    }

    /// Every reason saves of a game in an archive would be lost with these
    /// settings and `overrides` over them; empty means safe.
    fn findings(&self, overrides: &[&super::retroarch_overrides::SettingsLayer]) -> Vec<String> {
        if let Some(refused) = &self.refused {
            return vec![refused.clone()];
        }
        let settings = self.settings(overrides);
        // Named only when it is not RetroArch's own settings file.
        let place = |from: &Path| {
            if from == self.config {
                String::new()
            } else {
                format!(" (set in {})", from.display())
            }
        };
        let mut findings = Vec::new();
        for (established, key) in self
            .established
            .into_iter()
            .zip(["savefile_directory", "savestate_directory"])
        {
            // An override's own value is resolved with the folders below.
            let established = established
                || settings
                    .get(key)
                    .is_some_and(|(_, from)| from != self.config);
            if !established {
                findings.push(format!(
                    "RetroArch has no explicit absolute `{key}` set, so saves for a game \
                     inside an archive would be written to a temporary folder and lost; set it in \
                     RetroArch first"
                ));
            }
        }
        for from in settings.with_includes() {
            findings.push(format!(
                "RetroArch settings include other files that are not read, so \
                 where saves go cannot be proven{}",
                place(from)
            ));
        }
        for (key, from) in settings.contradicted() {
            if SAVE_PLACE_KEYS.contains(&key)
                || (from == self.config
                    && matches!(key, "rgui_config_directory" | "auto_overrides_enable"))
            {
                findings.push(format!(
                    "RetroArch settings set `{key}` more than once{}",
                    place(from)
                ));
            }
        }
        for key in ["savefiles_in_content_dir", "savestates_in_content_dir"] {
            if let Some((value, from)) = settings.get(key)
                && !matches!(value.to_ascii_lowercase().as_str(), "false" | "0")
            {
                findings.push(format!(
                    "RetroArch may keep saves beside the game (`{key}` is not explicitly false{}), \
                     which would lose them for a zipped cartridge",
                    place(from)
                ));
            }
        }
        // With "sort by content directory" on, RetroArch writes saves into a
        // folder named after the content's directory, which for a staged zip is a
        // fresh `emuwiz-zip-rom-*` folder every launch. Fail closed; never rewrite.
        for key in [
            "sort_savefiles_by_content_enable",
            "sort_savestates_by_content_enable",
        ] {
            if let Some((value, from)) = settings.get(key)
                && !matches!(value.to_ascii_lowercase().as_str(), "false" | "0")
            {
                findings.push(format!(
                    "RetroArch sorts saves into a folder named after the game's folder (`{key}` \
                     is not explicitly false{}), so saves for a game in an archive would land in a \
                     per-launch folder (emuwiz-zip-rom-* or emuwiz-play-mount-*) and never be \
                     found again; turn it off in \
                     RetroArch first",
                    place(from)
                ));
            }
        }
        let dir_of = |key: &str| self.folder(&settings, key);
        match (dir_of("savefile_directory"), dir_of("savestate_directory")) {
            (Some(saves), Some(states)) => {
                if saves == states {
                    findings.push(
                        "RetroArch save and state directories must be separate folders".into(),
                    );
                }
                let temp = std::env::temp_dir();
                if saves.starts_with(&temp) || states.starts_with(&temp) {
                    findings.push(
                        "RetroArch save or state directory is inside the temporary folder".into(),
                    );
                }
                // RetroArch ignores a configured directory that does not exist
                // ("is not a directory, ignoring") and then writes beside the
                // content - the staged copy, deleted at exit.
                for (key, dir) in [
                    ("savefile_directory", &saves),
                    ("savestate_directory", &states),
                ] {
                    if self.missing.contains(dir) {
                        findings.push(format!(
                            "RetroArch's `{key}` folder {}{} does not exist, so RetroArch would \
                             ignore it and saves for a game in an archive would be lost; create \
                             the folder first",
                            dir.display(),
                            settings
                                .get(key)
                                .map_or_else(String::new, |(_, from)| place(from)),
                        ));
                    }
                }
            }
            _ => findings.push(
                "RetroArch save and state directories could not be read from its settings".into(),
            ),
        }
        findings.extend(self.overrides_unknown.clone());
        if self.legacy_settings {
            findings
                .push("a legacy RetroArch settings file exists and might take precedence".into());
        }
        findings
    }
}

/// What `settings` say about where saves go, in one spelling: a switch that is
/// not set is off.
fn save_place(settings: &super::retroarch_overrides::EffectiveSettings) -> Vec<Option<String>> {
    let of = |key: &&str| {
        let value = settings.get(key).map(|(value, _)| value);
        if key.ends_with("_directory") {
            return value.map(str::to_string);
        }
        let value = value.unwrap_or("false").to_ascii_lowercase();
        Some(if value == "0" { "false".into() } else { value })
    };
    SAVE_PLACE_KEYS.iter().map(of).collect()
}

/// A launch fully checked and ready to start: the command, and, for a zipped
/// cartridge, the private extracted copy it runs (kept until the process
/// exits). Produced by [`prepare_retroarch_launch_with_playlist`].
pub struct PreparedRetroArchLaunch {
    pub command: RetroArchCommand,
    staged_cartridge: Option<crate::zip_cartridge_stage::StagedCartridge>,
    linked_media: Option<super::linked_media::StagedLinkedMedia>,
}

impl PreparedRetroArchLaunch {
    /// The layout file RetroArch would be given, for a linked disc sheet.
    pub fn linked_layout_path(&self) -> Option<&Path> {
        self.linked_media
            .as_ref()
            .map(|layout| layout.launch_path.as_path())
    }

    /// The extracted copy RetroArch would be given, for a zipped cartridge.
    pub fn staged_content_path(&self) -> Option<&Path> {
        self.staged_cartridge.as_ref().map(|staged| staged.path())
    }
}

/// [`prepare_retroarch_launch_with_playlist`] then [`spawn_retroarch`].
pub fn preflight_and_launch_retroarch_with_playlist(
    request: &RetroArchLaunchRequest,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
    playlist: Option<(
        &[crate::media_set::MediaSet],
        &crate::launch::multidisc_launch::MultiDiscPlaylist,
    )>,
) -> Result<LaunchedRetroArchProcess, LaunchExecutionError> {
    let mut prepared =
        prepare_retroarch_launch_with_playlist(request, filesystem, environment, playlist)?;
    let style = add_picture_style(&mut prepared.command, request, filesystem, environment);
    let mut process = spawn_with_style(prepared.command, style)?;
    process.staged_cartridge = prepared.staged_cartridge;
    process.linked_media = prepared.linked_media;
    Ok(process)
}

/// Every launch check, including a zipped cartridge's staging and save-safety
/// checks, without starting anything. Nothing is written except the private
/// extracted copy of a zipped cartridge, removed when the result is dropped.
pub fn prepare_retroarch_launch_with_playlist(
    request: &RetroArchLaunchRequest,
    filesystem: &dyn ReadOnlyHostFilesystem,
    environment: &DiscoveryEnvironment,
    playlist: Option<(
        &[crate::media_set::MediaSet],
        &crate::launch::multidisc_launch::MultiDiscPlaylist,
    )>,
) -> Result<PreparedRetroArchLaunch, LaunchPreflightError> {
    if playlist.is_some()
        && crate::archive_mount_stage::is_staged_request(
            &request.selected_content_path,
            &request.expected_platform_id,
        )
    {
        return Err(preflight_error(
            LaunchPreflightErrorKind::ContentRequiresMount,
            "multi-disc play is not supported for a game inside an archive",
        ));
    }
    // A zipped cartridge is extracted to a private temporary file for this
    // launch only; the normal preflight then re-verifies that file's identity
    // against `expected_game_key`. Anything else takes the unchanged route.
    // An unverified key is bound to the ZIP's bytes, not the member's: it is
    // re-derived through the handle staging extracts from, so the member
    // launched comes from the very archive that was checked.
    let unverified_zip = super::unverified_media::is_unverified_key(&request.expected_game_key);
    let accept = |file: &mut fs::File| {
        !unverified_zip
            || super::unverified_media::platform_media_key_of_open_file(
                file,
                &request.selected_content_path,
                &request.expected_platform_id,
            )
            .is_some_and(|key| key == request.expected_game_key)
    };
    // Any other archive the emulator cannot open is mounted read-only instead
    // of extracted; everything after this point is the same for both.
    let staging = if crate::archive_mount_stage::is_archive_mount_request(
        &request.selected_content_path,
        &request.expected_platform_id,
    ) {
        crate::archive_mount_stage::stage_archive_mount_for_launch(
            &request.selected_content_path,
            &request.expected_platform_id,
            accept,
        )
    } else {
        crate::zip_cartridge_stage::stage_zip_cartridge_for_launch_checked(
            &request.selected_content_path,
            &request.expected_platform_id,
            accept,
        )
    };
    // A loose Sega Pico ROM whose book pages the player chose is played from a
    // temporary copy with those pages beside it, like one out of a ZIP.
    let staging = match staging {
        Err(crate::zip_cartridge_stage::StageZipError::NotApplicable) if playlist.is_none() => {
            crate::pico_storyware::stage_loose(
                &request.selected_content_path,
                &request.expected_platform_id,
                || staged_launch_is_safe(request, filesystem, environment),
                accept,
            )
            .ok_or(crate::zip_cartridge_stage::StageZipError::NotApplicable)
        }
        other => other.map(|staged| {
            let staged = with_folder_settings(request, staged, filesystem, environment);
            crate::pico_storyware::add_to_staged(
                &request.selected_content_path,
                &request.expected_platform_id,
                staged,
            )
        }),
    };
    match staging {
        Ok(staged) => {
            // The staged copy is deleted at exit, so anything RetroArch would
            // write beside it (saves, states) would be lost. Only a native
            // install (whose child is the emulator itself) or the Flatpak one
            // (whose `flatpak run` child outlives nothing in its sandbox), so
            // the copy is removed only after a confirmed exit, with explicit
            // save and state directories, may use this route.
            staged_content_is_safe(request, staged.path(), filesystem, environment).map_err(
                |detail| {
                    preflight_error(
                        LaunchPreflightErrorKind::ContentRequiresMount,
                        format!("the game inside this archive cannot be launched: {detail}"),
                    )
                },
            )?;
            let mut staged_request = request.clone();
            staged_request.selected_content_path = staged.path().to_path_buf();
            // The ZIP's key was checked on staging's own handle (and staging
            // refused a ZIP that changed while extracting); the extracted
            // member is now held to its own key from here to spawn.
            if unverified_zip {
                let member = super::unverified_media::platform_media_identity_fresh(
                    staged.path(),
                    &request.expected_platform_id,
                )
                .ok_or_else(|| {
                    preflight_error(
                        LaunchPreflightErrorKind::IdentityUnresolved,
                        "The game file changed or is no longer a format this system accepts; recheck this game.",
                    )
                })?;
                staged_request.expected_game_key = member.game_key;
                // A loose ROM this system's own check reads is decided by
                // that check alone, so a mounted one is too: it must pass,
                // and is then held to its full verified key.
                // Systems that check cannot name (Sega Pico, Pokemon Mini,
                // PC Engine) keep the member's own key, as a zipped one does.
                let checked_by =
                    crate::zip_cartridge_stage::staging_platform(&request.expected_platform_id);
                if staged.is_mounted()
                    && super::evidence_bridge::launch_platform_id(checked_by)
                        == Some(request.expected_platform_id.as_str())
                    && crate::game_identity::supported_loose_rom_format(staged.path(), checked_by)
                        .is_some()
                {
                    let report = inspect_catalogued_game_identity(
                        staged.path(),
                        Some(&request.expected_platform_id),
                    );
                    match canonical_identity_from_game_report(&report).0 {
                        CanonicalIdentityStatus::Resolved(rom)
                            if rom.platform_id == request.expected_platform_id =>
                        {
                            staged_request.expected_game_key = rom.game_key;
                        }
                        _ => {
                            return Err(preflight_error(
                                LaunchPreflightErrorKind::IdentityUnresolved,
                                "The game inside this archive did not pass this system's own ROM check.",
                            ));
                        }
                    }
                }
            }
            let mut command = preflight_retroarch_launch_with_playlist(
                &staged_request,
                filesystem,
                environment,
                playlist,
            )?;
            command.selection.staged_from = Some(request.selected_content_path.clone());
            // A zipped Amiga game with several disks: every check above held
            // the boot disk; RetroArch is given the staged M3U beside it so
            // all of that game's disks (and only those) can be swapped in.
            // The spawn re-check still re-derives the boot disk's key.
            if let Some(disks) = staged.playlist() {
                // A Flatpak RetroArch is shown the staged disk's folder only.
                if request.profile.profile_kind == ProfileKind::Flatpak
                    && disks.parent() != staged.path().parent()
                {
                    return Err(preflight_error(
                        LaunchPreflightErrorKind::ContentRequiresMount,
                        "zipped game cannot be launched: its disk list is kept outside the folder the Flatpak RetroArch is shown",
                    ));
                }
                swap_content_argument(&mut command.arguments, staged.path(), disks).map_err(
                    |detail| {
                        preflight_error(
                            LaunchPreflightErrorKind::ContentRequiresMount,
                            format!("zipped game cannot be launched: {detail}"),
                        )
                    },
                )?;
            }
            return Ok(PreparedRetroArchLaunch {
                command,
                staged_cartridge: Some(staged),
                linked_media: None,
            });
        }
        Err(crate::zip_cartridge_stage::StageZipError::NotApplicable) => {}
        Err(crate::zip_cartridge_stage::StageZipError::NotAccepted) => {
            return Err(preflight_error(
                LaunchPreflightErrorKind::IdentityUnresolved,
                "The game file changed or is no longer a format this system accepts; recheck this game.",
            ));
        }
        Err(crate::zip_cartridge_stage::StageZipError::Refused(detail)) => {
            return Err(preflight_error(
                LaunchPreflightErrorKind::ContentRequiresMount,
                format!("the game inside this archive cannot be launched: {detail}"),
            ));
        }
    }
    let mut command =
        preflight_retroarch_launch_with_playlist(request, filesystem, environment, playlist)?;
    // A disc sheet (or disc list) that is itself a library link: RetroArch
    // opens tracks beside the file it is given, so it is given a layout of
    // links to the real tracks, named as the library names the game. No disc
    // image is copied. A sheet inside a followed folder link needs none: its
    // tracks are beside it there.
    let content = &request.selected_content_path;
    let linked_media = if playlist.is_none()
        && crate::scan_links::is_link(content)
        && super::linked_media::is_linked_descriptor(content)
    {
        let refuse = |detail: String| {
            preflight_error(
                LaunchPreflightErrorKind::CandidateContentUnsupported,
                format!("the linked disc cannot be launched: {detail}"),
            )
        };
        let media = super::linked_media::resolve_linked_media(content)
            .map_err(refuse)?
            .ok_or_else(|| refuse("it is not a disc sheet or disc list".into()))?;
        let root = super::linked_media::linked_media_root();
        // Layouts a crashed earlier launch left behind (never one in use),
        // as the other emulators' launches tidy them.
        let tidy = super::linked_media::retire_idle_linked_layouts(&root);
        if !tidy.busy.is_empty() {
            log::info!(
                "linked-game clean-up left {} layout(s) that another launch or a running game still uses",
                tidy.busy.len()
            );
        }
        let staged = super::linked_media::stage_linked_media(&root, &media).map_err(refuse)?;
        swap_content_argument(&mut command.arguments, content, &staged.launch_path)
            .map_err(refuse)?;
        super::linked_media::recheck_linked_media(&staged).map_err(refuse)?;
        Some(staged)
    } else {
        None
    };
    Ok(PreparedRetroArchLaunch {
        command,
        staged_cartridge: None,
        linked_media,
    })
}

#[cfg(test)]
pub(crate) mod tests;
