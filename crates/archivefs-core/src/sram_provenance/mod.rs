//! Read-only, per-artifact origin evidence from an observed native SRAM write.
//! This does not prove unique ownership, meaningful progress, portability or
//! restore safety. Historical saves and save states never acquire this fact.
//!
//! The first adapter supports native x86-64/glibc RetroArch with the selected
//! Gambatte core and Gold-verified Game Boy/Color bytes. The selected native
//! executable/core are trusted code; this is not a hostile-code sandbox.
//! Capture requires the mapped executable/core inode, actual successful ROM
//! load payload, observed selected configuration, a full direct SAVE_RAM write
//! and successful close, then stable no-follow file evidence at process exit.
//! Any loaded state, extra content, unattested SRAM read, incomplete lifecycle
//! or cooperating Blue session overlap refuses new provenance. The session
//! lease coordinates this local app-data scope, not arbitrary external writers.
//! Artifact changes are detected at finalization and each inventory refresh.
//!
//! Only sealed metadata is persisted beside existing snapshot metadata. No save
//! bytes are copied or changed. Missing/moved/modified/conflicting evidence is
//! shown for review; no directory-wide identity or restore authority is minted.
//! Preparing observation precedes the executor's final source/asset guards.
//! A native session that cannot retain coordination is refused before spawning.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

mod adopt;
mod capture;
mod defaults_probe;
mod inventory;
mod protocol;
mod settings_check;
pub use adopt::{
    AdoptedSave, AdoptionOffer, adopt_existing_save, adopted_saves, adoption_offers,
    withdraw_adoption,
};
mod store;
pub(crate) use capture::prepare_attested;
pub(crate) use capture::{not_observed, observation_supported};
pub use inventory::{
    discovered_native_save_root, inventory_with_sram_origins, with_native_save_root,
};
static DIAGNOSTIC: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// How a Play with cheats session that could not be observed is explained:
/// the game still plays, but its saves are not recorded as made with cheats.
/// A Play with cheats session whose tracking could not be verified, as its
/// sealed receipt records it. Its saves are neither recorded as made with
/// cheats nor as made without; the receipt itself is the evidence and is
/// never changed by showing or dismissing this.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheatTrackingFailure {
    pub session: String,
    /// SHA-256 of the cartridge the session ran: the key the Saves page
    /// joins to a library game's verified content.
    pub game_sha256: String,
    pub cartridge_path: PathBuf,
    /// The emulator core file the session ran.
    pub core: PathBuf,
    /// When the receipt was written, in seconds since the epoch.
    pub when: i64,
    /// Why tracking could not be verified.
    pub reason: String,
    /// A failure, or the expected limitation of a save made before tracking.
    pub kind: CheatTrackingNotice,
}

/// What a listed Play with cheats session says (owner 2026-12-03).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheatTrackingNotice {
    /// Tracking applied and could not be verified: one notice per session.
    Failed,
    /// The game's save was made before tracking: one note per game.
    MadeBeforeTracking,
}

/// Every Play with cheats session whose tracking could not be verified,
/// newest first. Empty when there are no receipts or they cannot be read
/// (the inventory reports that separately).
pub fn cheat_tracking_failures() -> Vec<CheatTrackingFailure> {
    let Ok(root) = catalogue_root() else {
        return Vec::new();
    };
    if !root.exists() {
        return Vec::new();
    }
    store::Store::open(&root, false)
        .and_then(|s| s.receipts_dated())
        .map(failures_from)
        .unwrap_or_default()
}

fn failures_from(receipts: Vec<(Receipt, i64)>) -> Vec<CheatTrackingFailure> {
    let mut failures: Vec<_> = receipts
        .into_iter()
        .filter_map(|(receipt, when)| {
            let reason = receipt.reason?;
            let (kind, reason) = if reason == CHEAT_TRACKING_BEFORE_TRACKING {
                (CheatTrackingNotice::MadeBeforeTracking, reason)
            } else {
                (
                    CheatTrackingNotice::Failed,
                    reason.strip_prefix(CHEAT_TRACKING_UNVERIFIED)?.to_string(),
                )
            };
            Some(CheatTrackingFailure {
                session: receipt.session,
                game_sha256: receipt.context.cartridge.sha256.clone(),
                cartridge_path: receipt.context.cartridge.path.clone(),
                core: receipt.context.core.path.clone(),
                when,
                reason,
                kind,
            })
        })
        .collect();
    failures.sort_by(|a, b| b.when.cmp(&a.when).then_with(|| a.session.cmp(&b.session)));
    failures
}

