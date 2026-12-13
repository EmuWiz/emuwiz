//! Shared, persisted object/content binding for apply, rollback and recovery.
//!
//! Capture reads the whole regular file through one descriptor, verifies its
//! metadata before/after reading and rechecks the pathname. A symlink binds
//! its own target text, never the referred file. Comparison requires the same
//! object, SHA256 and full-precision mtime; legacy proofs fail closed.
//!
//! This detects stale evidence when a binding is carried across stages. It
//! cannot recover evidence a caller discarded before capture, serialize jobs,
//! or eliminate the check/use window in a subsequent pathname syscall.

use std::fs::{Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::model::{ObjectFreshness, ObjectIdentity, ObjectKind};

const FRESHNESS_VERSION: u32 = 1;

#[cfg(target_os = "linux")]
#[path = "fd_publication_probe.rs"]
pub(crate) mod fd_publication_probe;

/// Captures `path` without following a leaf symlink. Regular files cost one
/// complete read with fixed memory and a byte bound fixed by the initial
/// metadata. Unreadable or changing files return an error, never a weaker
/// metadata-only proof. Special files are classified without opening them.
pub fn capture_identity(path: &Path) -> std::io::Result<ObjectIdentity> {
    capture_identity_with_budget(path, None)
}

/// Bounded variant for the background compact-receipt reader. The initial
/// metadata fixes the exact read limit used by capture_regular, even on growth.
#[cfg(target_os = "linux")]
pub(crate) fn capture_identity_bounded(
    path: &Path,
    budget: &mut u64,
) -> io::Result<ObjectIdentity> {
    capture_identity_with_budget(path, Some(budget))
}

fn capture_identity_with_budget(
    path: &Path,
    budget: Option<&mut u64>,
) -> io::Result<ObjectIdentity> {
    let metadata = std::fs::symlink_metadata(path)?;
    if let Some(budget) = budget {
        if !metadata.is_file() {
            return Err(io::Error::other(
                "bounded compact identity requires a regular file",
            ));
        }
        *budget = budget
            .checked_sub(metadata.len().saturating_add(1))
            .ok_or_else(|| io::Error::other("compact identity byte budget exceeded"))?;
    }
    let kind = classify_metadata(path, &metadata);
    let freshness = match kind {
        ObjectKind::RegularFile => Some(capture_regular_reusing(path, &metadata)?),
        ObjectKind::Symlink | ObjectKind::BrokenSymlink => {
            let target = std::fs::read_link(path)?;
            #[cfg(unix)]
            let bytes = std::os::unix::ffi::OsStrExt::as_bytes(target.as_os_str());
            #[cfg(not(unix))]
            let bytes = target.as_os_str().as_encoded_bytes();
            let proof = ObjectFreshness {
                version: FRESHNESS_VERSION,
                modified: metadata.modified()?,
                sha256: Sha256::digest(bytes).into(),
            };
            require_same_snapshot(&metadata, &std::fs::symlink_metadata(path)?)?;
            Some(proof)
        }
        ObjectKind::Other => None,
    };
    Ok(identity_of(&metadata, kind, freshness))
}

fn identity_of(
    metadata: &Metadata,
    kind: ObjectKind,
    freshness: Option<ObjectFreshness>,
) -> ObjectIdentity {
    let modified_unix = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    ObjectIdentity {
        size_bytes: metadata.len(),
        modified_unix,
        kind,
        #[cfg(unix)]
        ino: std::os::unix::fs::MetadataExt::ino(metadata),
        #[cfg(unix)]
        dev: std::os::unix::fs::MetadataExt::dev(metadata),
        freshness,
    }
}

/// A file's metadata at preview time, taken with one `lstat` and no read:
/// what Apply requires to be exactly unchanged before it reads the file.
/// Never a content proof (see [`capture_identity_checking_sha1`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PreviewSnapshot {
    pub kind: ObjectKind,
    pub size_bytes: u64,
    pub device: u64,
    pub inode: u64,
    pub modified_seconds: i64,
    pub modified_nanoseconds: i64,
    pub changed_seconds: i64,
    pub changed_nanoseconds: i64,
}

