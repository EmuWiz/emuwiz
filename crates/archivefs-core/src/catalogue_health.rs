//! Catalogue presence is separate from mount health and game identity.
//! Reports are read-only; move candidates never authorize relinking.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
mod nested_area;
mod path_probe;
pub use crate::database::forget_missing::{
    DuplicateProof, FORGET_PLAN_STALE, ForgetEvidence, ForgetMissingCounts, ForgetMissingEntry,
    ForgetMissingPlan, ForgetMissingReceiptSummary, ForgetMissingResult, MissingClassification,
    RelatedRows, ReplacedBy, list_undoable_forget_missing_receipts, proven_duplicates,
};
pub use crate::database::{LossPlace, SuddenLoss};
pub use nested_area::StableAreaIdentity;
pub(crate) use nested_area::is_supported_area_filesystem;
pub(crate) use nested_area::unescape_mount_field;

/// True when `path` is a folder on a FUSE filesystem (a mounted pack).
/// Anything unreadable is not.
pub(crate) fn directory_is_fuse(path: &std::path::Path) -> bool {
    path_probe::directory_filesystem_type(path).is_ok_and(is_supported_area_filesystem)
}
pub(crate) use nested_area::{
    FullLook, LiveArea, NestedBoundaryRecord, open_area, stable_identity,
};
pub(crate) use path_probe::{
    BoundRoot, LINKED_ROOT_BUDGET, NestedState, directory_filesystem_type, directory_mount,
    filesystem, mount_ids_are_unique,
};
#[cfg(test)]
pub(crate) use path_probe::{TEST_FILESYSTEM_ID, test_mounts};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::database::{Database, PersistedArchive};
use crate::emulator_environment::FsProbe;
use crate::launch::CanonicalIdentityStatus;

/// Accepted root/volume fingerprint, not a game-content identity. Different
/// filesystem IDs cannot inherit a source's destructive scan authority even
/// if a reused device number and inode happen to collide.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRootBinding {
    pub device: u64,
    pub inode: u64,
    pub filesystem_type: i64,
    pub filesystem_id: Vec<u8>,
}
/// What became of the saved checks of a folder's games when the folder was
/// confirmed on a drive with another device number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedChecks {
    /// None named the old number, or it is the same number.
    None,
    /// So many games keep theirs through this confirmation (not those an
    /// interrupted one had done): it is proven to be the same drive.
    Kept(usize),
    /// The same, but some records could not be read and stay as they are.
    KeptReadable { games: usize, unreadable: usize },
    /// Nothing proves that it is the same drive.
    DriveNotProven,
    /// No space for the safety copy.
    NoSpace,
    /// The safety copy could not be made.
    NotCopied,
    /// The copy of an interrupted change cannot be read. It is left as it is.
    DamagedCopy(PathBuf),
}

/// The filesystem id Linux gives a filesystem without an identity of its own
/// (FAT, exFAT, older XFS): the kernel's encoding of the device number.
pub(crate) fn device_number_as_filesystem_id(device: u64) -> u64 {
    let major = ((device >> 8) & 0xfff) | ((device >> 32) & !0xfff);
    let minor = (device & 0xff) | ((device >> 12) & !0xff);
    (minor & 0xff) | (major << 8) | ((minor & !0xff) << 12)
}

/// Whether the filesystem id `id`, seen on `device`, is the filesystem's own.
/// None at all, or only the device number again, tells no drive from another.
pub(crate) fn own_filesystem_id(device: u64, id: &[u8]) -> bool {
    let number = device_number_as_filesystem_id(device);
    // Two 32-bit halves, the low one first.
    let halves = [number as u32, (number >> 32) as u32].map(u32::to_ne_bytes);
    id.iter().any(|byte| *byte != 0) && id != halves.concat()
}

impl SourceRootBinding {
    /// The same filesystem and folder. A disk's device number may change with a
    /// restart; its own identity does not.
    pub fn same_storage(&self, other: &Self) -> bool {
        self == other
            || (own_filesystem_id(self.device, &self.filesystem_id)
                && own_filesystem_id(other.device, &other.filesystem_id)
                && (self.inode, self.filesystem_type, &self.filesystem_id)
                    == (other.inode, other.filesystem_type, &other.filesystem_id))
    }
    /// Whether `now` is on the filesystem recorded here, whatever the folder.
    /// `None` when that cannot be told: only ext keeps an identity of its own
    /// through a restart, others number themselves by device or not at all.
    pub(crate) fn same_filesystem(&self, now: &Self) -> Option<bool> {
        const EXT: i64 = 0xef53;
        if self.filesystem_type != now.filesystem_type {
            return Some(false);
        }
        let named = self.filesystem_id.iter().any(|byte| *byte != 0);
        if self.filesystem_id == now.filesystem_id && (named || self.device == now.device) {
            return Some(true);
        }
        (named && self.filesystem_type == EXT).then_some(false)
    }
    pub fn inspect(path: &Path) -> Option<Self> {
        BoundRoot::open(path).map(|root| root.binding)
    }
}

