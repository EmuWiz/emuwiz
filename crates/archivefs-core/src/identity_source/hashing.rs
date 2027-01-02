//! Local hashing, for comparing against a provider's published checksums.
//!
//! RomM publishes CRC32, MD5 and SHA-1. To reach
//! [`ExternalVerification::ConfirmedExternal`](super::model::ExternalVerification::ConfirmedExternal)
//! EmuWiz has to compute the same thing over the same bytes and find it
//! agrees. That is the only reason this module exists, and it shapes every
//! decision in it.
//!
//! # Never automatic
//!
//! Hashing a library is expensive - a single Wii image is several gigabytes - so
//! nothing here runs during startup, during a scan, or during ordinary browsing.
//! A hash is computed when a person asks for verification, or lazily for one file
//! they are looking at. An import that has not verified anything reports
//! [`StrongExternal`](super::model::ExternalVerification::StrongExternal) at
//! best, which is honest, rather than pretending to a hash comparison that never
//! happened.
//!
//! # Bounded and cancellable
//!
//! Files are streamed in fixed chunks, so memory does not scale with file size,
//! and the cancellation flag is checked every chunk - which matters when the file
//! is 4 GB and the person has changed their mind.
//!
//! # Reads go through the shared policy
//!
//! Every byte comes from [`crate::safe_read::open_bounded_read`], so a symlinked
//! library works exactly as it does elsewhere and a target outside the configured
//! roots is refused. This module adds no policy of its own.
//!
//! # These are identifiers, not security
//!
//! MD5 and SHA-1 are used here to compare against numbers a provider published.
//! Nothing is authenticated with them and no security decision rests on them, so
//! their cryptographic weakness is irrelevant to this use.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use super::model::{ExternalHash, HashAlgorithm};
use crate::safe_read::{SafeReadRefusal, TrustedRoots, open_bounded_read};

/// How much is read at a time. Large enough to keep the syscall count sane,
/// small enough that memory is flat regardless of file size.
pub const HASH_CHUNK_BYTES: usize = 256 * 1024;

/// The largest file this will hash without being asked twice.
///
/// Not a safety bound - hashing is streamed - but a courtesy one: silently
/// reading 60 GB because a record pointed at it would be a surprise, so anything
/// above this is refused with a reason and left to an explicit request.
pub const MAX_AUTOMATIC_HASH_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// How large a file may be for one read of the whole of it.
///
/// Automatic work keeps [`MAX_AUTOMATIC_HASH_BYTES`]; a check the person asked
/// for reads a file of any size (it shows its progress and can be stopped).
/// Size is only ever a courtesy: the read is streamed in both cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HashAllowance {
    maximum: Option<u64>,
}

impl HashAllowance {
    /// For work nobody asked for at this moment.
    pub fn automatic() -> Self {
        Self {
            maximum: Some(MAX_AUTOMATIC_HASH_BYTES),
        }
    }

    /// For a check of exactly these games that the person asked for.
    pub fn asked() -> Self {
        Self { maximum: None }
    }

    /// The most it lets through, in bytes; `None` for any size.
    pub fn maximum(self) -> Option<u64> {
        self.maximum
    }

    /// Whether a file of this size may be read, or why not.
    pub fn permits(self, bytes: u64) -> Result<(), HashRefusal> {
        match self.maximum {
            Some(maximum) if bytes > maximum => Err(HashRefusal::TooLarge { bytes, maximum }),
            _ => Ok(()),
        }
    }
}

/// Why a hash could not be computed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "reason")]
pub enum HashRefusal {
    /// The bounded-read policy refused the file - outside the trusted roots, a
    /// broken symlink, a directory, a device.
    NotReadable {
        code: &'static str,
        detail: String,
    },
    TooLarge {
        bytes: u64,
        maximum: u64,
    },
    /// The file changed while it was being read, so the result would describe
    /// neither the old nor the new contents.
    ChangedWhileReading,
    ReadFailed {
        detail: String,
    },
    Cancelled,
}

