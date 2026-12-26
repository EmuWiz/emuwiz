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
pub use capture::sweep_stale_observer_folders;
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
    /// Whether a cheat was used: a launch can have its cheats ready and all
    /// off, and its saves are then as good as plain Play's.
    pub used: CheatsUsed,
}

/// Whether any cheat was used in a run, shared between what switches them
/// and what records the saves. It is set before a cheat is asked for and
/// never taken back.
#[derive(Clone, Debug, Default)]
pub struct CheatsUsed(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl CheatsUsed {
    pub fn new(used: bool) -> Self {
        Self(std::sync::Arc::new(used.into()))
    }

    pub fn set(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn get(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl PartialEq for CheatsUsed {
    fn eq(&self, other: &Self) -> bool {
        self.get() == other.get()
    }
}

impl Eq for CheatsUsed {}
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
// Walk each component through a retained directory descriptor. A parent path
// replaced by a link cannot redirect a hash to a different tree.
fn open_object(path: &Path) -> Result<File, String> {
    open_object_with(path, false)
}
/// The game file, which may itself be a link (owner 2026-12-04: save tracking
/// through valid links). Every folder on the way is still walked without
/// following links; only the file's own name may be a link, and it is
/// followed to read the bytes, which is all tracking is bound to (the game's
/// content SHA-256). The recorded path stays the link's own path, never its
/// target: a library row for a link names the link.
fn game_object(path: &Path) -> Result<(Object, File), String> {
    object_file(path, open_object_with(path, true)?)
}
/// [`current`] for the game file (see [`game_object`]).
/// Why a recorded game, core, RetroArch or save could not be compared now:
/// its drive did not answer in time. Never "changed since": nothing is
/// known to have changed, and a Refresh checks again.
pub const EVIDENCE_NOT_ANSWERING: &str = "The drive with this game, its core, RetroArch or this save did not answer in time, so this was not checked now. Nothing was changed; Refresh checks again.";

/// As [`EVIDENCE_NOT_ANSWERING`], for a drive that is disconnected.
pub const EVIDENCE_DISCONNECTED: &str = "The drive with this game, its core, RetroArch or this save is disconnected, so this was not checked now. Nothing was changed; connect it and Refresh.";

/// Whether `why` says a recorded file was not compared now because its
/// drive was not there to answer (never that it changed).
pub fn evidence_unreachable(why: &str) -> bool {
    why == EVIDENCE_NOT_ANSWERING || why == EVIDENCE_DISCONNECTED
}

/// `read` (a look at the recorded file `path`) through the reading check's
/// gate; [`EVIDENCE_NOT_ANSWERING`] when its drive does not answer.
fn evidence_look<T: Send + 'static>(
    path: &Path,
    read: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    match crate::bounded_paths::look_while_progressing(path, read) {
        // An error may be a drive whose connection ended: looked at once
        // more, so that is never taken for a changed file.
        crate::bounded_paths::Looked::Answered(Err(why)) => {
            match crate::bounded_paths::storage_of(path) {
                crate::bounded_paths::Storage::Disconnected => Err(EVIDENCE_DISCONNECTED.into()),
                crate::bounded_paths::Storage::NotAnswering => Err(EVIDENCE_NOT_ANSWERING.into()),
                _ => Err(why),
            }
        }
        crate::bounded_paths::Looked::Answered(found) => found,
        crate::bounded_paths::Looked::NotAnswering => Err(EVIDENCE_NOT_ANSWERING.into()),
    }
}

fn current_game(object_expected: &Object) -> Result<(), String> {
    let path = object_expected.path.clone();
    let (now, _) = evidence_look(&object_expected.path, move || game_object(&path))?;
    if &now != object_expected {
        return Err(format!(
            "Evidence changed: {}",
            object_expected.path.display()
        ));
    }
    Ok(())
}
fn open_object_with(path: &Path, follow_last: bool) -> Result<File, String> {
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
            | if last { 0 } else { libc::O_DIRECTORY }
            | if last && follow_last {
                0
            } else {
                libc::O_NOFOLLOW
            };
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
/// The most names an installed Flatpak RetroArch program may have: Flatpak
/// deploys an application's files as hard links to its own store's copies,
/// one more for each installed version that shares the file.
const FLATPAK_PROGRAM_LINKS: u64 = 4;
/// [`object`] for an installed Flatpak RetroArch program (see
/// [`FLATPAK_PROGRAM_LINKS`]). Every other observation file must have one
/// name. A change through any name changes the file's own times, which every
/// later [`current`] check compares.
fn program_object(path: &Path) -> Result<(Object, File), String> {
    object_file_with(path, open_object(path)?, FLATPAK_PROGRAM_LINKS)
}
fn object_file(path: &Path, file: File) -> Result<(Object, File), String> {
    object_file_with(path, file, 1)
}
fn object_file_with(path: &Path, mut file: File, links: u64) -> Result<(Object, File), String> {
    let before = Stamp::from_metadata(&file.metadata().map_err(|e| e.to_string())?);
    if before.size > MAX_FILE || before.links == 0 || before.links > links {
        return Err("Unbounded or hard-linked observation file refused".into());
    }
    let mut bytes = Vec::new();
    // Block by block: a slow but healthy drive is still getting on.
    let mut block = vec![0u8; 1 << 20];
    let mut limited = file.by_ref().take(MAX_FILE + 1);
    loop {
        crate::bounded_paths::still_going();
        let read = limited.read(&mut block).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&block[..read]);
    }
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
/// Saves EmuWiz itself put back at a path, from the restore receipts the
/// Saves page, the save editor and pre-cheat restores keep: the bytes a
/// Restore published there, and the bytes its Undo puts back (the backup
/// taken of them first). Owner 2026-12-05: identical contents alone never
/// establish save ownership; only such a record does.
#[derive(Debug, Default)]
pub(super) struct PutBack(std::collections::BTreeSet<(PathBuf, String)>);
impl PutBack {
    /// From EmuWiz's own restore receipts. None in unit tests, which never
    /// read the person's data folder.
    pub(super) fn recorded() -> Self {
        if cfg!(test) {
            return Self::default();
        }
        crate::save_snapshots::default_single_file_restore_roots()
            .map(|(backups, receipts)| {
                Self::from_receipts(&crate::save_snapshots::list_single_file_restore_receipts(
                    &receipts, &backups,
                ))
            })
            .unwrap_or_default()
    }
    /// Only the newest restore at each path counts (an older one was
    /// replaced): while it stands, the bytes it published; once an Undo of
    /// it started, only the bytes the Undo puts back (review of #780, C2).
    pub(super) fn from_receipts(receipts: &[crate::save_snapshots::SaveRestoreReceipt]) -> Self {
        let mut newest: std::collections::BTreeMap<
            &Path,
            &crate::save_snapshots::SaveRestoreReceipt,
        > = std::collections::BTreeMap::new();
        for receipt in receipts {
            let path = receipt.target_binding.target_path.as_path();
            let later = |kept: &crate::save_snapshots::SaveRestoreReceipt| {
                (receipt.applied_unix_seconds, &receipt.receipt_path)
                    > (kept.applied_unix_seconds, &kept.receipt_path)
            };
            if newest.get(path).is_none_or(|kept| later(kept)) {
                newest.insert(path, receipt);
            }
        }
        let mut put = std::collections::BTreeSet::new();
        for (path, receipt) in newest {
            let bytes = if crate::save_snapshots::single_file_restore_undone(receipt) {
                receipt
                    .pre_restore_target_sha256
                    .clone()
                    .filter(|_| !receipt.target_was_missing)
            } else {
                Some(receipt.post_restore_actual_sha256.clone())
            };
            if let Some(bytes) = bytes {
                put.insert((path.to_path_buf(), bytes));
            }
        }
        Self(put)
    }
    #[cfg(test)]
    pub(super) fn of(path: &Path, sha256: &str) -> Self {
        Self([(path.to_path_buf(), sha256.to_string())].into())
    }
    fn names(&self, path: &Path, sha256: &str) -> bool {
        self.0.contains(&(path.to_path_buf(), sha256.to_string()))
    }
}

/// For the restore engine's own test with real receipts: whether these
/// receipts let save tracking trust `sha256` at `path`.
#[cfg(test)]
pub(crate) fn restore_put_back(
    receipts: &[crate::save_snapshots::SaveRestoreReceipt],
    path: &Path,
    sha256: &str,
) -> bool {
    PutBack::from_receipts(receipts).names(path, sha256)
}

/// The core file a RetroArch core path really is. A core installed under
/// another core's name as a link (on the test machine `nestopia_libretro.so`
/// links to `mesen_libretro.so`) is tracked as the file it points to: that
/// file's bytes are what RetroArch runs (owner 2026-12-06: recognise Mesen
/// by its actual identity). Must end at a regular file.
pub(super) fn real_core(path: &Path) -> Result<PathBuf, String> {
    let real = fs::canonicalize(path).map_err(|e| format!("Core unavailable: {e}"))?;
    if !fs::metadata(&real).is_ok_and(|m| m.is_file()) || real.to_str().is_none() {
        return Err("The selected core is not a regular file with a usable name".into());
    }
    Ok(real)
}

/// The core's identity for [`capture::TRACKED`]: its real file's name
/// without `_libretro.so` (a file not named like a core keeps its whole
/// name, so it matches no row); the launch's own name only when the real
/// file cannot be found at all.
pub(super) fn core_identity(library: &Path, launch_stem: &str) -> String {
    match real_core(library) {
        Ok(real) => {
            let name = real
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            name.strip_suffix("_libretro.so")
                .unwrap_or(name)
                .to_string()
        }
        Err(_) => launch_stem.to_string(),
    }
}

/// A recorded save as it applies to the file now: unchanged, or exactly the
/// recorded bytes again in a new file where an EmuWiz Restore or Undo
/// record proves they were put back at that path ([`PutBack`]). Restore and
/// Undo write a new file (new inode and times); without this the save left
/// tracking (C2 acceptance 2026-12-05). Different bytes, bytes no restore
/// record names there, a hard link or anything but a plain file are not
/// the recorded save.
/// The recorded file at `path` as it is now, through the check's gate.
fn now_through_gate(path: &Path) -> Result<(Object, File), String> {
    let asked = path.to_path_buf();
    evidence_look(path, move || object(&asked))
}

pub(super) fn as_now(object_expected: &Object, put_back: &PutBack) -> Result<Object, String> {
    match current(object_expected) {
        Ok(()) => Ok(object_expected.clone()),
        Err(changed) if evidence_unreachable(&changed) => Err(changed),
        Err(changed) => match now_through_gate(&object_expected.path) {
            Ok((now, _))
                if now.sha256 == object_expected.sha256
                    && now.stamp.size == object_expected.stamp.size
                    && now.stamp.links == 1
                    && now.stamp.mode & libc::S_IFMT == libc::S_IFREG
                    && put_back.names(&now.path, &now.sha256) =>
            {
                Ok(now)
            }
            _ => Err(changed),
        },
    }
}
fn current(object_expected: &Object) -> Result<(), String> {
    // Only a Flatpak RetroArch program is ever recorded with more than one
    // name; everything else is held to one, as when it was recorded.
    let links = object_expected.stamp.links.clamp(1, FLATPAK_PROGRAM_LINKS);
    let path = object_expected.path.clone();
    let (now, _) = evidence_look(&object_expected.path, move || {
        object_file_with(&path, open_object(&path)?, links)
    })?;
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
/// The folder RetroArch keeps `core_stem`'s battery saves in for the
/// selected profile: its explicit save folder, or the core's own folder in it
/// when "sort saves by core" is on. Reads two settings by name and the
/// core's `.info`; writes nothing. Refuses when saves are kept beside the
/// game, where the folder depends on the game.
pub fn discover_core_save_folder(
    profile: crate::emulator_environment::retroarch::ProfileRef,
    core_stem: &str,
) -> Result<PathBuf, String> {
    use crate::emulator_environment::retroarch::{CoreInfoFinding, DiscoveryEnvironment};
    let env = DiscoveryEnvironment::from_process_environment();
    let p = selected_profile(&env, profile)?;
    let saves = explicit_saves(&p)?;
    let settings = (!p.config_file.path.lossy)
        .then(|| fs::read(&p.config_file.path.display).ok())
        .flatten()
        .filter(|bytes| bytes.len() <= 4 * 1024 * 1024)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    if setting_is_true(&settings, "savefiles_in_content_dir") {
        return Err("RetroArch keeps saves beside each game".into());
    }
    let folder = if setting_is_true(&settings, "sort_savefiles_enable") {
        let core_name = p
            .cores
            .iter()
            .find(|core| core.core_stem == core_stem)
            .and_then(|core| match &core.info {
                CoreInfoFinding::Found { core_name, .. } => core_name.clone(),
                _ => None,
            })
            .filter(|name| !name.is_empty() && !name.contains('/') && name != "." && name != "..")
            .ok_or("the core's name is not known, so its save folder is not either")?;
        saves.join(core_name)
    } else {
        saves
    };
    open_directory(&folder, false)?;
    check_components(&folder)?;
    Ok(folder)
}

/// Whether `key` is set to true in RetroArch settings text (last one wins).
fn setting_is_true(settings: &str, key: &str) -> bool {
    settings
        .lines()
        .filter_map(|line| line.split_once('='))
        .rfind(|(name, _)| name.trim() == key)
        .is_some_and(|(_, value)| value.trim().trim_matches('"') == "true")
}

fn discover_save_root_in(
    env: &crate::emulator_environment::retroarch::DiscoveryEnvironment,
    profile: crate::emulator_environment::retroarch::ProfileRef,
) -> Result<PathBuf, String> {
    let p = selected_profile(env, profile)?;
    let saves = explicit_saves(&p)?;
    at_save_folder(&saves, |saves| {
        open_directory(saves, false)?;
        check_components(saves)?;
        fs::canonicalize(saves).map_err(|e| e.to_string())
    })
}

/// Why RetroArch's save folder was not looked at: its storage did not answer
/// (never that it is missing or empty).
pub const SAVE_FOLDER_NOT_ANSWERING: &str =
    "RetroArch's save folder did not answer in time, so it was not read";

/// `look` at RetroArch's save folder `path` through the reading check's gate
/// (directly outside a check): a folder whose storage does not answer holds
/// up nothing and says so.
fn at_save_folder<T: Send + 'static>(
    path: &Path,
    look: impl FnOnce(&Path) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let asked = path.to_path_buf();
    match crate::bounded_paths::look(path, move || look(&asked)) {
        crate::bounded_paths::Looked::Answered(answer) => answer,
        crate::bounded_paths::Looked::NotAnswering => Err(SAVE_FOLDER_NOT_ANSWERING.into()),
    }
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
    use crate::emulator_environment::retroarch::ProfileKind;
    let mut found = None;
    let env = DiscoveryEnvironment::from_process_environment();
    let scope = discover_scope_in(&env, profile, core, |executable, selected| {
        found = match profile.profile_kind {
            ProfileKind::Flatpak => flatpak_defaults(executable, selected, &env, measure),
            _ => native_defaults(executable, measure),
        };
        found.clone()
    })?;
    Ok((scope, found))
}
/// The Flatpak counterpart of [`native_defaults`]: the sealed (or, with
/// `measure`, newly measured) own settings values of the installed Flatpak
/// RetroArch whose program is `executable`, keyed by that program's bytes.
/// It is measured through the `flatpak` program discovery found, from the
/// user installation discovery reads (never derived from HOME). Inside its
/// sandbox a Flatpak RetroArch always keeps its folder where it was
/// measured, so its folder defaults hold as measured.
fn flatpak_defaults(
    executable: &Path,
    profile: &crate::emulator_environment::retroarch::RetroArchProfile,
    env: &crate::emulator_environment::retroarch::DiscoveryEnvironment,
    measure: bool,
) -> Option<settings_check::Defaults> {
    let (program, _) = program_object(executable).ok()?;
    let store = store::Store::open(&catalogue_root().ok()?, measure).ok()?;
    let flatpak = profile
        .evidence
        .flatpak_program
        .as_ref()
        .filter(|p| !p.lossy)
        .map(|p| PathBuf::from(&p.display));
    let installation = flatpak
        .as_deref()
        .map(|flatpak| defaults_probe::Installation::Flatpak {
            flatpak,
            user_dir: Some(&env.user_flatpak_root),
        });
    defaults_probe::installation_defaults(
        &store,
        &defaults_probe::flatpak_installation(&program.sha256),
        installation.as_ref().filter(|_| measure),
    )
}
/// The installed program of the user's Flatpak RetroArch, as the host sees
/// it: its `current` and `active` links resolved once, so that the file
/// itself can then be proved without following any link.
pub(super) fn flatpak_program_path(user_flatpak_root: &Path) -> Result<PathBuf, String> {
    let deployed = user_flatpak_root
        .join("app")
        .join(crate::emulator_environment::retroarch::FLATPAK_APP_ID)
        .join("current/active/files/bin/retroarch");
    let program = fs::canonicalize(&deployed)
        .map_err(|e| format!("The Flatpak RetroArch program is unavailable: {e}"))?;
    if !program.starts_with(user_flatpak_root) {
        return Err("The Flatpak RetroArch program is outside its installation".into());
    }
    Ok(program)
}
/// The sealed (or, with `measure`, newly measured) own settings values of
/// the native RetroArch program at `executable`, with its folder defaults
/// placed where this launch's RetroArch keeps its own folder
/// (`XDG_CONFIG_HOME`, when that is set).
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
    Some(
        match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            None => defaults,
            Some(config) if home.is_some_and(|home| Path::new(&config) == home.join(".config")) => {
                defaults
            }
            // RetroArch keeps its folder, and so every default folder,
            // under XDG_CONFIG_HOME when that is set.
            Some(config) => defaults.in_config_folder(&Path::new(&config).join("retroarch")),
        },
    )
}
/// `defaults` gives the selected installation's own settings values for its
/// program path, if known.
fn discover_scope_in(
    env: &crate::emulator_environment::retroarch::DiscoveryEnvironment,
    profile: crate::emulator_environment::retroarch::ProfileRef,
    core: Option<&str>,
    defaults: impl FnOnce(
        &Path,
        &crate::emulator_environment::retroarch::RetroArchProfile,
    ) -> Option<settings_check::Defaults>,
) -> Result<Scope, String> {
    use crate::emulator_environment::retroarch::{ProfileKind, ProfileScope};
    let p = selected_profile(env, profile)?;
    let configuration = &p.config_file.path;
    if configuration.lossy {
        return Err("Lossy configuration path refused".into());
    }
    let save_path = explicit_saves(&p)?;
    let stamp = at_save_folder(&save_path, |save_path| {
        let save_directory = open_directory(save_path, false)?;
        Ok(Stamp::from_metadata(
            &save_directory.metadata().map_err(|e| e.to_string())?,
        ))
    })?;
    // The program that runs: a native RetroArch's own executable, or the
    // installed program of the user's Flatpak RetroArch (what its sandbox
    // runs as `/app/bin/retroarch`), never the `flatpak` program.
    let exe: PathBuf = match (profile.profile_kind, profile.scope) {
        (ProfileKind::Flatpak, ProfileScope::User) if p.evidence.flatpak_metadata_found => {
            flatpak_program_path(&env.user_flatpak_root)?
        }
        (ProfileKind::Flatpak, _) => {
            return Err("The selected Flatpak RetroArch is not observed".into());
        }
        _ => {
            let [exe] = p.evidence.executables.as_slice() else {
                return Err("Selected native executable is unavailable or ambiguous".into());
            };
            if exe.lossy {
                return Err("Lossy selected installation path refused".into());
            }
            exe.display.clone().into()
        }
    };
    // Exactly one installed core of a kind, with a path that can be named,
    // as the file it really is (see [`real_core`]).
    let only = |stem: &str| -> Option<PathBuf> {
        let mut found = p.cores.iter().filter(|c| c.core_stem == stem);
        match (found.next(), found.next()) {
            (Some(core), None) if !core.full_path.lossy => {
                real_core(Path::new(&core.full_path.display)).ok()
            }
            _ => None,
        }
    };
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
    let defaults = defaults(&exe, &p);
    // RetroArch reads `~/` against the HOME it is started with: this one.
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute());
    let effective_settings = capture::read_up_to(&configuration_file, MAX_FILE)
        .ok()
        .filter(|bytes| sha(bytes) == configuration_object.sha256)
        .and_then(|bytes| settings_check::effective(&bytes, home.as_deref(), defaults.as_ref()));
    let scope = Scope {
        selected_executable: exe,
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
    let saves = at_save_folder(&scope.saves, |saves| {
        check_components(saves)?;
        fs::canonicalize(saves).map_err(|e| e.to_string())
    })?;
    Ok(Scope { saves, ..scope })
}
#[cfg(test)]
mod tests;

/// The wording a save's origin is shown in. Records written before the
/// wording was settled say "verified cartridge"; a file's checksum confirmed
/// for tracking is not a catalogue verification, so every record reads the
/// same: "game file confirmed" (catalogue verified and name hint only are
/// separate statements about a game's identity).
pub fn plain_origin_explanation(text: &str) -> String {
    text.replace(
        "this verified cartridge's SRAM",
        "this confirmed game file's SRAM",
    )
}

#[cfg(test)]
mod wording_tests {
    use super::plain_origin_explanation;

    #[test]
    fn a_record_never_calls_a_checked_file_a_verified_game() {
        let old = "Blue observed this verified cartridge's SRAM being written to this file. These exact bytes are linked to that session.";
        let shown = plain_origin_explanation(old);
        assert!(shown.starts_with("Blue observed this confirmed game file's SRAM"));
        assert!(!shown.contains("verified"));
        // New wording and unrelated text pass through unchanged.
        assert_eq!(plain_origin_explanation(&shown), shown);
        assert_eq!(
            plain_origin_explanation("You confirmed it."),
            "You confirmed it."
        );
    }
}