#[cfg(unix)]
fn snapshot_of(metadata: &Metadata, kind: ObjectKind) -> PreviewSnapshot {
    use std::os::unix::fs::MetadataExt;
    PreviewSnapshot {
        kind,
        size_bytes: metadata.len(),
        device: metadata.dev(),
        inode: metadata.ino(),
        modified_seconds: metadata.mtime(),
        modified_nanoseconds: metadata.mtime_nsec(),
        changed_seconds: metadata.ctime(),
        changed_nanoseconds: metadata.ctime_nsec(),
    }
}

/// Metadata only: the object's identity *without* a content proof (which
/// [`identity_matches`] never accepts) and its [`PreviewSnapshot`].
#[cfg(unix)]
pub fn preview_snapshot(path: &Path) -> io::Result<(ObjectIdentity, PreviewSnapshot)> {
    let metadata = std::fs::symlink_metadata(path)?;
    let kind = classify_metadata(path, &metadata);
    Ok((
        identity_of(&metadata, kind, None),
        snapshot_of(&metadata, kind),
    ))
}

/// Apply-time capture for an evidence-first preview. Refuses unless `path`
/// is still a regular file whose metadata equals `expected` exactly; then
/// reads it once, through one descriptor with the same before/after checks
/// as [`capture_identity`], and returns that full identity (SHA-256 proof,
/// as every journal records) together with the SHA-1 of the very same bytes.
#[cfg(unix)]
pub fn capture_identity_checking_sha1(
    path: &Path,
    expected: &PreviewSnapshot,
) -> io::Result<(ObjectIdentity, [u8; 20])> {
    let metadata = std::fs::symlink_metadata(path)?;
    let kind = classify_metadata(path, &metadata);
    if kind != ObjectKind::RegularFile || snapshot_of(&metadata, kind) != *expected {
        return Err(io::Error::other("the file changed since the preview"));
    }
    let mut sha1 = sha1::Sha1::new();
    let freshness = capture_regular(path, &metadata, Some(&mut sha1))?;
    Ok((
        identity_of(&metadata, kind, Some(freshness)),
        sha1.finalize().into(),
    ))
}

/// Requires matching supported freshness proofs on BOTH sides. Legacy
/// metadata-only journals remain inspectable, but cannot authorize apply,
/// reverse mutation or recovery confirmation. Re-capturing such a journal's
/// baseline would bind the very replacement this check exists to reject.
pub fn identity_matches(expected: &ObjectIdentity, current: &ObjectIdentity) -> bool {
    if expected.kind != current.kind
        || expected.size_bytes != current.size_bytes
        || expected.modified_unix != current.modified_unix
    {
        return false;
    }
    #[cfg(unix)]
    {
        if expected.ino != current.ino || expected.dev != current.dev {
            return false;
        }
    }
    matches!((&expected.freshness, &current.freshness), (Some(a), Some(b))
        if a.version == FRESHNESS_VERSION && b.version == FRESHNESS_VERSION && a == b)
}

/// Like [`identity_matches`] for a symlink the journal created, ignoring whether
/// its target currently resolves. A recorded `Symlink` whose original later moves
/// is classified `BrokenSymlink`; the link object itself (inode, mtime, link text
/// hash) is unchanged and must still be Undo-able. Anything that is not a symlink
/// on both sides never matches.
pub fn link_identity_matches(expected: &ObjectIdentity, current: &ObjectIdentity) -> bool {
    let is_link =
        |kind: ObjectKind| matches!(kind, ObjectKind::Symlink | ObjectKind::BrokenSymlink);
    if !is_link(expected.kind) || !is_link(current.kind) {
        return false;
    }
    let mut normalised = current.clone();
    normalised.kind = expected.kind;
    identity_matches(expected, &normalised)
}

/// Compares the content proof of two regular files without requiring the same
/// inode. Used for copy-created destinations, where preserving the source
/// inode would defeat the preservation boundary.
pub fn content_identity_matches(expected: &ObjectIdentity, current: &ObjectIdentity) -> bool {
    expected.kind == ObjectKind::RegularFile
        && current.kind == ObjectKind::RegularFile
        && expected.size_bytes == current.size_bytes
        && matches!((&expected.freshness, &current.freshness), (Some(a), Some(b))
            if a.version == FRESHNESS_VERSION && b.version == FRESHNESS_VERSION && a.sha256 == b.sha256)
}