impl HashRefusal {
    pub fn detail(&self) -> String {
        match self {
            Self::NotReadable { detail, .. } => detail.clone(),
            Self::TooLarge { bytes, maximum } => format!(
                "that file is {bytes} bytes, above the {maximum}-byte limit for automatic \
                 hashing; verify it explicitly if you want it hashed"
            ),
            Self::ChangedWhileReading => {
                "the file changed while it was being read, so no hash is reported".to_string()
            }
            Self::ReadFailed { detail } => format!("the file could not be read: {detail}"),
            Self::Cancelled => "hashing was cancelled".to_string(),
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::NotReadable { code, .. } => code,
            Self::TooLarge { .. } => "too_large",
            Self::ChangedWhileReading => "changed_while_reading",
            Self::ReadFailed { .. } => "read_failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// The identity of a file's contents, for cache invalidation.
///
/// Path, size and modification time - the same triple the rest of EmuWiz
/// already uses to decide whether a file it saw before is still the same file -
/// plus the observed object's device, inode and change time. Not a guarantee:
/// a same-size rewrite of the same inode within one kernel timestamp tick,
/// with its mtime restored, leaves all of these unchanged. So it is used
/// only to *invalidate*: a hash is discarded when any of these differs, never
/// trusted merely because they match a record from a different file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub path: PathBuf,
    pub size_bytes: u64,
    /// Modification time in whole seconds since the epoch, or `None` when the
    /// filesystem does not report one.
    pub modified_unix_seconds: Option<i64>,
    /// Which filesystem object was observed, and its change time. Path, size
    /// and whole-second mtime alone cannot tell a same-size replacement made
    /// in the same second (or a rewrite with a restored mtime) from the file
    /// that was hashed. `None` on records written before this field existed:
    /// such a record never equals a fresh observation, so it is re-hashed
    /// rather than trusted. Cost: FUSE/NFS mounts may assign a new device or
    /// inode number on every mount, so their cached hashes are recomputed
    /// after a remount; and where the filesystem synthesizes ctime from mtime
    /// (e.g. rclone), an in-place rewrite with a restored mtime stays
    /// undetectable whatever the delay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<FileObjectStamp>,
}

/// Device, inode and change/modification times (with nanoseconds) of one
/// observed object. The change time cannot be set directly, so a write,
/// replacement or timestamp restoration in a later timestamp tick changes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileObjectStamp {
    pub device: u64,
    pub inode: u64,
    pub changed_seconds: i64,
    pub changed_nanoseconds: i64,
    pub modified_nanoseconds: i64,
}

impl FileObjectStamp {
    fn of(metadata: &std::fs::Metadata) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some(Self {
                device: metadata.dev(),
                inode: metadata.ino(),
                changed_seconds: metadata.ctime(),
                changed_nanoseconds: metadata.ctime_nsec(),
                modified_nanoseconds: metadata.mtime_nsec(),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = metadata;
            None
        }
    }

    #[cfg(unix)]
    pub(crate) fn same_object(&self, metadata: &std::fs::Metadata) -> bool {
        use std::os::unix::fs::MetadataExt;
        self.device == metadata.dev() && self.inode == metadata.ino()
    }
}

impl FileFingerprint {
    /// Observes a file's current fingerprint. Metadata only - no read.
    pub fn observe(path: &Path) -> Option<Self> {
        let metadata = std::fs::symlink_metadata(path).ok()?;
        // A symlink's own metadata is not the target's, so the target is what is
        // fingerprinted; the read policy decides whether following it is allowed.
        let metadata = if metadata.file_type().is_symlink() {
            std::fs::metadata(path).ok()?
        } else {
            metadata
        };
        Self::from_metadata(path, &metadata)
    }

    fn from_metadata(path: &Path, metadata: &std::fs::Metadata) -> Option<Self> {
        if !metadata.is_file() {
            return None;
        }
        Some(Self {
            path: path.to_path_buf(),
            size_bytes: metadata.len(),
            modified_unix_seconds: metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_secs() as i64),
            object: FileObjectStamp::of(metadata),
        })
    }

    /// Whether `file`, already open, is the observed object and still has the
    /// observed size and times. Asks the handle, never the path, so a path
    /// that led elsewhere for a moment cannot answer for it. False where the
    /// object cannot be identified.
    pub(crate) fn describes_open(&self, file: &std::fs::File) -> bool {
        self.object.is_some()
            && file
                .metadata()
                .ok()
                .and_then(|metadata| Self::from_metadata(&self.path, &metadata))
                .is_some_and(|opened| opened == *self)
    }

    /// Whether this fingerprint describes the file whose facts were just
    /// asked: the same object (device and inode), size, modification time
    /// and change time. A fingerprint with no object never agrees.
    pub fn agrees_with(&self, facts: &crate::source_availability::FileFacts) -> bool {
        let (Some(object), Some(modified), Some(changed)) =
            (self.object, facts.modified, facts.changed)
        else {
            return false;
        };
        facts.is_file()
            && self.size_bytes == facts.size
            && self.modified_unix_seconds == Some(modified.0)
            && object.modified_nanoseconds == i64::from(modified.1)
            && (object.changed_seconds, object.changed_nanoseconds)
                == (changed.0, i64::from(changed.1))
            && (object.device, object.inode) == (facts.device, facts.inode)
    }