impl SourceRootBinding {
    /// A plain-language name for the filesystem type, for review screens only.
    /// Unknown types are shown as their hexadecimal magic number.
    pub fn filesystem_name(&self) -> String {
        match self.filesystem_type as u64 & 0xffff_ffff {
            0xef53 => "ext2/3/4".into(),
            0x9123_683e => "btrfs".into(),
            0x5846_5342 => "XFS".into(),
            0x2011_bab0 => "exFAT".into(),
            0x4d44 => "FAT/VFAT".into(),
            0x5346_544e | 0x7366_746e => "NTFS".into(),
            0x6969 => "NFS".into(),
            0xff53_4d42 | 0xfe53_4d42 => "SMB/CIFS".into(),
            0x6573_5546 => "FUSE".into(),
            0x0102_1994 => "tmpfs".into(),
            0x482b => "HFS+".into(),
            0x3153_464a => "JFS".into(),
            other => format!("type 0x{other:x}"),
        }
    }

    /// Short filesystem identifier for comparing two reviews by eye.
    pub fn filesystem_id_hex(&self) -> String {
        self.filesystem_id
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// Why a source's catalogue authority is blocked until a person reviews it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RebindReason {
    /// The source was scanned before storage continuity was tracked, so it has
    /// never been bound. Upgrading never binds it automatically.
    NeverBound,
    /// The folder exists but is on different storage than the one reviewed.
    BackingChanged,
}

impl RebindReason {
    /// Why a scan stopped at this folder, for the player. Every place that
    /// shows it also offers the check itself.
    pub fn scan_stopped_text(self) -> &'static str {
        match self {
            Self::NeverBound => {
                "EmuWiz has not noted yet which drive this folder is on. Check it once and continue."
            }
            Self::BackingChanged => {
                "This folder is now on a different drive, or it was replaced. Check it and continue."
            }
        }
    }

    /// The reason behind a saved scan message, if that is what it says.
    pub fn from_scan_stopped_text(text: &str) -> Option<Self> {
        [Self::NeverBound, Self::BackingChanged]
            .into_iter()
            .find(|reason| text == reason.scan_stopped_text())
    }
}

/// Source-level catalogue state, from the backend only. A source can establish
/// new Missing evidence only when it is [`SourceHealthState::Healthy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceHealthState {
    /// Bound, reachable, and its latest scan for this generation was complete.
    Healthy,
    /// Bound (or brand new) but no scan has covered the current generation.
    NeedsScan,
    PartialScan,
    /// Scanned, but coverage cannot be trusted (failed scan, unproven nested
    /// mount, or an unfinished one).
    CoverageIncomplete,
    SourceUnavailable,
    RebindRequired,
    /// The source's role keeps it out of game scanning.
    NotGameScanned,
}

impl SourceHealthState {
    pub fn can_establish_missing(self) -> bool {
        self == Self::Healthy
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceHealth {
    pub source_id: i64,
    pub path: PathBuf,
    pub state: SourceHealthState,
    /// Set exactly when `state` is `RebindRequired`.
    pub rebind: Option<RebindReason>,
    /// Accepted binding generation; 0 means the source has never been bound.
    pub generation: i64,
    pub detail: Option<String>,
}

/// Everything a person needs to decide whether a folder is still the storage
/// they reviewed before. Produced read-only. Confirming it re-checks every
/// field; any change means the review is out of date and must be repeated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRebindReview {
    pub source_id: i64,
    pub path: PathBuf,
    /// The accepted generation this review was made against (0 = never bound).
    pub generation: i64,
    /// What the source was bound to, if it was ever bound.
    pub recorded: Option<SourceRootBinding>,
    /// What the folder is on right now.
    pub current: SourceRootBinding,
    pub reason: RebindReason,
    pub archive_count: i64,
    /// How many of the games listed as present were looked for in the folder
    /// as it is now (a spread sample of a large folder), and how many were
    /// there. Tells an empty or wrong drive before it is accepted.
    pub games_looked_for: usize,
    pub games_found: usize,
    pub last_successful_scan_at: Option<String>,
    /// The catalogue epoch the review was made at. Confirming re-reads it: any
    /// authority-relevant write since (a source removed and re-added, a role
    /// change, another rebind, a scan) means the review is out of date.
    pub epoch: i64,
}

impl SourceRebindReview {
    /// Most of the known games are not in the folder as it is now: a search
    /// would list them as missing, so the player is told before saying yes.
    pub fn most_games_absent(&self) -> bool {
        self.games_looked_for > 0 && self.games_found * 2 < self.games_looked_for
    }