/// What a content proof was read from: the file (device and inode), its size
/// and its modification time to the nanosecond. Not the path or ctime, which a
/// rename changes.
type ReadKey = (u64, u64, u64, i64, i64);

thread_local! {
    static READS: std::cell::RefCell<Option<std::collections::HashMap<ReadKey, [u8; 32]>>> =
        const { std::cell::RefCell::new(None) };
}

/// While held, this thread reads each unchanged file's contents once: a later
/// capture of the same file, size and modification time reuses that SHA256.
/// Any difference reads it again. Only one rename or one Undo holds it
/// (owner decision 2026-12-13) and it never outlives that operation, including
/// any put-back the operation does itself. Repair, copy checks and startup
/// recovery do not enter it. Accepted limit: a rewrite during the operation
/// that keeps inode, size and modification time goes unnoticed.
pub(crate) struct ReuseReads {
    entered: bool,
    /// The cache is per thread, so the guard must be dropped where it began.
    _same_thread: std::marker::PhantomData<*const ()>,
}

impl ReuseReads {
    pub(crate) fn enter() -> Self {
        let entered = READS.with(|reads| {
            let mut reads = reads.borrow_mut();
            let fresh = reads.is_none();
            if fresh {
                *reads = Some(Default::default());
            }
            fresh
        });
        Self {
            entered,
            _same_thread: std::marker::PhantomData,
        }
    }
}

impl Drop for ReuseReads {
    fn drop(&mut self) {
        if self.entered {
            READS.with(|reads| *reads.borrow_mut() = None);
        }
    }
}

#[cfg(unix)]
fn capture_regular_reusing(path: &Path, before: &Metadata) -> io::Result<ObjectFreshness> {
    use std::os::unix::fs::MetadataExt;
    let key = (
        before.dev(),
        before.ino(),
        before.len(),
        before.mtime(),
        before.mtime_nsec(),
    );
    let known = READS.with(|reads| reads.borrow().as_ref().and_then(|r| r.get(&key).copied()));
    if let Some(sha256) = known {
        // Still open it: a lost or unreadable file must fail, and a network
        // share refreshes its attributes on open.
        require_same_snapshot(before, &open_for_reading(path)?.metadata()?)?;
        require_same_snapshot(before, &std::fs::symlink_metadata(path)?)?;
        return Ok(ObjectFreshness {
            version: FRESHNESS_VERSION,
            modified: before.modified()?,
            sha256,
        });
    }
    let proof = capture_regular(path, before, None)?;
    READS.with(|reads| {
        if let Some(reads) = reads.borrow_mut().as_mut() {
            reads.insert(key, proof.sha256);
        }
    });
    Ok(proof)
}

#[cfg(not(unix))]
fn capture_regular_reusing(path: &Path, before: &Metadata) -> io::Result<ObjectFreshness> {
    capture_regular(path, before, None)
}

/// Whole-file reads made on this thread.
#[cfg(test)]
pub(crate) fn full_reads() -> usize {
    FULL_READS.with(std::cell::Cell::get)
}

#[cfg(test)]
thread_local! {
    static FULL_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn open_for_reading(path: &Path) -> io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // NONBLOCK prevents a file swapped for a FIFO after lstat from
        // blocking the worker before fstat can reject the replacement.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
    }
    options.open(path)
}

fn capture_regular(
    path: &Path,
    before: &Metadata,
    mut also_sha1: Option<&mut sha1::Sha1>,
) -> io::Result<ObjectFreshness> {
    let mut file = open_for_reading(path)?;
    require_same_snapshot(before, &file.metadata()?)?;
    #[cfg(test)]
    FULL_READS.with(|reads| reads.set(reads.get() + 1));
    let mut digest = Sha256::new();
    let mut bytes_read = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    let mut bounded = (&mut file).take(before.len().saturating_add(1));
    loop {
        let count = match bounded.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if count == 0 {
            break;
        }
        bytes_read += count as u64;
        digest.update(&buffer[..count]);
        if let Some(sha1) = also_sha1.as_deref_mut() {
            sha1.update(&buffer[..count]);
        }
        pace_read(count);
    }
    if bytes_read != before.len() {
        return Err(changed());
    }
    require_same_snapshot(before, &file.metadata()?)?;
    require_same_snapshot(before, &std::fs::symlink_metadata(path)?)?;
    Ok(ObjectFreshness {
        version: FRESHNESS_VERSION,
        modified: before.modified()?,
        sha256: digest.finalize().into(),
    })
}