    /// Whether this fingerprint still describes the file on disk.
    pub fn still_current(&self) -> bool {
        Self::observe(&self.path).is_some_and(|current| &current == self)
    }
}

/// Whether `path` is on storage that cannot show a replaced file: no
/// filesystem identity of its own, or no change time (FUSE, network). There a
/// [`FileFingerprint`] that agrees is not proof of unchanged content (on
/// Ratarmount an inode is only the order files were looked up in), and one
/// that differs only in device and inode is no sign of a change either.
/// A path that cannot be examined counts as weak.
pub fn storage_is_weak(path: &Path) -> bool {
    std::fs::metadata(path).map_or(true, |metadata| {
        crate::recovery::prepared_media::metadata_is_weak(path, &metadata)
    })
}

/// Whether reading `path` (or what it links to) reads network, FUSE or
/// archive-mounted storage, which no check of many games does by itself.
/// Network filesystems count even where they do report an identity. A path
/// that cannot be examined is not called remote: reading it fails.
pub fn is_remote(path: &Path) -> bool {
    std::fs::metadata(path).is_ok() && (storage_is_weak(path) || on_network_filesystem(path))
}

/// Whether any change to the file at `path` has to show in its times, so that
/// an unchanged change time (with size and modified time) proves unchanged
/// content. Only for filesystems known to keep a real change time. FAT and
/// exFAT (USB sticks, SD cards) store none, NTFS depends on the driver, and
/// FUSE and network storage show what they like: there, and on anything
/// unknown, the answer is no.
pub(crate) fn storage_shows_every_change(path: &Path) -> bool {
    !storage_is_weak(path) && filesystem_type(path).is_some_and(keeps_change_times)
}

/// Whether a filesystem type `statfs` reports keeps a change time that no
/// program can set back.
fn keeps_change_times(kind: u32) -> bool {
    // ext2/3/4, Btrfs, XFS, F2FS, ZFS, bcachefs, tmpfs, overlay.
    const KEEP: &[u32] = &[
        0xef53,
        0x9123_683e,
        0x5846_5342,
        0xf2f5_2010,
        0x2fc1_2fc1,
        0xca45_1a4e,
        0x0102_1994,
        0x794c_7630,
    ];
    KEEP.contains(&kind)
}

fn on_network_filesystem(path: &Path) -> bool {
    filesystem_type(path).is_some_and(is_network_type)
}

/// Whether `path` is on a network or FUSE filesystem by the type it reports.
/// Unlike [`is_remote`] it asks nothing about proof of unchanged content.
pub(crate) fn on_network_or_fuse(path: &Path) -> bool {
    const FUSE: u32 = 0x6573_5546;
    filesystem_type(path).is_some_and(|kind| is_network_type(kind) || kind == FUSE)
}

#[cfg(test)]
thread_local! {
    /// Test-only: the filesystem type every path is on (no test can plug in a
    /// USB stick).
    pub(crate) static FILESYSTEM_TYPE: std::cell::Cell<Option<u32>> =
        const { std::cell::Cell::new(None) };
}

/// The types `statfs` reports for storage without a trustworthy change time:
/// FAT (msdos and vfat), exFAT, the kernel's NTFS driver, and one unknown.
#[cfg(test)]
pub(crate) const WITHOUT_CHANGE_TIMES: [(&str, u32); 4] = [
    ("vfat/msdos", 0x4d44),
    ("exfat", 0x2011_bab0),
    ("ntfs3", 0x7366_746e),
    ("unknown", 0x1234_5678),
];

pub(super) fn filesystem_type(path: &Path) -> Option<u32> {
    use std::os::unix::ffi::OsStrExt;
    #[cfg(test)]
    if let Some(pretended) = FILESYSTEM_TYPE.with(std::cell::Cell::get) {
        return Some(pretended);
    }
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: zeroed is a valid initial value for this plain C struct.
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `name` is NUL-terminated and `stats` is writable and sized.
    let read = unsafe { libc::statfs(name.as_ptr(), &mut stats) };
    (read == 0).then_some(stats.f_type as u32)
}