pub const CHEAT_TRACKING_UNVERIFIED: &str = "Play with cheats: tracking could not be verified, so saves from this session are not recorded as made with cheats: ";
/// Owner 2026-12-03: a session read a save that no record names for any
/// game, so it was made before EmuWiz tracked this game. Expected, not a
/// failure; the save is never treated as this game's verified save.
pub const SAVE_MADE_BEFORE_TRACKING: &str =
    "This game's save was made before EmuWiz tracked it, so this session is not linked to it";
/// S4 (owner 2026-12-04): a session read this game's own recorded save, but
/// its records are no longer current. Nothing is lost; the person confirms
/// the save on the Saves page to track it again.
pub const SAVE_TRACKING_LAPSED: &str = "This game's save was last tracked with different RetroArch save settings, core or RetroArch version, so this session is not linked to it. Confirm the save on the Saves page to track it again";
/// The same for a Play with cheats session: said once per game on the Saves
/// page (dismissable), never as a failure each session. Play, backups and
/// Restore are unaffected; adopting existing saves is a follow-up.
pub const CHEAT_TRACKING_BEFORE_TRACKING: &str = "Play with cheats: this game's save was made before EmuWiz tracked it, so saves from this session are not marked as made with cheats, nor as made without them. Play, the pre-cheat backup and Restore are unaffected.";
/// Owner 2026-12-03: how a Play with cheats session whose emulator or system
/// has no cheat-save tracking yet is explained. Neutral information, never a
/// problem; the session plays normally.
pub const CHEAT_TRACKING_UNSUPPORTED: &str = "Play with cheats: saves are not tracked for this emulator or system yet, so saves from this session are not marked as made with cheats, nor as made without them.";

/// What a Play with cheats launch knows about recording its saves as made
/// with cheats (owner 2026-12-03: three outcomes). Only `Verified` ever lets a
/// save be recorded; neither of the others marks a save verified or
/// cheat-free, and neither stops the game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheatTracking {
    /// The session is observed: its saves are recorded as made with cheats.
    Verified,
    /// Tracking does not exist yet for this emulator or system. Information.
    Unsupported(String),
    /// Tracking applies and was attempted but could not be verified. The
    /// text starts with [`CHEAT_TRACKING_UNVERIFIED`] and needs attention.
    Failed(String),
}

impl CheatTracking {
    /// The game's save was made before EmuWiz tracked it (owner 2026-12-03):
    /// an expected limitation shown as a neutral note, not a failure.
    #[must_use]
    pub fn is_made_before_tracking(&self) -> bool {
        matches!(self, Self::Failed(why) if is_made_before_tracking(why))
    }
}