/// A per-thread cap on how fast content captures read, for long batches on
/// a shared disk. Off unless a caller enters one; nested entries keep the
/// outer limit. It only slows reads down: every check is unchanged.
pub struct ReadLimit {
    entered: bool,
}

#[derive(Clone, Copy)]
struct ReadPace {
    bytes_per_second: u64,
    started: std::time::Instant,
    bytes: u64,
}

thread_local! {
    static READ_PACE: std::cell::Cell<Option<ReadPace>> = const { std::cell::Cell::new(None) };
}

impl ReadLimit {
    /// `None` (or zero): no limit.
    pub fn enter(bytes_per_second: Option<u64>) -> Self {
        let entered = match bytes_per_second.filter(|rate| *rate > 0) {
            Some(rate) if READ_PACE.with(|pace| pace.get().is_none()) => {
                READ_PACE.with(|pace| {
                    pace.set(Some(ReadPace {
                        bytes_per_second: rate,
                        started: std::time::Instant::now(),
                        bytes: 0,
                    }))
                });
                true
            }
            _ => false,
        };
        Self { entered }
    }
}

impl Drop for ReadLimit {
    fn drop(&mut self) {
        if self.entered {
            READ_PACE.with(|pace| pace.set(None));
        }
    }
}

/// Counts `count` bytes against this thread's limit and waits (in short
/// steps) while reading is ahead of it.
fn pace_read(count: usize) {
    let Some(mut pace) = READ_PACE.with(std::cell::Cell::get) else {
        return;
    };
    pace.bytes += count as u64;
    READ_PACE.with(|cell| cell.set(Some(pace)));
    let due = std::time::Duration::from_secs_f64(pace.bytes as f64 / pace.bytes_per_second as f64);
    let elapsed = pace.started.elapsed();
    if due > elapsed {
        std::thread::sleep((due - elapsed).min(std::time::Duration::from_millis(200)));
    }
}

fn changed() -> io::Error {
    io::Error::other("object changed while capturing its content binding")
}

/// ctime detects edits with restored mtime *during* capture on Unix. It is
/// intentionally not compared across a completed rename or rollback.
fn require_same_snapshot(before: &Metadata, after: &Metadata) -> io::Result<()> {
    if before.file_type() != after.file_type()
        || before.len() != after.len()
        || before.modified()? != after.modified()?
    {
        return Err(changed());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (
            before.dev(),
            before.ino(),
            before.ctime(),
            before.ctime_nsec(),
        ) != (after.dev(), after.ino(), after.ctime(), after.ctime_nsec())
        {
            return Err(changed());
        }
    }
    Ok(())
}

/// The identity of a *symlink itself* is deliberately never the identity of
/// its target: [`capture_identity`] uses `symlink_metadata`, so a symlink's
/// inode is its own. A source swapped for a symlink therefore never matches a
/// recorded regular-file identity.
///
/// Classifies `path` into [`ObjectKind`], distinguishing a broken symlink.
pub fn classify_at(path: &Path) -> std::io::Result<ObjectKind> {
    let metadata = std::fs::symlink_metadata(path)?;
    Ok(classify_metadata(path, &metadata))
}