/// Whether a filesystem type `statfs` reports is a network one.
pub(crate) fn is_network_type(kind: u32) -> bool {
    // NFS, SMB (three generations), 9P, Ceph, AFS, Coda.
    const NETWORK: &[u32] = &[
        0x6969,
        0x517b,
        0xff53_4d42,
        0xfe53_4d42,
        0x0102_1997,
        0x00c3_6400,
        0x5346_414f,
        0x7375_7245,
    ];
    NETWORK.contains(&kind)
}

/// A file on weak storage whose content this process has read in full.
#[derive(Clone, PartialEq, Eq)]
struct SessionRead {
    hashes: LocalHashes,
    /// The mount instance it was read from; never reused by the kernel.
    mount_id: u64,
    read_at: String,
}

/// What this process read on weak storage. Never saved: after a restart
/// nothing vouches for those files until they are read again.
static SESSION_READS: std::sync::Mutex<BTreeMap<PathBuf, SessionRead>> =
    std::sync::Mutex::new(BTreeMap::new());

/// The mount instance `path` is on. `None` where the kernel cannot tell one
/// mount from the next at the same place, or `path` is itself a symlink.
fn mount_instance(path: &Path) -> Option<u64> {
    if !crate::catalogue_health::mount_ids_are_unique()
        || std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink())
    {
        return None;
    }
    crate::catalogue_health::directory_mount(path)
        .ok()
        .map(|mount| mount.mount_id)
}

/// The content of a file on weak storage as this process last read it, and
/// when, while no change is detectable since: the same metadata on the same
/// mount. The file can still change undetectably afterwards, so this says
/// what was read, never what will be read, and settles nothing for Play.
pub fn session_read(path: &Path) -> Option<(LocalHashes, String)> {
    let held = || SESSION_READS.lock().unwrap_or_else(|e| e.into_inner());
    // The storage is asked without the lock: a stalled mount must not hold
    // up every other read.
    let read = held().get(path).cloned()?;
    if read.hashes.fingerprint.still_current() && mount_instance(path) == Some(read.mount_id) {
        return Some((read.hashes, read.read_at));
    }
    // A change was seen: a later return to the old metadata proves nothing.
    // A newer read made meanwhile is kept.
    let mut reads = held();
    if reads.get(path) == Some(&read) {
        reads.remove(path);
    }
    None
}

/// Forgets every session read, as a restart does.
#[cfg(test)]
pub(crate) fn forget_session_reads_under(root: &Path) {
    SESSION_READS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|path, _| !path.starts_with(root));
}

/// A computed set of local hashes, with the fingerprint they describe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalHashes {
    pub fingerprint: FileFingerprint,
    pub crc32: String,
    pub md5: String,
    pub sha1: String,
    /// How many bytes were actually read, so a caller can report cost.
    pub bytes_hashed: u64,
}

impl LocalHashes {
    /// The value for one algorithm.
    pub fn value(&self, algorithm: HashAlgorithm) -> &str {
        match algorithm {
            HashAlgorithm::Crc32 => &self.crc32,
            HashAlgorithm::Md5 => &self.md5,
            HashAlgorithm::Sha1 => &self.sha1,
        }
    }

    /// Whether a provider's published hash agrees with what was computed.
    ///
    /// Comparison is only ever like-with-like: the algorithm is part of
    /// [`ExternalHash`], so a CRC32 is never compared against an MD5.
    pub fn agrees_with(&self, published: &ExternalHash) -> bool {
        self.value(published.algorithm) == published.value
    }
}

/// A cache of computed hashes, keyed by fingerprint.
///
/// Persisted alongside the identity cache, so an explicit verification pass is
/// not repeated every time. An entry is dropped the moment its file's size or
/// modification time changes, which is what "invalidate cached hash when file
/// metadata changes" means in practice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalHashCache {
    entries: Vec<LocalHashes>,
}