    /// Everything the player was shown is as it was; only the library was
    /// written to in between.
    pub(crate) fn says_the_same_as(&self, other: &Self) -> bool {
        *self
            == Self {
                epoch: self.epoch,
                ..other.clone()
            }
    }
}

/// Prefix of every refusal caused by a source that changed after review.
pub const REBIND_REVIEW_AGAIN: &str = "the source changed since it was reviewed; review it again";

/// Ends an error of a confirmation that had already carried saved checks over
/// to the drive's new number; the number of games follows.
pub const CHECKS_CARRIED_OVER: &str =
    "Games whose saved checks were already carried over to the drive's new number: ";

/// A nested mount root exactly as the scan walker saw it. Recording it as the
/// accepted boundary requires the same mount to still be there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedBoundaryObservation {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
    pub mount_id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanCoverageState {
    Complete,
    Partial,
    Unavailable,
    Failed,
    Skipped,
    Removed,
    NotAttempted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceScanCoverage {
    pub source_id: i64,
    pub root_identity: Option<(u64, u64)>,
    pub root: PathBuf,
    pub state: ScanCoverageState,
    /// Intentionally excluded nested configured sources. They have their own
    /// coverage records and cannot be reconciled through their parent.
    pub excluded_roots: Vec<PathBuf>,
    pub diagnostic: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogueHealth {
    PresentVerified,
    PresentNotVerified,
    PossiblyMoved,
    Missing,
    OrphanedSource,
    NotChecked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathObservation {
    pub probe: FsProbe,
    pub size: Option<u64>,
    pub modified: Option<i64>,
    pub(crate) binding: Vec<(u64, u64)>,
    pub(crate) modified_ns: Option<i64>,
}

/// Why a folder's storage cannot be relied on now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderState {
    /// The recorded drive or mount is not there: nothing is at the folder, or
    /// only the empty place where it is mounted, and that is on other storage.
    Away,
    /// It did not answer in time.
    NotResponding,
    /// It did not answer in time while EmuWiz's own background reading was
    /// using it: nothing is known, and it is looked at again.
    Busy,
    /// Something is there, but nothing shows it is the storage the library
    /// recorded.
    NotConfirmed,
    /// The recorded storage is there and the folder is not: moved or deleted.
    FolderGone,
    /// The folder is there, on the recorded storage, with nothing in it.
    FolderEmpty,
    /// Nothing is there, and nothing shows whether the storage is away or the
    /// files are gone.
    Uncertain,
    /// The folder is there, but EmuWiz is not allowed to read it.
    NoPermission,
}

impl FolderState {
    /// The storage itself is away or not answering.
    pub fn is_away(self) -> bool {
        matches!(self, Self::Away | Self::NotResponding)
    }

    /// No game in it can be reached now. Says nothing about whether the files
    /// are gone ([`crate::storage_state::StorageState::confirmed_gone`]).
    pub fn cannot_be_reached(self) -> bool {
        !matches!(self, Self::NotConfirmed | Self::Busy)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderFinding {
    pub folder: PathBuf,
    pub state: FolderState,
}

/// The finding that counts for `path`, by its place in `findings`: away wins
/// over the others, and not confirmed over none.
pub fn finding_at(path: &Path, findings: &[FolderFinding]) -> Option<(usize, FolderState)> {
    let above = findings.iter().enumerate();
    above
        .filter(|(_, finding)| path.starts_with(&finding.folder))
        .map(|(index, finding)| (index, finding.state))
        .min_by_key(|(_, state)| match state {
            FolderState::Away | FolderState::NotResponding => 0,
            FolderState::Uncertain | FolderState::NoPermission => 1,
            FolderState::FolderGone | FolderState::FolderEmpty => 2,
            FolderState::NotConfirmed | FolderState::Busy => 3,
        })
}

/// Whether a scan's Missing mark on a game in storage of this state (`None`:
/// nothing is wrong with it) says that the file is gone. While its storage is
/// away, or not shown to be the recorded one, nobody can know.
pub fn missing_is_known(state: Option<FolderState>) -> bool {
    matches!(
        state,
        None | Some(FolderState::FolderGone | FolderState::FolderEmpty)
    )
}

/// [`storage_findings`]; when they cannot be read, no storage is confirmed.
pub fn storage_findings_or_unconfirmed(
    database: &Database,
    gate: &crate::bounded_paths::PathGate,
) -> Vec<FolderFinding> {
    storage_findings(database, gate).unwrap_or_else(|_| {
        vec![FolderFinding {
            folder: "/".into(),
            state: FolderState::NotConfirmed,
        }]
    })
}

/// What a look that was not answered in time says: not answering, unless our
/// own background reading is using that very storage just now (then it is
/// busy, and nothing is concluded).
fn no_answer(folder: &Path) -> FolderState {
    if crate::drive_gate::reading_under(folder) {
        FolderState::Busy
    } else {
        FolderState::NotResponding
    }
}

fn is_empty_folder(path: &Path) -> bool {
    crate::bounded_paths::holds_nothing(path).unwrap_or(false)
}

/// What the storage that is there now says about a folder with nothing in it.
/// An empty or absent folder alone never means its storage is disconnected:
/// that takes a recorded filesystem which is not the one there now.
fn nothing_there(
    recorded: Option<&SourceRootBinding>,
    now: &SourceRootBinding,
    on_recorded_storage: FolderState,
) -> FolderState {
    match recorded.and_then(|recorded| recorded.same_filesystem(now)) {
        Some(true) => on_recorded_storage,
        Some(false) => FolderState::Away,
        None => FolderState::Uncertain,
    }
}

/// A source folder as it is now. Its root is open only where there is
/// something to look at inside it.
/// Every source root [`look_at_source`] was asked about, for tests that
/// count how often a path walks over the sources.
#[cfg(test)]
pub(crate) static SOURCES_LOOKED_AT: std::sync::Mutex<Vec<PathBuf>> =
    std::sync::Mutex::new(Vec::new());

pub(crate) fn look_at_source(
    path: &Path,
    recorded: Option<&SourceRootBinding>,
) -> (Option<path_probe::BoundRoot>, Option<FolderState>) {
    #[cfg(test)]
    if let Ok(mut looked) = SOURCES_LOOKED_AT.lock() {
        looked.push(path.to_path_buf());
    }
    let root = match path_probe::BoundRoot::try_open(path) {
        Ok(root) => root,
        Err(error) => return (None, Some(folder_not_open(path, recorded, &error))),
    };
    let empty = match crate::bounded_paths::holds_nothing(path) {
        Ok(empty) => empty,
        Err(error) => return (None, Some(unreadable(&error))),
    };
    let same = recorded.is_some_and(|recorded| root.binding.same_storage(recorded));
    match (same, empty) {
        (true, false) => (Some(root), None),
        (true, true) => (Some(root), Some(FolderState::FolderEmpty)),
        (false, false) => (Some(root), Some(FolderState::NotConfirmed)),
        (false, true) => {
            let state = nothing_there(recorded, &root.binding, FolderState::FolderEmpty);
            (None, Some(state))
        }
    }
}

fn folder_not_open(
    path: &Path,
    recorded: Option<&SourceRootBinding>,
    error: &std::io::Error,
) -> FolderState {
    if error.kind() != std::io::ErrorKind::NotFound {
        // Something is there that is not a plain folder, such as a link.
        return match crate::bounded_paths::holds_nothing(path) {
            Ok(false) => FolderState::NotConfirmed,
            Ok(true) => FolderState::Uncertain,
            Err(_) => unreadable(error),
        };
    }
    // The nearest folder that is there tells which storage is there.
    for parent in path.ancestors().skip(1) {
        match path_probe::BoundRoot::try_open(parent) {
            Ok(there) => return nothing_there(recorded, &there.binding, FolderState::FolderGone),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return unreadable(&error),
        }
    }
    FolderState::Uncertain
}

/// A mount that lost its storage says so, and a refusal of permission says
/// that; any other refusal tells nothing.
fn unreadable(error: &std::io::Error) -> FolderState {
    match error.raw_os_error() {
        Some(
            libc::ENOTCONN
            | libc::ESTALE
            | libc::EIO
            | libc::ENODEV
            | libc::ENXIO
            | libc::EHOSTDOWN
            | libc::EHOSTUNREACH
            | libc::ETIMEDOUT,
        ) => FolderState::Away,
        Some(libc::EACCES | libc::EPERM) => FolderState::NoPermission,
        _ => FolderState::Uncertain,
    }
}

/// Sources, and remembered mounts inside them, whose storage is away or cannot
/// be shown to be the recorded one now. A saved Missing mark beneath one is not
/// confirmed now. Read-only; storage that does not answer is not waited for.
///
/// A followed folder link that leads to an empty or another place, and a folder
/// that lost most of its games at once, are such storage too.
pub fn storage_findings(
    database: &Database,
    gate: &crate::bounded_paths::PathGate,
) -> Result<Vec<FolderFinding>> {
    let mut found = Vec::new();
    // Source folders whose storage is the recorded storage, with the folder
    // there and holding files: a game that vanished from one of them was
    // deleted or moved, not left on a disk that is away.
    let mut proven_roots: Vec<PathBuf> = Vec::new();
    for source in database.initial_scan_coverage(&[])? {
        if source.state == ScanCoverageState::Removed {
            continue;
        }
        let bound = database
            .catalogue_source_binding(source.source_id)?
            .and_then(|(json, _)| serde_json::from_str::<SourceRootBinding>(&json).ok());
        let path = source.root.clone();
        let (root, state) = gate
            .ask(&source.root, move || {
                let (root, state) = look_at_source(&path, bound.as_ref());
                (root.map(std::sync::Arc::new), state)
            })
            .unwrap_or((None, Some(no_answer(&source.root))));
        if let Some(state) = state {
            let folder = source.root.clone();
            found.push(FolderFinding { folder, state });
        } else if root.is_some() {
            proven_roots.push(source.root.clone());
        }
        let Some(root) = root else { continue };
        for (folder, state) in database.linked_folder_states(&source.root, gate) {
            found.push(FolderFinding { folder, state });
        }
        for (folder, state) in nested_mount_states(database, source.source_id, &root, gate)? {
            if let Err(state) = state {
                found.push(FolderFinding { folder, state });
            }
        }
    }
    // Which folders lost games is all this needs; their place (connected or
    // not) is the Missing page's wording, and looking at it would go over
    // every source a second time.
    for loss in database.sudden_losses_without_places()? {
        if found.iter().any(|known| known.folder == loss.folder) {
            continue;
        }
        // Most of a folder's games went missing at once. On storage that is
        // provably the recorded one, with nothing else known about this
        // folder, that is files deleted or moved: the games are Missing, not
        // "not available now". Whether cleanup may be offered is a separate
        // gate (`confirm_games_gone`) that this does not touch.
        let related = found.iter().any(|known| {
            known.folder.starts_with(&loss.folder) || loss.folder.starts_with(&known.folder)
        });
        if !related
            && proven_roots
                .iter()
                .any(|root| loss.folder.starts_with(root))
        {
            continue;
        }
        found.push(FolderFinding {
            folder: loss.folder,
            state: FolderState::NotConfirmed,
        });
    }
    Ok(found)
}

/// Each mount remembered beneath a source whose own storage is proven: the
/// device it has now when it is the remembered mount, else what is there.
/// A mount with no identity recorded is never taken as proven.
pub(crate) fn nested_mount_states(
    database: &Database,
    source: i64,
    root: &std::sync::Arc<path_probe::BoundRoot>,
    gate: &crate::bounded_paths::PathGate,
) -> Result<Vec<(PathBuf, std::result::Result<u64, FolderState>)>> {
    let mut states = Vec::new();
    for (folder, expected) in database.remembered_nested_mounts(source, root)? {
        let (root, path) = (root.clone(), folder.clone());
        let state = gate.ask(&folder, move || match root.nested_state(&path) {
            Ok(state) if state.is_mount_root() => {
                if same_nested_mount(expected.as_ref(), &state.binding) {
                    Ok(state.binding.device)
                } else {
                    Err(FolderState::NotConfirmed)
                }
            }
            Ok(_) if !is_empty_folder(&path) => Err(FolderState::NotConfirmed),
            Ok(_) | Err(_) => Err(FolderState::Away),
        });
        let silent = no_answer(&folder);
        states.push((folder, state.unwrap_or(Err(silent))));
    }
    Ok(states)
}

/// Whether the mount found at a remembered nested-mount place is the one
/// remembered. A FUSE mount (a ratarmount archive view) is numbered anew by
/// the kernel every time it starts, so its device number says nothing across
/// a restart; the same kind of filesystem with the same root inode, at the
/// same place, is the same mount. Display only: it never grants a scan
/// anything.
fn same_nested_mount(expected: Option<&SourceRootBinding>, now: &SourceRootBinding) -> bool {
    let Some(expected) = expected else {
        return false;
    };
    expected == now
        || expected.same_storage(now)
        || (is_supported_area_filesystem(now.filesystem_type)
            && (expected.filesystem_type, expected.inode) == (now.filesystem_type, now.inode))
}

pub(crate) fn source_root_identity(path: &Path) -> Option<(u64, u64)> {
    let observed = observe_path(path, true);
    observed
        .is_present()
        .then(|| observed.binding.last().copied())
        .flatten()
}

pub(crate) fn observe_path(path: &Path, directory: bool) -> PathObservation {
    path_probe::probe(path, directory)
}

pub(crate) fn observe_owned(
    root: &Path,
    identity: Option<(u64, u64)>,
    path: &Path,
    directory: bool,
) -> PathObservation {
    let Some(bound) = path_probe::BoundRoot::open(root) else {
        return path_probe::unsafe_observation();
    };
    if Some(bound.identity) != identity {
        return path_probe::unsafe_observation();
    }
    bound.probe(path, directory)
}

/// A library row reached through library links: a file link, or a game
/// inside a followed folder link. Every link on the way is checked by
/// [`path_probe::BoundRoot::probe_row`] (the link object reached with the strict
/// owned lookup, remote storage only through the resolver's checks) and the
/// real object must be the expected kind.
/// `nested`: `root` is a nested mount inside a game folder, not the game
/// folder itself.
pub(crate) fn owned_link_row(
    root: &Path,
    identity: Option<(u64, u64)>,
    path: &Path,
    directory: bool,
    nested: bool,
) -> bool {
    if !path.starts_with(root) || path == root {
        return false;
    }
    let Some(mut bound) = path_probe::BoundRoot::open(root) else {
        return false;
    };
    if Some(bound.identity) != identity {
        return false;
    }
    if nested {
        bound = bound.nested_mount();
    }
    let mut links = crate::scan_links::LinkResolver::live(None);
    links.trust_mount_of(root);
    bound.probe_row(path, directory, &mut links).is_present()
}

impl PathObservation {
    /// The fail-closed observation: unknown, never evidence of absence.
    pub(crate) fn unsafe_observation() -> Self {
        path_probe::unsafe_observation()
    }

    pub fn is_present(&self) -> bool {
        matches!(self.probe, FsProbe::PresentFile | FsProbe::PresentDirectory)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveEvidence {
    BasenameOnly,
    BasenameAndSize,
    /// Historical exact-file SHA-256 equals a freshly hashed candidate.
    /// Still a review candidate; the path is never rewritten here.
    VerifiedSha256,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveCandidate {
    pub archive_id: i64,
    pub path: PathBuf,
    pub evidence: MoveEvidence,
    pub basename_exact: bool,
    pub same_platform: bool,
    pub same_source: bool,
    pub same_relative_path: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueHealthRow {
    pub archive: PersistedArchive,
    pub observation: PathObservation,
    pub health: CatalogueHealth,
    pub move_candidates: Vec<MoveCandidate>,
    /// Bounded review detail; does not discard the existence/ambiguity of a group.
    pub move_candidates_truncated: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CatalogueHealthCounts {
    pub total: usize,
    pub present_stale_flag: usize,
    pub present_clean: usize,
    pub present_verified: usize,
    pub present_not_verified: usize,
    pub possibly_moved: usize,
    pub missing: usize,
    pub orphaned_source: usize,
    pub not_checked: usize,
    /// Cross-cutting counts include absent orphaned rows too.
    pub rows_with_move_candidates: usize,
    pub ambiguous_move_candidates: usize,
    pub strong_move_candidates: usize,
    pub rows_would_change: usize,
    pub rows_left_untouched: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueHealthReport {
    pub counts: CatalogueHealthCounts,
    pub rows: Vec<CatalogueHealthRow>,
    /// Source-level continuity findings that qualify the row classifications.
    pub diagnostics: Vec<String>,
    pub(crate) database_path: PathBuf,
    pub(crate) epoch: Option<i64>,
    pub(crate) sources: Vec<SourceScanCoverage>,
    pub(crate) source_bindings: HashMap<i64, SourceRootBinding>,
    pub(crate) configured_roots: Vec<PathBuf>,
}

fn name_key(name: &std::ffi::OsStr) -> Vec<u8> {
    name.as_encoded_bytes()
        .iter()
        .map(u8::to_ascii_lowercase)
        .collect()
}

fn sha256(root: &path_probe::BoundRoot, path: &Path, expected: &PathObservation) -> Option<String> {
    let mut file = root.read_file(path, expected)?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut hash = Sha256::new();
    let mut bytes = [0u8; 65536];
    let mut total = 0u64;
    let expected_size = expected.size?;
    loop {
        let n = file.read(&mut bytes).ok()?;
        if n == 0 {
            break;
        }
        total = total.checked_add(n as u64)?;
        if total > expected_size {
            return None;
        }
        hash.update(&bytes[..n]);
    }
    (total == expected_size && root.probe(path, false) == *expected)
        .then(|| hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub(crate) fn validate_source_ownership(roots: &[PathBuf]) -> Result<()> {
    crate::validate_configured_source_roots(roots)?;
    let mut seen = std::collections::HashSet::new();
    for root in roots {
        if let Some(binding) = SourceRootBinding::inspect(root)
            && !seen.insert((
                binding.device,
                binding.inode,
                binding.filesystem_type,
                binding.filesystem_id,
            ))
        {
            return Err(crate::ArchiveFsError::Config(
                "duplicate source namespace through filesystem alias".into(),
            ));
        }
    }
    Ok(())
}

/// So many records are looked for between two answers on how far it is.
const TELL_EVERY: usize = 256;

/// Index only observed catalogue paths, once. No per-row directory walks and
/// no hashing unless a historical SHA-256 can actually confirm a candidate.
/// `Missing` means the recorded path is absent with no indexed candidate,
/// not that every possible storage device has been searched.
pub fn preview_catalogue_health(
    database: &Database,
    configured_roots: &[PathBuf],
) -> Result<CatalogueHealthReport> {
    preview_catalogue_health_told(database, configured_roots, &mut |_, _| Ok(()))
}

/// [`preview_catalogue_health`] that says how many of the records it has
/// looked for (so many, of so many). An error from `tell` ends it.
pub(crate) fn preview_catalogue_health_told(
    database: &Database,
    configured_roots: &[PathBuf],
    tell: &mut dyn FnMut(usize, usize) -> Result<()>,
) -> Result<CatalogueHealthReport> {
    validate_source_ownership(configured_roots)?;
    let epoch = database.catalogue_health_epoch()?;
    let archives = database.load_archives()?;
    let mut sources = database.initial_scan_coverage(&[])?;
    for source in &mut sources {
        source.root_identity = source_root_identity(&source.root);
        if let Some((binding, _)) = database.catalogue_source_binding(source.source_id)?
            && SourceRootBinding::inspect(&source.root)
                .and_then(|r| serde_json::to_string(&r).ok())
                .as_deref()
                != Some(binding.as_str())
        {
            source.root_identity = None;
        }
        source.excluded_roots = configured_roots
            .iter()
            .filter(|r| *r != &source.root && r.starts_with(&source.root))
            .cloned()
            .collect();
    }
    let hashes = database.catalogue_archive_hashes()?;
    let bound_roots: HashMap<_, _> = sources
        .iter()
        .filter_map(|s| {
            let root = path_probe::BoundRoot::open(&s.root)?;
            (Some(root.identity) == s.root_identity).then_some((s.source_id, root))
        })
        .collect();
    // Remembered nested mounts that are gone or replaced make everything
    // beneath them unprovable: report that as NotChecked, exactly as the scan
    // refuses to write Missing evidence there, and say why.
    let mut diagnostics = Vec::new();
    let mut unproven_prefixes = HashMap::<i64, Vec<PathBuf>>::new();
    for source in &mut sources {
        if let Some(root) = bound_roots.get(&source.source_id) {
            let unproven = database.preview_unproven_nested_boundaries(source.source_id, root)?;
            if unproven.is_empty() {
                continue;
            }
            let detail = unproven
                .iter()
                .map(|(path, reason)| {
                    format!("nested filesystem boundary {} ({reason})", path.display())
                })
                .collect::<Vec<_>>()
                .join("; ");
            diagnostics.push(format!(
                "{detail} is not proven continuous; entries beneath it are not checked"
            ));
            source.state = ScanCoverageState::Partial;
            source.diagnostic = Some(detail);
            unproven_prefixes.insert(
                source.source_id,
                unproven.into_iter().map(|(path, _)| path).collect(),
            );
        }
    }
    let source_state: HashMap<_, _> = sources
        .iter()
        .map(|s| {
            let configured = configured_roots.contains(&s.root);
            let available = configured
                && observe_path(&s.root, true).is_present()
                && fs::read_dir(&s.root).is_ok();
            (s.source_id, (configured, available))
        })
        .collect();
    let observe = |a: &crate::PersistedArchive| {
        let source = sources.iter().find(|s| s.source_id == a.source_folder_id);
        if source.is_some_and(|s| {
            s.excluded_roots
                .iter()
                .any(|r| a.absolute_path.starts_with(r))
        }) {
            return path_probe::unsafe_observation();
        }
        if unproven_prefixes
            .get(&a.source_folder_id)
            .is_some_and(|p| p.iter().any(|r| a.absolute_path.starts_with(r)))
        {
            return path_probe::unsafe_observation();
        }
        bound_roots
            .get(&a.source_folder_id)
            .map(|root| {
                // Strict on purpose: in this review a link (at the row
                // or above it) never proves a recorded game is present.
                // Linked games are confirmed by a scan, which reads them
                // through the link gate.
                root.probe(
                    &a.absolute_path,
                    crate::archive_kind_is_directory_item(&a.archive_kind),
                )
            })
            .unwrap_or_else(path_probe::unsafe_observation)
    };
    let mut observations = Vec::with_capacity(archives.len());
    for (at, archive) in archives.iter().enumerate() {
        if at % TELL_EVERY == 0 {
            tell(at, archives.len())?;
        }
        observations.push(observe(archive));
    }
    let invalid_sources: std::collections::HashSet<_> = bound_roots
        .iter()
        .filter(|(_, root)| !root.current())
        .map(|(id, _)| *id)
        .collect();
    for (archive, observation) in archives.iter().zip(&mut observations) {
        if invalid_sources.contains(&archive.source_folder_id) {
            *observation = path_probe::unsafe_observation();
        }
    }
    let mut by_name = HashMap::<_, Vec<usize>>::new();
    let mut by_hash = HashMap::<_, Vec<usize>>::new();
    for (i, a) in archives
        .iter()
        .enumerate()
        .filter(|(i, _)| observations[*i].is_present())
    {
        if let Some(name) = a.absolute_path.file_name() {
            by_name.entry(name_key(name)).or_default().push(i);
        }
        if let Some(hash) = hashes.get(&a.id) {
            by_hash.entry(hash.clone()).or_default().push(i);
        }
    }
    let group_ambiguous: HashMap<_, _> = by_name
        .iter()
        .map(|(name, indices)| {
            let first = indices.first().map(|i| &archives[*i].absolute_path);
            (
                name.clone(),
                indices
                    .iter()
                    .any(|i| Some(&archives[*i].absolute_path) != first),
            )
        })
        .collect();
    const MAX_MOVE_DETAILS: usize = 256;
    const HASH_BYTE_BUDGET: u64 = 256 * 1024 * 1024;
    let mut hash_bytes_remaining = HASH_BYTE_BUDGET;
    let mut hash_cache = HashMap::new();
    let mut counts = CatalogueHealthCounts::default();
    let mut rows = Vec::with_capacity(archives.len());
    for (i, archive) in archives.iter().enumerate() {
        let observation = &observations[i];
        let mut candidates = BTreeMap::new();
        let mut truncated = false;
        if observation.probe == FsProbe::Missing {
            if let Some(indices) = archive
                .absolute_path
                .file_name()
                .and_then(|n| by_name.get(&name_key(n)))
            {
                truncated |= indices.len() > MAX_MOVE_DETAILS;
                for &j in indices.iter().take(MAX_MOVE_DETAILS) {
                    candidates.insert(
                        j,
                        if archive.size_bytes.is_some()
                            && archive.size_bytes == observations[j].size
                        {
                            MoveEvidence::BasenameAndSize
                        } else {
                            MoveEvidence::BasenameOnly
                        },
                    );
                }
            }
            if let Some(expected) = hashes.get(&archive.id) {
                let mut indices: Vec<_> = candidates.keys().copied().collect();
                if let Some(group) = by_hash.get(expected) {
                    truncated |= group.len() > MAX_MOVE_DETAILS;
                    indices.extend(group.iter().take(MAX_MOVE_DETAILS).copied());
                }
                indices.sort_unstable();
                indices.dedup();
                for j in indices {
                    if observations[j].probe != FsProbe::PresentFile
                        || archive
                            .size_bytes
                            .is_some_and(|size| observations[j].size != Some(size))
                    {
                        continue;
                    }
                    let actual = hash_cache
                        .entry(archives[j].absolute_path.clone())
                        .or_insert_with(|| {
                            let size = observations[j].size?;
                            if size > hash_bytes_remaining {
                                return None;
                            }
                            hash_bytes_remaining -= size;
                            sha256(
                                bound_roots.get(&archives[j].source_folder_id)?,
                                &archives[j].absolute_path,
                                &observations[j],
                            )
                        });
                    if actual.as_ref() == Some(expected) {
                        candidates.insert(j, MoveEvidence::VerifiedSha256);
                    }
                }
            }
        }
        let move_candidates: Vec<_> = candidates
            .into_iter()
            .map(|(j, evidence)| MoveCandidate {
                archive_id: archives[j].id,
                path: archives[j].absolute_path.clone(),
                evidence,
                basename_exact: archive.absolute_path.file_name()
                    == archives[j].absolute_path.file_name(),
                same_platform: archive.platform.is_some()
                    && archive.platform == archives[j].platform,
                same_source: archive.source_folder_id == archives[j].source_folder_id,
                same_relative_path: archive.relative_path == archives[j].relative_path,
            })
            .collect();
        let source = source_state.get(&archive.source_folder_id);
        let health = if source.is_some_and(|(configured, _)| !configured) {
            CatalogueHealth::OrphanedSource
        } else if observation.is_present() {
            let fresh = archive.size_bytes == observation.size
                && archive.modified_time_unix_seconds == observation.modified;
            // A saved report counts only while the inspection behind it
            // completed: a `RetryAvailable` row keeps the report as history
            // but is not currently verified until a rescan finishes.
            let freshness =
                crate::launch::EvidenceFreshness::from_stored_health(&archive.last_known_health);
            let verified = fresh
                && archive.identity_report.as_ref().is_some_and(|r| {
                    matches!(
                        crate::launch::canonical_identity_for_saved_report(r, freshness).0,
                        CanonicalIdentityStatus::Resolved(_)
                    )
                });
            if verified {
                CatalogueHealth::PresentVerified
            } else {
                CatalogueHealth::PresentNotVerified
            }
        } else if observation.probe != FsProbe::Missing
            || !source.is_some_and(|(_, available)| *available)
        {
            CatalogueHealth::NotChecked
        } else if !move_candidates.is_empty() {
            CatalogueHealth::PossiblyMoved
        } else {
            CatalogueHealth::Missing
        };
        if observation.is_present() {
            if archive.last_verified_missing_at.is_some() {
                counts.present_stale_flag += 1;
            } else {
                counts.present_clean += 1;
            }
        }
        match health {
            CatalogueHealth::PresentVerified => counts.present_verified += 1,
            CatalogueHealth::PresentNotVerified => counts.present_not_verified += 1,
            CatalogueHealth::PossiblyMoved => counts.possibly_moved += 1,
            CatalogueHealth::Missing => counts.missing += 1,
            CatalogueHealth::OrphanedSource => counts.orphaned_source += 1,
            CatalogueHealth::NotChecked => counts.not_checked += 1,
        }
        counts.rows_with_move_candidates += usize::from(!move_candidates.is_empty());
        let unique_paths: std::collections::HashSet<_> =
            move_candidates.iter().map(|c| &c.path).collect();
        counts.ambiguous_move_candidates += usize::from(
            unique_paths.len() > 1
                || (observation.probe == FsProbe::Missing
                    && archive
                        .absolute_path
                        .file_name()
                        .and_then(|n| group_ambiguous.get(&name_key(n)))
                        .copied()
                        .unwrap_or(false)),
        );
        counts.strong_move_candidates += usize::from(
            move_candidates
                .iter()
                .any(|c| c.evidence == MoveEvidence::VerifiedSha256),
        );
        rows.push(CatalogueHealthRow {
            archive: archive.clone(),
            observation: observation.clone(),
            health,
            move_candidates,
            move_candidates_truncated: truncated,
        });
    }
    counts.total = rows.len();
    counts.rows_would_change = counts.present_stale_flag;
    counts.rows_left_untouched = counts.total - counts.rows_would_change;
    Ok(CatalogueHealthReport {
        counts,
        rows,
        diagnostics,
        database_path: database.path().to_path_buf(),
        epoch,
        source_bindings: bound_roots
            .into_iter()
            .map(|(id, root)| (id, root.binding))
            .collect(),
        sources,
        configured_roots: configured_roots.to_vec(),
    })
}

#[cfg(test)]
mod nested_mount_tests {
    use super::*;

    fn fuse(device: u64) -> SourceRootBinding {
        SourceRootBinding {
            device,
            inode: 1,
            filesystem_type: 0x6573_5546,
            filesystem_id: vec![0; 8],
        }
    }

    #[test]
    fn a_remounted_archive_view_is_the_same_mount_but_another_filesystem_is_not() {
        // The kernel numbers a FUSE mount anew each time it starts.
        assert!(same_nested_mount(Some(&fuse(110)), &fuse(232)));
        // Nothing remembered, another root inode, another kind of filesystem.
        assert!(!same_nested_mount(None, &fuse(232)));
        let mut other_root = fuse(232);
        other_root.inode = 2;
        assert!(!same_nested_mount(Some(&fuse(110)), &other_root));
        let mut disk = fuse(232);
        disk.filesystem_type = 0xef53;
        disk.filesystem_id = vec![1; 8];
        assert!(!same_nested_mount(Some(&fuse(110)), &disk));
        // A disk with an identity of its own is told by that identity.
        let mut recorded = disk.clone();
        recorded.device = 7;
        assert!(same_nested_mount(Some(&recorded), &disk));
        recorded.filesystem_id = vec![2; 8];
        assert!(!same_nested_mount(Some(&recorded), &disk));
    }
}

#[cfg(test)]
mod silence_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn silence_is_busy_only_while_our_own_reading_uses_that_storage() {
        let own = tempfile::tempdir().unwrap();
        let folder = own.path().to_path_buf();
        let file = tempfile::NamedTempFile::new_in(&folder).unwrap();
        assert_eq!(
            no_answer(&folder),
            FolderState::NotResponding,
            "nothing of ours reads there: a real silence says so"
        );
        let guard =
            crate::drive_gate::acquire(file.path(), &AtomicBool::new(false)).expect("a turn");
        assert_eq!(no_answer(&folder), FolderState::Busy);
        assert_eq!(
            no_answer(Path::new("/some-other-drive-we-do-not-read")),
            FolderState::NotResponding
        );
        drop(guard);
        assert_eq!(no_answer(&folder), FolderState::NotResponding);
        assert!(!FolderState::Busy.is_away(), "busy is never 'away'");
    }
}