fn classify_metadata(path: &Path, metadata: &Metadata) -> ObjectKind {
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        if std::fs::metadata(path).is_ok() {
            ObjectKind::Symlink
        } else {
            ObjectKind::BrokenSymlink
        }
    } else if file_type.is_file() {
        ObjectKind::RegularFile
    } else {
        ObjectKind::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_uses_symlink_metadata_not_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.bin");
        std::fs::write(&target, b"hello").unwrap();
        let link = dir.path().join("link.bin");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let target_identity = capture_identity(&target).unwrap();
        let link_identity = capture_identity(&link).unwrap();
        // A symlink's own inode is never the target's.
        #[cfg(unix)]
        {
            assert_ne!(target_identity.ino, link_identity.ino);
        }
        assert_eq!(link_identity.kind, ObjectKind::Symlink);
        assert_eq!(classify_at(&link).unwrap(), ObjectKind::Symlink);
        assert_eq!(classify_at(&target).unwrap(), ObjectKind::RegularFile);
    }

    #[test]
    fn a_broken_symlink_is_classified() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("broken.bin");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &link).unwrap();
        assert_eq!(classify_at(&link).unwrap(), ObjectKind::BrokenSymlink);
    }

    #[test]
    fn a_read_limit_only_slows_capture_and_ends_with_its_scope() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.bin");
        std::fs::write(&path, vec![7_u8; 400_000]).unwrap();
        let unlimited = capture_identity(&path).unwrap();
        let started = std::time::Instant::now();
        let limited = {
            let _limit = ReadLimit::enter(Some(1_000_000));
            capture_identity(&path).unwrap()
        };
        assert!(started.elapsed() >= std::time::Duration::from_millis(300));
        assert!(identity_matches(&unlimited, &limited), "same proof");
        let started = std::time::Instant::now();
        capture_identity(&path).unwrap();
        assert!(
            started.elapsed() < std::time::Duration::from_millis(300),
            "limit released"
        );
    }

    #[test]
    fn identity_matches_itself_and_rejects_a_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        std::fs::write(&path, b"one").unwrap();
        let first = capture_identity(&path).unwrap();
        assert!(identity_matches(&first, &first));

        // A different-size rewrite changes the identity.
        std::fs::write(&path, b"a much longer payload").unwrap();
        let resized = capture_identity(&path).unwrap();
        assert!(!identity_matches(&first, &resized), "size changed");

        // A different file with the same size and kind is distinguished by its
        // inode/device where supported.
        let other = dir.path().join("other.bin");
        std::fs::write(&other, b"one").unwrap();
        let other_identity = capture_identity(&other).unwrap();
        assert!(
            !identity_matches(&first, &other_identity),
            "a different object must not match even with identical size"
        );
    }

    #[test]
    fn a_symlink_substitution_never_matches_a_regular_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        std::fs::write(&path, b"one").unwrap();
        let regular = capture_identity(&path).unwrap();

        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), &path).unwrap();
        let substituted = capture_identity(&path).unwrap();
        assert!(!identity_matches(&regular, &substituted));
    }

    #[test]
    fn replacement_between_stat_and_open_is_refused_even_with_identical_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source");
        std::fs::write(&path, b"same bytes").unwrap();
        let before = std::fs::symlink_metadata(&path).unwrap();
        std::fs::rename(&path, dir.path().join("retained")).unwrap();
        std::fs::write(&path, b"same bytes").unwrap();
        assert!(capture_regular(&path, &before, None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn leaf_symlink_between_stat_and_open_is_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source");
        let retained = dir.path().join("retained");
        std::fs::write(&path, b"same object").unwrap();
        let before = std::fs::symlink_metadata(&path).unwrap();
        std::fs::rename(&path, &retained).unwrap();
        std::os::unix::fs::symlink(&retained, &path).unwrap();
        assert!(capture_regular(&path, &before, None).is_err());
    }

    #[test]
    fn unchanged_content_binding_survives_rename_and_journal_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let before_path = dir.path().join("source");
        let after_path = dir.path().join("destination");
        std::fs::write(&before_path, b"rename preserves content and mtime").unwrap();
        let before = capture_identity(&before_path).unwrap();
        std::fs::rename(&before_path, &after_path).unwrap();
        let persisted: ObjectIdentity =
            serde_json::from_slice(&serde_json::to_vec(&before).unwrap()).unwrap();
        assert!(identity_matches(
            &persisted,
            &capture_identity(&after_path).unwrap()
        ));
    }

    #[test]
    fn special_file_or_directory_never_has_a_mutation_proof() {
        let dir = tempfile::tempdir().unwrap();
        let identity = capture_identity(dir.path()).unwrap();
        assert_eq!(identity.kind, ObjectKind::Other);
        assert!(!identity_matches(&identity, &identity));
    }
}