impl LocalHashCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// A cached result for `path`, if one is still valid.
    ///
    /// Returns `None` when the file's metadata has changed since the hash was
    /// computed, so a stale hash can never be presented as current evidence.
    pub fn get(&self, path: &Path) -> Option<&LocalHashes> {
        let current = FileFingerprint::observe(path)?;
        self.entries
            .iter()
            .find(|entry| entry.fingerprint == current)
    }

    /// Whether an entry exists for this path at all, regardless of validity.
    /// Used to distinguish "never hashed" from "hashed, then changed".
    pub fn has_entry_for(&self, path: &Path) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.fingerprint.path == path)
    }

    /// Stores a result, replacing any previous entry for the same path.
    pub fn insert(&mut self, hashes: LocalHashes) {
        self.entries
            .retain(|entry| entry.fingerprint.path != hashes.fingerprint.path);
        self.entries.push(hashes);
    }

    /// Drops every entry whose file has changed, or is confirmed gone (its
    /// folder answered without it). An entry whose file cannot be looked
    /// at now (a drive that is busy, slow, offline or unmounted) is kept:
    /// [`Self::get`] checks it again before it is ever used, and dropping
    /// it would only cost reading the file again once the drive is back.
    ///
    /// Returns how many were dropped, so a status view can say so.
    pub fn prune(&mut self) -> usize {
        let before = self.entries.len();
        self.entries.retain(|entry| {
            let path = &entry.fingerprint.path;
            match FileFingerprint::observe(path) {
                Some(current) => current == entry.fingerprint,
                None => match std::fs::symlink_metadata(path) {
                    // Looked at but not fingerprinted (a link to nothing
                    // readable): no longer what was hashed.
                    Ok(_) => false,
                    Err(error) => {
                        crate::storage_state::error_kind(path, &error)
                            != crate::storage_state::ErrorKind::Missing
                            && !gone_from_an_empty_folder(&entry.fingerprint, &error)
                    }
                },
            }
        });
        before - self.entries.len()
    }

    /// Deterministic ordering, so the persisted form is byte-stable.
    pub fn sorted(&self) -> Vec<&LocalHashes> {
        let mut entries: Vec<&LocalHashes> = self.entries.iter().collect();
        entries.sort_by(|left, right| left.fingerprint.path.cmp(&right.fingerprint.path));
        entries
    }
}

/// Whether the file of `was` is gone from a folder that is empty now but on
/// the very drive the file was on. An empty folder alone may be the place of
/// a drive that is not mounted; that place is on another drive.
fn gone_from_an_empty_folder(was: &FileFingerprint, error: &std::io::Error) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    error.kind() == std::io::ErrorKind::NotFound
        && was.object.is_some_and(|object| {
            was.path
                .parent()
                .and_then(|folder| std::fs::metadata(folder).ok())
                .is_some_and(|folder| folder.is_dir() && folder.dev() == object.device)
        })
}

thread_local! {
    static INTERFACE_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
static INTERFACE_THREAD_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Marks the calling thread as the one that draws the window. Hashing a whole
/// file there freezes EmuWiz while a drive is slow, so it is reported.
pub fn mark_interface_thread() {
    INTERFACE_THREAD.with(|marked| marked.set(true));
}

/// How many whole-file reads were started on a marked interface thread.
pub fn interface_thread_reads() -> u64 {
    INTERFACE_THREAD_READS.load(std::sync::atomic::Ordering::Relaxed)
}

/// The first such read writes one line and the call path to stderr (no file
/// names), so a freeze on a person's machine names the code that caused it.
fn note_interface_thread_read() {
    if !INTERFACE_THREAD.with(std::cell::Cell::get) {
        return;
    }
    if INTERFACE_THREAD_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
        eprintln!(
            "EmuWiz: a file was read on the interface thread, which can freeze the window:\n{}",
            std::backtrace::Backtrace::force_capture()
        );
    }
}

/// Computes all three hashes in one pass.
///
/// One pass rather than three: the file is read once and fed to every digest, so
/// verifying a 4 GB image costs one read rather than three.
pub fn hash_file(
    path: &Path,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> Result<LocalHashes, HashRefusal> {
    hash_file_reporting(path, trusted, cancel, &|_| {})
}

/// How far through a file a hash has read.
///
/// Reported per chunk so a caller can show real progress for a multi-gigabyte disc
/// image rather than an unbounded spinner. `total_bytes` is the size observed before
/// reading started; if the file changes underneath, the hash is refused rather than
/// reported, so a total that stops matching is a refusal and not a progress bug.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HashProgress {
    pub bytes_read: u64,
    pub total_bytes: u64,
}