/// Whether a session's recorded reason is "made before tracking".
#[must_use]
pub fn is_made_before_tracking(reason: &str) -> bool {
    reason == CHEAT_TRACKING_BEFORE_TRACKING
}
fn diagnostic(reason: String) {
    if let Ok(mut d) = DIAGNOSTIC.lock() {
        *d = Some(reason);
    }
}
static REVISION: AtomicU64 = AtomicU64::new(0);
pub fn completion_revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}
const MAX_FILE: u64 = 64 * 1024 * 1024;
const MAX_RAM: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub modified: i64,
    pub modified_ns: i64,
    pub changed: i64,
    pub changed_ns: i64,
    pub links: u64,
    pub mode: u32,
    pub uid: u32,
}
impl Stamp {
    fn from_metadata(m: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            device: m.dev(),
            inode: m.ino(),
            size: m.len(),
            modified: m.mtime(),
            modified_ns: m.mtime_nsec(),
            changed: m.ctime(),
            changed_ns: m.ctime_nsec(),
            links: m.nlink(),
            mode: m.mode(),
            uid: m.uid(),
        }
    }
    fn object(&self, other: &Self) -> bool {
        self.device == other.device && self.inode == other.inode
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Object {
    pub path: PathBuf,
    pub stamp: Stamp,
    pub sha256: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryIdentity {
    pub device: u64,
    pub inode: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scope {
    pub configuration: Object,
    pub selected_executable: PathBuf,
    pub selected_core: PathBuf,
    pub saves: PathBuf,
    pub saves_identity: DirectoryIdentity,
    pub profile: String,
    /// What the settings file says about everything that decides save
    /// provenance (`settings_check::effective`), when it can be read with
    /// certainty. Absent in records made before S4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_settings: Option<String>,
    /// Only on the scope the Saves page compares records against, which has
    /// no core of its own: every tracked core installed exactly once in the
    /// profile (S6). Never recorded.
    #[serde(skip)]
    pub also_installed: Vec<PathBuf>,
}
/// S4 (owner 2026-12-04): two scopes are the same when everything but the
/// settings file is equal and the settings file is the same file saying the
/// same about save provenance. A change to an unrelated setting does not
/// make another scope. Where either side has no effective value (an older
/// record, or a file that cannot be read with certainty), only the exact
/// same file counts.
///
/// S6: a record names the one core it was made with. The Saves page's own
/// scope names every tracked core that is installed, and is the same scope
/// as a record whose core is one of them.
impl PartialEq for Scope {
    fn eq(&self, other: &Self) -> bool {
        self.selected_executable == other.selected_executable
            && (self.selected_core == other.selected_core
                || self.also_installed.contains(&other.selected_core)
                || other.also_installed.contains(&self.selected_core))
            && self.saves == other.saves
            && self.saves_identity == other.saves_identity
            && self.profile == other.profile
            && self.configuration.path == other.configuration.path
            && (self.configuration == other.configuration
                || (self.effective_settings.is_some()
                    && self.effective_settings == other.effective_settings))
    }
}
impl Eq for Scope {}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    /// The game file, with the SHA-256 of the verified game bytes: the
    /// file's own, or its one ROM's when the file is a ZIP (`container`).
    pub cartridge: Object,
    /// S6: when the game is the one ROM inside a ZIP, that ZIP file exactly
    /// as it was (its own SHA-256). The game's bytes are what RetroArch
    /// hands the core and what was observed loading; the ZIP is what must
    /// still be unchanged on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<Object>,
    pub cartridge_identity: crate::game_identity::IdentityEvidence,
    pub executable: Object,
    pub core: Object,
    pub scope: Scope,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OriginState {
    Associated,
    NeedsReview,
}
/// An observation, never an alternative spelling of Verified game identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SramOrigin {
    pub state: OriginState,
    pub session: String,
    pub context: Context,
    pub artifact: Object,
    pub explanation: String,
    /// Written during an observed Play with cheats session (shown; it does
    /// not change ownership).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub made_with_cheats: bool,
    /// Set only on what the Saves page is shown for a save the person
    /// confirmed as this game's (see `adopt`): never an observation, and
    /// never stored in a session's receipt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted: Option<Adoption>,
    /// An observed write that continues a save the person confirmed, with
    /// that confirmation's id: what was observed starts at the confirmation,
    /// not before it, and stands only while the confirmation does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues_adopted: Option<String>,
}
impl SramOrigin {
    /// The confirmation this origin is, or rests on.
    pub(crate) fn confirmation(&self) -> Option<&str> {
        self.adopted
            .as_ref()
            .map(|a| a.id.as_str())
            .or(self.continues_adopted.as_deref())
    }
}
/// Shown for an observed save whose line goes back to a confirmation the
/// person has since taken back.
pub const CONFIRMATION_WITHDRAWN: &str = "This save continues one you confirmed as this game's, and you have since taken that confirmation back. It is not tracked. Confirm it again on the Saves page if it is this game's.";
/// Whether two contexts are the same in every recorded detail, including
/// the exact settings file. `==` also accepts a settings file that changed
/// only in what does not concern saves (S4).
fn strictly_same(a: &Context, b: &Context) -> bool {
    a == b && a.scope.configuration == b.scope.configuration
}
/// The person's own confirmation that an existing save belongs to a game.
/// Its earlier history was not observed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adoption {
    /// The confirmation's own id (what Undo withdraws).
    pub id: String,
    /// When the person confirmed, in seconds since the epoch.
    pub confirmed_at: i64,
}

/// What a Play with cheats launch states about itself, so that its observed
/// run can be witnessed like a plain Play. Passed beside the command (never
/// in it), and checked, not trusted: see `capture`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheatRunAttestation {
    /// The `--config` file the launch passes: EmuWiz's composed settings.
    pub composed_config: PathBuf,
    /// The approved launch folder that config was generated in.
    pub launch_root: PathBuf,
    /// The verified cartridge SHA-256 of the game being launched.
    pub game_sha256: String,
    /// The exact pre-cheat snapshots holding this game's saves just before
    /// the run (`play_protect::Protection::snapshot_ids`); empty when the
    /// game had no save yet.
    pub pre_cheat_snapshots: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Receipt {
    version: u32,
    session: String,
    context: Context,
    origins: Vec<SramOrigin>,
    reason: Option<String>,
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn check_components(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("An absolute observation path is required".into());
    }
    let mut current = PathBuf::new();
    for part in path.components() {
        if matches!(part, std::path::Component::ParentDir) {
            return Err("Parent traversal is not observed".into());
        }
        current.push(part.as_os_str());
        let m =
            fs::symlink_metadata(&current).map_err(|e| format!("{}: {e}", current.display()))?;
        if m.file_type().is_symlink() {
            return Err(format!(
                "Linked observation path refused: {}",
                current.display()
            ));
        }
    }
    Ok(())
}
/// The game file, which may be reached through a library link (owner
/// 2026-12-04: save tracking through valid links): the file is a link, or a
/// folder above it is a followed folder link. Such a file is opened through
/// the library-link gate, exactly as the scanner and Play open it (no
/// unchecked remote mount is entered, and the refused places stay refused);
/// any other file keeps the strict walk that follows no link. Only reading
/// goes through a link: tracking is bound to the game's bytes (SHA-256), and
/// the recorded path stays the row's own path, never the link's target.
fn game_object(path: &Path) -> Result<(Object, File), String> {
    if !crate::scan_links::runs_through_link(path) {
        return object(path);
    }
    let target =
        crate::scan_links::game_file_target(path, &crate::scan_links::library_link_roots(path))
            .map_err(|refusal| format!("Linked game file cannot be used: {}", refusal.detail()))?;
    object_file(path, target.file.into_file())
}
/// [`current`] for the game file (see [`game_object`]).
fn current_game(object_expected: &Object) -> Result<(), String> {
    let (now, _) = game_object(&object_expected.path)?;
    if &now != object_expected {
        return Err(format!(
            "Evidence changed: {}",
            object_expected.path.display()
        ));
    }
    Ok(())
}
// Walk each component through a retained directory descriptor. A parent path
// replaced by a link cannot redirect a hash to a different tree.
fn open_object(path: &Path) -> Result<File, String> {
    use std::os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    };
    use std::path::Component;
    if !path.is_absolute() {
        return Err("Absolute evidence path required".into());
    }
    let mut directory = File::open("/").map_err(|e| e.to_string())?;
    let parts: Vec<_> = path
        .components()
        .filter(|c| !matches!(c, Component::RootDir))
        .collect();
    for (i, part) in parts.iter().enumerate() {
        let Component::Normal(name) = part else {
            return Err("Non-normal evidence path refused".into());
        };
        let name = std::ffi::CString::new(name.as_bytes()).map_err(|e| e.to_string())?;
        let last = i + 1 == parts.len();
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NONBLOCK
            | libc::O_NOFOLLOW
            | if last { 0 } else { libc::O_DIRECTORY };
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        directory = unsafe { File::from_raw_fd(fd) };
    }
    if !directory.metadata().map_err(|e| e.to_string())?.is_file() {
        return Err("Evidence must be a regular file".into());
    }
    Ok(directory)
}
// Create only missing metadata directories, using no-follow descriptor traversal.
fn open_directory(path: &Path, create: bool) -> Result<File, String> {
    use std::{
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::ffi::OsStrExt,
        },
        path::Component,
    };
    if !path.is_absolute() {
        return Err("Absolute directory required".into());
    }
    let mut file = File::open("/").map_err(|e| e.to_string())?;
    for component in path.components() {
        let Component::Normal(name) = component else {
            if component == Component::RootDir {
                continue;
            }
            return Err("Invalid directory component".into());
        };
        let name = std::ffi::CString::new(name.as_bytes()).map_err(|e| e.to_string())?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let mut fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0
            && create
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound
        {
            if unsafe { libc::mkdirat(file.as_raw_fd(), name.as_ptr(), 0o700) } < 0
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(std::io::Error::last_os_error().to_string());
            }
            fd = unsafe { libc::openat(file.as_raw_fd(), name.as_ptr(), flags) };
        }
        if fd < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        file = unsafe { File::from_raw_fd(fd) };
    }
    Ok(file)
}
fn object(path: &Path) -> Result<(Object, File), String> {
    object_file(path, open_object(path)?)
}
fn object_file(path: &Path, mut file: File) -> Result<(Object, File), String> {
    let before = Stamp::from_metadata(&file.metadata().map_err(|e| e.to_string())?);
    if before.size > MAX_FILE || before.links != 1 {
        return Err("Unbounded or hard-linked observation file refused".into());
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let after = Stamp::from_metadata(&file.metadata().map_err(|e| e.to_string())?);
    if before != after || bytes.len() as u64 != before.size {
        return Err("File changed while its evidence was read".into());
    }
    Ok((
        Object {
            path: path.to_path_buf(),
            stamp: before,
            sha256: sha(&bytes),
        },
        file,
    ))
}
fn current(object_expected: &Object) -> Result<(), String> {
    let (now, _) = object(&object_expected.path)?;
    if &now != object_expected {
        return Err(format!(
            "Evidence changed: {}",
            object_expected.path.display()
        ));
    }
    Ok(())
}
impl Context {
    /// The file on disk that must still be exactly as recorded.
    fn game_file(&self) -> &Object {
        self.container.as_ref().unwrap_or(&self.cartridge)
    }
}
fn catalogue_root() -> Result<PathBuf, String> {
    crate::app_dirs::data_dir()
        .map(|p| p.join("snapshots/sram-origins-v1"))
        .map_err(|e| e.to_string())
}
/// The selected RetroArch profile's own explicit save folder, whichever
/// cores are installed. Listing saves needs only this; SRAM observation
/// needs more (see [`discover_scope`]).
pub(crate) fn discover_save_root(
    profile: crate::emulator_environment::retroarch::ProfileRef,
) -> Result<PathBuf, String> {
    use crate::emulator_environment::retroarch::DiscoveryEnvironment;
    discover_save_root_in(&DiscoveryEnvironment::from_process_environment(), profile)
}
fn discover_save_root_in(
    env: &crate::emulator_environment::retroarch::DiscoveryEnvironment,
    profile: crate::emulator_environment::retroarch::ProfileRef,
) -> Result<PathBuf, String> {
    let p = selected_profile(env, profile)?;
    let saves = explicit_saves(&p)?;
    open_directory(&saves, false)?;
    check_components(&saves)?;
    fs::canonicalize(&saves).map_err(|e| e.to_string())
}
fn selected_profile(
    env: &crate::emulator_environment::retroarch::DiscoveryEnvironment,
    profile: crate::emulator_environment::retroarch::ProfileRef,
) -> Result<crate::emulator_environment::retroarch::RetroArchProfile, String> {
    use crate::emulator_environment::{HostReadOnlyFilesystem, retroarch::*};
    let report = discover_retroarch_environment(&HostReadOnlyFilesystem, env)
        .map_err(|e| format!("{e:?}"))?;
    report
        .profiles
        .into_iter()
        .find(|p| p.profile_kind == profile.profile_kind && p.scope == profile.scope)
        .ok_or_else(|| "Selected RetroArch settings are unavailable".into())
}
fn explicit_saves(
    p: &crate::emulator_environment::retroarch::RetroArchProfile,
) -> Result<PathBuf, String> {
    use crate::emulator_environment::retroarch::PathPurpose;
    p.paths
        .iter()
        .find(|p| p.purpose == PathPurpose::Saves)
        .and_then(|p| p.resolved_path.as_ref())
        .filter(|p| !p.lossy)
        .map(|p| PathBuf::from(&p.display))
        .ok_or_else(|| "Explicit RetroArch save directory is unavailable".into())
}
/// Everything SRAM observation is bound to: the save folder, the settings
/// file, exactly one native executable and, for a launch, exactly one core
/// of the launch's own kind (`core`). Without `core` (the Saves page) it has
/// no core of its own and names every tracked core installed exactly once.
/// `measure`: whether the selected installation's own settings values
/// (`defaults_probe`) may be measured now if none are sealed yet. A launch
/// measures; the Saves page and the end of a session read only what is
/// sealed. Also returns those values, if known.
fn discover_scope(
    profile: crate::emulator_environment::retroarch::ProfileRef,
    core: Option<&str>,
    measure: bool,
) -> Result<(Scope, Option<settings_check::Defaults>), String> {
    use crate::emulator_environment::retroarch::DiscoveryEnvironment;
    let mut found = None;
    let scope = discover_scope_in(
        &DiscoveryEnvironment::from_process_environment(),
        profile,
        core,
        |executable| {
            found = native_defaults(executable, measure);
            found.clone()
        },
    )?;
    Ok((scope, found))
}
/// The sealed (or, with `measure`, newly measured) own settings values of
/// the native RetroArch program at `executable`. Its folder defaults hold
/// only where RetroArch keeps its folders as measured, under HOME's
/// `.config`: not under another `XDG_CONFIG_HOME`.
fn native_defaults(executable: &Path, measure: bool) -> Option<settings_check::Defaults> {
    let (program, _) = object(executable).ok()?;
    let store = store::Store::open(&catalogue_root().ok()?, measure).ok()?;
    let installation = defaults_probe::Installation::Native { executable };
    let defaults = defaults_probe::installation_defaults(
        &store,
        &defaults_probe::native_installation(&program.sha256),
        measure.then_some(&installation),
    )?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let as_measured = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        None => true,
        Some(config) => home.is_some_and(|home| Path::new(&config) == home.join(".config")),
    };
    Some(if as_measured {
        defaults
    } else {
        defaults.without_folders()
    })
}
/// `defaults` gives the selected installation's own settings values for its
/// program path, if known.
fn discover_scope_in(
    env: &crate::emulator_environment::retroarch::DiscoveryEnvironment,
    profile: crate::emulator_environment::retroarch::ProfileRef,
    core: Option<&str>,
    defaults: impl FnOnce(&Path) -> Option<settings_check::Defaults>,
) -> Result<Scope, String> {
    let p = selected_profile(env, profile)?;
    let configuration = &p.config_file.path;
    if configuration.lossy {
        return Err("Lossy configuration path refused".into());
    }
    let save_path = explicit_saves(&p)?;
    let save_directory = open_directory(&save_path, false)?;
    let stamp = Stamp::from_metadata(&save_directory.metadata().map_err(|e| e.to_string())?);
    let [exe] = p.evidence.executables.as_slice() else {
        return Err("Selected native executable is unavailable or ambiguous".into());
    };
    // Exactly one installed core of a kind, with a path that can be named.
    let only = |stem: &str| -> Option<PathBuf> {
        let mut found = p.cores.iter().filter(|c| c.core_stem == stem);
        match (found.next(), found.next()) {
            (Some(core), None) if !core.full_path.lossy => {
                Some(core.full_path.display.clone().into())
            }
            _ => None,
        }
    };
    if exe.lossy {
        return Err("Lossy selected installation path refused".into());
    }
    let (selected_core, also_installed) = match core {
        Some(stem) => (
            only(stem).ok_or("Selected RetroArch core is unavailable or ambiguous")?,
            Vec::new(),
        ),
        None => (
            PathBuf::new(),
            capture::TRACKED
                .iter()
                .filter_map(|(stem, _)| only(stem))
                .collect(),
        ),
    };
    let (configuration_object, configuration_file) = object(Path::new(&configuration.display))?;
    let defaults = defaults(Path::new(&exe.display));
    // RetroArch reads `~/` against the HOME it is started with: this one.
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute());
    let effective_settings = capture::read_up_to(&configuration_file, MAX_FILE)
        .ok()
        .filter(|bytes| sha(bytes) == configuration_object.sha256)
        .and_then(|bytes| settings_check::effective(&bytes, home.as_deref(), defaults.as_ref()));
    let scope = Scope {
        selected_executable: exe.display.clone().into(),
        selected_core,
        also_installed,
        configuration: configuration_object.clone(),
        effective_settings,
        saves: save_path,
        saves_identity: DirectoryIdentity {
            device: stamp.device,
            inode: stamp.inode,
        },
        profile: format!("{:?}/{:?}", profile.profile_kind, profile.scope),
    };
    check_components(&scope.configuration.path)?;
    check_components(&scope.saves)?;
    Ok(Scope {
        saves: fs::canonicalize(&scope.saves).map_err(|e| e.to_string())?,
        ..scope
    })
}
#[cfg(test)]
mod tests;