impl HashProgress {
    /// Fraction read, or `None` for an empty file where there is nothing to divide.
    pub fn fraction(&self) -> Option<f32> {
        (self.total_bytes > 0)
            .then(|| (self.bytes_read as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32)
    }
}

/// [`hash_file`], reporting progress as it reads.
///
/// The callback runs on the hashing thread between chunks, so it must not block; the
/// GUI sends one channel message and returns.
pub fn hash_file_reporting(
    path: &Path,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
    on_progress: &dyn Fn(HashProgress),
) -> Result<LocalHashes, HashRefusal> {
    hash_file_allowing(
        path,
        trusted,
        cancel,
        HashAllowance::automatic(),
        on_progress,
    )
}

/// [`hash_file_reporting`] of a file as large as `allowance` lets through.
/// Only a file read to its end has a result: a stopped read leaves nothing
/// that could be taken for one.
pub fn hash_file_allowing(
    path: &Path,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
    allowance: HashAllowance,
    on_progress: &dyn Fn(HashProgress),
) -> Result<LocalHashes, HashRefusal> {
    read_hashes(path, trusted, cancel, allowance, on_progress, false)
}

/// [`hash_file`] for a game that is being started: where games of the same
/// mounted archive are read one at a time, it waits a short while at most
/// and then reads without its turn. What was read like that and agrees with
/// the archive is returned, but never remembered.
pub fn hash_file_to_play(path: &Path, trusted: &TrustedRoots) -> Result<LocalHashes, HashRefusal> {
    let allowance = HashAllowance::automatic();
    read_hashes(path, trusted, None, allowance, &|_| {}, true)
}

fn read_hashes(
    path: &Path,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
    allowance: HashAllowance,
    on_progress: &dyn Fn(HashProgress),
    to_play: bool,
) -> Result<LocalHashes, HashRefusal> {
    note_interface_thread_read();
    use md5::Md5;
    use sha1::Sha1;
    use sha1::digest::Digest;

    let mount = mount_instance(path);
    let before = FileFingerprint::observe(path).ok_or_else(|| HashRefusal::NotReadable {
        code: "unreadable",
        detail: format!("{} is not a readable regular file", path.display()),
    })?;
    allowance.permits(before.size_bytes)?;
    if cancelled(cancel) {
        return Err(HashRefusal::Cancelled);
    }

    #[cfg(test)]
    BEFORE_OPEN.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook();
        }
    });

    // A game in an archive mount: what the archive itself says of it.
    let member = super::mounted_reads::member_at(path, cancel);
    let mut turn = match &member {
        Some(_) if to_play => super::mounted_reads::turn_for_a_short_read(path)
            .ok()
            .flatten(),
        Some(member) => Some(member.wait_for_turn(cancel).ok_or(HashRefusal::Cancelled)?),
        None => None,
    };

    // The shared policy decides what may be opened, including whether a symlink
    // may be followed.
    let file = open_bounded_read(path, trusted).map_err(|refusal: SafeReadRefusal| {
        HashRefusal::NotReadable {
            code: refusal.code(),
            detail: refusal.detail(),
        }
    })?;
    let mut reader = file.into_file();
    // The opened descriptor must be the object fingerprinted above; otherwise
    // the path was replaced between the two and the digest would describe a
    // different object than the fingerprint it is bound to.
    #[cfg(unix)]
    {
        let opened = reader
            .metadata()
            .map_err(|_| HashRefusal::ChangedWhileReading)?;
        if !before
            .object
            .is_some_and(|stamp| stamp.same_object(&opened))
        {
            return Err(HashRefusal::ChangedWhileReading);
        }
    }

    let mut crc = Crc32::new();
    let mut md5 = Md5::new();
    let mut sha1 = Sha1::new();
    let mut buffer = vec![0_u8; HASH_CHUNK_BYTES];
    let mut total: u64 = 0;
    // Reported before the first chunk so a caller can name the file and its size
    // immediately, rather than showing nothing until 256 KB has been read.
    on_progress(HashProgress {
        bytes_read: 0,
        total_bytes: before.size_bytes,
    });

    loop {
        // Checked every chunk, so cancelling a multi-gigabyte hash takes effect
        // within one chunk rather than at the end.
        // Play keeps its turn: it waited for it, for a short while only.
        if !to_play && let Some(turn) = &mut turn {
            turn.let_a_page_read(cancel);
        }
        if cancelled(cancel) {
            return Err(HashRefusal::Cancelled);
        }
        let read = reader
            .read(&mut buffer)
            .map_err(|error| HashRefusal::ReadFailed {
                detail: error.kind().to_string(),
            })?;
        #[cfg(test)]
        let read = if total >= ENDS_AFTER.get() { 0 } else { read };
        if read == 0 {
            break;
        }
        let chunk = &buffer[..read];
        crc.update(chunk);
        md5.update(chunk);
        sha1.update(chunk);
        total = total.saturating_add(read as u64);
        on_progress(HashProgress {
            bytes_read: total,
            total_bytes: before.size_bytes,
        });
    }

    // A big file read to its end has nothing more to give the page cache: its
    // pages go, so reading discs does not push the window's own memory out.
    drop_cached_pages(&reader, total);
    #[cfg(test)]
    FILES_HASHED.with_borrow_mut(|files| files.push(path.to_path_buf()));
    // If the file changed underneath us the digests describe neither version, so
    // nothing is reported.
    let after = FileFingerprint::observe(path).ok_or(HashRefusal::ChangedWhileReading)?;
    if after != before {
        return Err(HashRefusal::ChangedWhileReading);
    }
    // Storage that gives out may end a file early without an error. What was
    // read is then not the file, and its checksum would speak against it.
    if total < before.size_bytes {
        return Err(HashRefusal::ReadFailed {
            detail: format!(
                "its storage ended it after {total} of {} bytes; nothing was saved, and it is \
                 read again later",
                before.size_bytes
            ),
        });
    }

    let out_of_turn = member.is_some() && turn.is_none();
    drop(turn);
    let crc32 = crc.finish_hex();
    if member.is_some_and(|member| !member.agrees(&crc32)) {
        return Err(HashRefusal::ReadFailed {
            detail: "what the mounted archive returned was not reliable (it differs from the \
                     checksum the archive on disk keeps, or that archive was replaced while \
                     mounted); nothing was saved, and it is read again later"
                .to_string(),
        });
    }

    let hashes = LocalHashes {
        fingerprint: before,
        crc32,
        md5: hex(&md5.finalize()),
        sha1: hex(&sha1.finalize()),
        bytes_hashed: total,
    };
    if !out_of_turn && storage_is_weak(path) {
        let mount = mount.filter(|mount| mount_instance(path) == Some(*mount));
        let mut reads = SESSION_READS.lock().unwrap_or_else(|e| e.into_inner());
        match mount {
            Some(mount_id) if total == hashes.fingerprint.size_bytes => {
                reads.insert(
                    path.to_path_buf(),
                    SessionRead {
                        hashes: hashes.clone(),
                        mount_id,
                        read_at: crate::format_unix_timestamp_utc(
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map_or(0, |elapsed| elapsed.as_secs() as i64),
                        ),
                    },
                );
            }
            _ => {
                reads.remove(path);
            }
        }
    }
    Ok(hashes)
}

#[cfg(test)]
thread_local! {
    /// Every file read to its end for its checksums on this thread, in order.
    pub(crate) static FILES_HASHED: std::cell::RefCell<Vec<PathBuf>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
thread_local! {
    /// Storage that reports the end of a file once this many bytes were read.
    pub(crate) static ENDS_AFTER: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
}

#[cfg(test)]
thread_local! {
    /// Runs between the pre-open fingerprint and the open, so a test can
    /// replace the path inside that window.
    static BEFORE_OPEN: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Files at least this big are dropped from the page cache once read.
const DROP_PAGES_FROM: u64 = 64 * 1024 * 1024;

/// Tells the kernel the pages of `file`, read completely, are not wanted
/// again (only clean pages go; nothing is written). `read` is how much was
/// read: small files stay cached. Best effort: a refusal changes nothing.
pub fn drop_cached_pages(file: &std::fs::File, read: u64) {
    if read < DROP_PAGES_FROM {
        return;
    }
    use std::os::fd::AsRawFd;
    // SAFETY: a plain advice call on a descriptor this function borrows.
    unsafe {
        libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
    }
}

#[cfg(test)]
mod drop_pages_tests {
    use super::*;
    use std::io::{Read, Seek, SeekFrom, Write};

    #[test]
    fn dropping_pages_after_a_read_leaves_the_file_and_its_hash_as_they_were() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[9_u8; 4096]).unwrap();
        file.flush().unwrap();
        drop_cached_pages(&file, 1);
        drop_cached_pages(&file, DROP_PAGES_FROM);
        file.seek(SeekFrom::Start(0)).unwrap();
        let mut back = Vec::new();
        file.read_to_end(&mut back).unwrap();
        assert_eq!(back, vec![9_u8; 4096]);
    }
}

/// Returns a cached result, or computes and caches one.
pub fn hash_file_cached(
    path: &Path,
    cache: &mut LocalHashCache,
    trusted: &TrustedRoots,
    cancel: Option<&AtomicBool>,
) -> Result<LocalHashes, HashRefusal> {
    if let Some(cached) = cache.get(path) {
        return Ok(cached.clone());
    }
    let hashes = hash_file(path, trusted, cancel)?;
    cache.insert(hashes.clone());
    Ok(hashes)
}

fn cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// CRC-32 as used by ZIP and by RomM's `crc_hash` - the IEEE 802.3 polynomial,
/// reflected, initialised to all ones and finally inverted.
///
/// Implemented here rather than pulling in a dependency: it is a small fixed
/// algorithm, and the tests assert it against published vectors and against
/// the bit-at-a-time definition.
///
/// Eight bytes are folded per step through eight 256-entry tables built at
/// compile time ("slicing by 8"). The bit-at-a-time loop this replaces was
/// the slowest part of verifying a game: slower than MD5 and SHA-1 together.
#[derive(Clone)]
pub struct Crc32 {
    state: u32,
}

/// `CRC32_TABLES[0]` is the classic byte table for the reflected polynomial
/// 0xEDB88320; `CRC32_TABLES[k][b]` is the CRC of byte `b` followed by `k`
/// zero bytes.
static CRC32_TABLES: [[u32; 256]; 8] = crc32_tables();

const fn crc32_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0_u32; 256]; 8];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
            bit += 1;
        }
        tables[0][byte] = crc;
        byte += 1;
    }
    let mut table = 1;
    while table < 8 {
        let mut byte = 0;
        while byte < 256 {
            let previous = tables[table - 1][byte];
            tables[table][byte] = (previous >> 8) ^ tables[0][(previous & 0xff) as usize];
            byte += 1;
        }
        table += 1;
    }
    tables
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    pub fn new() -> Self {
        Self { state: !0 }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        let tables = &CRC32_TABLES;
        let mut crc = self.state;
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let low = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ crc;
            let high = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
            crc = tables[7][(low & 0xff) as usize]
                ^ tables[6][((low >> 8) & 0xff) as usize]
                ^ tables[5][((low >> 16) & 0xff) as usize]
                ^ tables[4][(low >> 24) as usize]
                ^ tables[3][(high & 0xff) as usize]
                ^ tables[2][((high >> 8) & 0xff) as usize]
                ^ tables[1][((high >> 16) & 0xff) as usize]
                ^ tables[0][(high >> 24) as usize];
        }
        for byte in chunks.remainder() {
            crc = tables[0][((crc ^ u32::from(*byte)) & 0xff) as usize] ^ (crc >> 8);
        }
        self.state = crc;
    }

    pub fn finish(self) -> u32 {
        !self.state
    }

    pub fn finish_hex(self) -> String {
        format!("{:08x}", self.finish())
    }

    /// One-shot, for a slice already in memory.
    pub fn of(bytes: &[u8]) -> String {
        let mut crc = Self::new();
        crc.update(bytes);
        crc.finish_hex()
    }
}

#[cfg(all(test, unix))]
mod fd_binding_tests;

#[cfg(test)]
mod crc32_tests {
    use super::Crc32;

    /// The definition, one bit at a time.
    fn reference(bytes: &[u8]) -> u32 {
        let mut state = !0_u32;
        for byte in bytes {
            state ^= u32::from(*byte);
            for _ in 0..8 {
                state = (state >> 1) ^ (0xEDB8_8320 & (state & 1).wrapping_neg());
            }
        }
        !state
    }

    fn crc(parts: &[&[u8]]) -> u32 {
        let mut crc = Crc32::new();
        for part in parts {
            crc.update(part);
        }
        crc.finish()
    }

    #[test]
    fn published_vectors() {
        assert_eq!(crc(&[b""]), 0);
        assert_eq!(crc(&[b"123456789"]), 0xCBF4_3926);
        assert_eq!(
            crc(&[b"The quick brown fox jumps over the lazy dog"]),
            0x414F_A339
        );
        assert_eq!(crc(&[&[0_u8; 32]]), 0x190A_55AD);
        assert_eq!(crc(&[&[0xFF_u8; 32]]), 0xFF6C_AB0B);
    }

    #[test]
    fn every_length_and_every_split_agrees_with_the_bit_at_a_time_definition() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let data: Vec<u8> = (0..4200)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect();
        // Every length up to several 8-byte steps, whole and split anywhere.
        for len in 0..80 {
            let expected = reference(&data[..len]);
            for split in 0..=len {
                assert_eq!(
                    crc(&[&data[..split], &data[split..len]]),
                    expected,
                    "length {len}, split {split}"
                );
            }
        }
        // Long inputs fed in uneven pieces, as a stream delivers them.
        let expected = reference(&data);
        for piece in [1, 3, 7, 8, 9, 64, 255, 4096] {
            let parts: Vec<&[u8]> = data.chunks(piece).collect();
            assert_eq!(crc(&parts), expected, "pieces of {piece}");
        }
    }
}

#[cfg(test)]
mod interface_thread_tests;
