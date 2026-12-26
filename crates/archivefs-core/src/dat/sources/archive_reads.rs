//! One reading of an archive for every catalogue of a system.
//!
//! A game is matched against each catalogue of its system in turn. A loose file
//! is read once for all of them, but an archive was, for every one, read in
//! full twice to prove its content and unpacked in between: 44 reads and 22
//! unpackings for an Amiga package on a system with 22 lists. While a
//! [`Screening`] is alive, both are kept on its thread for the next catalogue:
//!
//! * **The proof** (the SHA-256 in [`capture_identity`]) is taken again only
//!   when the file could have changed. It is kept only for storage that shows
//!   every change, and holds while file, size, modified time and change time
//!   are the very same. A file changed just before the read could change once
//!   more without its times moving: its proof is taken again every time. So is
//!   every proof on storage without a trustworthy change time: FUSE, network,
//!   and the FAT and exFAT of USB sticks and SD cards.
//! * **What unpacking found** (names, sizes and hashes, never contents) is used
//!   only with a proof of the same content, and kept only when every file in
//!   the archive was read to its end or is one that is never read. That it took
//!   too long is kept as well: every list would wait as long again.
//!
//! What a catalogue says about it is never kept: each one judges for itself.
//! Saving a result is no screening, so it reads the file afresh as before.
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::dat::archive::{
    ArchiveMemberStatus, ArchivePassCompletion, ArchivePassOutcome, ArchivePassStopReason,
    lha::LhaError, rar::RarError,
};
use crate::dat::rename_apply::{ObjectIdentity, ObjectKind, capture_identity, identity_matches};
use crate::identity_source::hashing::storage_shows_every_change;

/// Beyond this many files inside archives nothing more is kept (some hundred
/// bytes each, so about 30 MB).
const MOST_MEMBERS: usize = 50_000;
/// How long a file has to be unchanged before its times can vouch for it.
const SETTLED_SECONDS: i64 = 2;

#[derive(Default)]
struct Reads {
    proven: HashMap<PathBuf, (Metadata, ObjectIdentity)>,
    members: usize,
    unpacked: HashMap<PathBuf, (ObjectIdentity, &'static str, ArchivePassOutcome)>,
    /// Why a file that looked damaged could not be read through, if it could
    /// not, and the file that was read.
    read_through: HashMap<PathBuf, (ThisFile, Option<&'static str>)>,
}

/// A file as it was read: its proof, and what the storage says about it.
struct ThisFile {
    metadata: Option<Metadata>,
    proof: Option<ObjectIdentity>,
}

impl ThisFile {
    fn now(path: &Path, proof: Option<&ObjectIdentity>) -> Self {
        Self {
            metadata: std::fs::symlink_metadata(path).ok(),
            proof: proof.cloned().or_else(|| identity(path)),
        }
    }

    fn is(&self, now: &Self) -> bool {
        let same_metadata = match (&self.metadata, &now.metadata) {
            (Some(then), Some(now)) => crate::dat::library_verification::same_file(then, now),
            (None, None) => true,
            _ => false,
        };
        same_metadata
            && match (&self.proof, &now.proof) {
                (Some(then), Some(now)) => identity_matches(then, now),
                (None, None) => true,
                _ => false,
            }
    }
}

thread_local! {
    static READS: RefCell<Option<Reads>> = const { RefCell::new(None) };
}

/// Keeps what was read on this thread until dropped.
pub(crate) struct Screening {
    /// The reads are per thread, so this must be dropped where it began.
    _same_thread: std::marker::PhantomData<*const ()>,
}

impl Screening {
    pub(crate) fn begin() -> Self {
        READS.with_borrow_mut(|reads| *reads = Some(Reads::default()));
        Self {
            _same_thread: std::marker::PhantomData,
        }
    }
}

impl Drop for Screening {
    fn drop(&mut self) {
        READS.with_borrow_mut(|reads| *reads = None);
    }
}

/// [`capture_identity`], without reading the file again when an earlier proof
/// in this screening still holds (see the module).
pub(super) fn identity(path: &Path) -> Option<ObjectIdentity> {
    let capture = || capture_identity(path).ok();
    if READS.with_borrow(Option::is_none) {
        return capture();
    }
    let looked = SystemTime::now();
    let Ok(before) = std::fs::symlink_metadata(path) else {
        return capture();
    };
    let same = |then: &Metadata| crate::dat::library_verification::same_file(then, &before);
    let known = READS.with_borrow(|reads| {
        let (then, identity) = reads.as_ref()?.proven.get(path)?;
        same(then).then(|| identity.clone())
    });
    if known.is_some() {
        return known;
    }
    let identity = capture()?;
    if settled(&before, looked)
        && storage_shows_every_change(path)
        && std::fs::symlink_metadata(path).is_ok_and(|after| same(&after))
    {
        READS.with_borrow_mut(|reads| {
            if let Some(reads) = reads.as_mut() {
                let kept = (before.clone(), identity.clone());
                reads.proven.insert(path.to_path_buf(), kept);
            }
        });
    }
    Some(identity)
}

/// Whether any later change to the file has to show in its times.
fn settled(meta: &Metadata, looked: SystemTime) -> bool {
    let looked = looked
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64);
    meta.mtime().max(meta.ctime()) < looked - SETTLED_SECONDS
}

/// What unpacking `path` found earlier in this screening, when `now` proves the
/// same content: the format and the result.
pub(super) fn recall(
    path: &Path,
    now: &ObjectIdentity,
) -> Option<(&'static str, ArchivePassOutcome)> {
    READS.with_borrow(|reads| {
        let (then, format, pass) = reads.as_ref()?.unpacked.get(path)?;
        identity_matches(then, now).then(|| (*format, pass.clone()))
    })
}

/// Whether a file that looks damaged can be read to its end, asked once for all
/// catalogues of a screening: `read` answers with the reason when it cannot.
/// A cancelled read is no answer, and one of a file that was replaced since
/// says nothing about the file there now. `proof` is what the audit that found
/// the damage proved about it.
pub(crate) fn read_through(
    path: &Path,
    proof: Option<&ObjectIdentity>,
    read: impl FnOnce() -> Result<Option<&'static str>, ()>,
) -> Option<&'static str> {
    let screening = READS.with_borrow(Option::is_some);
    let this = screening.then(|| ThisFile::now(path, proof));
    let known = READS.with_borrow(|reads| {
        let (then, answer) = reads.as_ref()?.read_through.get(path)?;
        then.is(this.as_ref()?).then_some(*answer)
    });
    if let Some(answer) = known {
        return answer;
    }
    #[cfg(test)]
    READ_THROUGH.with(|count| count.set(count.get() + 1));
    let answer = read().ok()?;
    READS.with_borrow_mut(|reads| {
        if let (Some(reads), Some(this)) = (reads.as_mut(), this) {
            reads
                .read_through
                .insert(path.to_path_buf(), (this, answer));
        }
    });
    answer
}

/// Whether nothing was cut short: another unpacking of the same content would
/// say the same. Damage, a password, a limit or a missing decoder is asked
/// again every time.
fn whole(pass: &ArchivePassOutcome) -> bool {
    use ArchiveMemberStatus as Status;
    pass.is_complete()
        && pass.members.len() == pass.total_members
        && pass.members.iter().all(|member| match member.status {
            Status::HashComplete => member.hashes.is_some(),
            Status::EmptyFile | Status::NestedArchive => true,
            Status::Encrypted
            | Status::UnsupportedCodec { .. }
            | Status::RefusedLimits { .. }
            | Status::Corrupt { .. }
            | Status::NotVerified { .. } => false,
        })
}

/// Whether the reason an archive or a file in it was not read is that the
/// program unpacking it took too long: as the error of that file, or of opening
/// the archive.
pub(crate) fn timed_out(detail: &str) -> bool {
    [RarError::Timeout.to_string(), LhaError::Timeout.to_string()]
        .iter()
        .any(|out| detail == out || detail == format!("Open {{ detail: {out:?} }}"))
}

/// Whether the unpacking was given up because it took too long.
pub(super) fn cut_by_a_timeout(pass: &ArchivePassOutcome) -> bool {
    match &pass.completion {
        ArchivePassCompletion::Incomplete {
            reason: ArchivePassStopReason::SourceError { detail },
        } => timed_out(detail),
        _ => false,
    }
}

/// How long one archive may take before that is noted while it still runs.
const LONG: std::time::Duration = std::time::Duration::from_secs(20);

/// What to do about an archive that takes long.
#[derive(Clone)]
struct Note {
    /// While it is still being read.
    write: std::sync::Arc<dyn Fn(&Path) + Send + Sync>,
    /// Its read is over, and it was not given up for taking too long.
    take_back: std::sync::Arc<dyn Fn(&Path) + Send + Sync>,
}

thread_local! {
    static NOTE: RefCell<Option<Note>> = const { RefCell::new(None) };
}

/// While alive, tells `write` about every archive on this thread that takes
/// [`LONG`], while it is still being read: EmuWiz closed in the middle would
/// otherwise start with the same archive again every time. A read that ended,
/// or was stopped in good order for a pause or a game, is no such try:
/// `take_back` is told.
pub(crate) struct NotingLongReads {
    _same_thread: std::marker::PhantomData<*const ()>,
}

impl NotingLongReads {
    pub(crate) fn begin(
        write: impl Fn(&Path) + Send + Sync + 'static,
        take_back: impl Fn(&Path) + Send + Sync + 'static,
    ) -> Self {
        let note = Note {
            write: std::sync::Arc::new(write),
            take_back: std::sync::Arc::new(take_back),
        };
        NOTE.with_borrow_mut(|slot| *slot = Some(note));
        Self {
            _same_thread: std::marker::PhantomData,
        }
    }
}

impl Drop for NotingLongReads {
    fn drop(&mut self) {
        NOTE.with_borrow_mut(|slot| *slot = None);
    }
}

/// Runs `read` of the archive at `path`; see [`NotingLongReads`]. `given_up`
/// says whether it took too long.
pub(super) fn noted_when_long<T>(
    path: &Path,
    given_up: impl FnOnce(&T) -> bool,
    read: impl FnOnce() -> T,
) -> T {
    let Some(note) = NOTE.with_borrow(Clone::clone) else {
        return read();
    };
    #[cfg(not(test))]
    let long = LONG;
    #[cfg(test)]
    let long = LONG_IN_TESTS.with(std::cell::Cell::get).unwrap_or(LONG);
    let write = note.write.as_ref();
    let (result, noted) = std::thread::scope(|scope| {
        // Dropped when the read is over, also when it panics.
        let (reading, over) = std::sync::mpsc::channel::<()>();
        let noting = scope.spawn(move || {
            let long = over.recv_timeout(long) == Err(std::sync::mpsc::RecvTimeoutError::Timeout);
            if long {
                write(path);
            }
            long
        });
        let result = read();
        drop(reading);
        (result, noting.join().unwrap_or(true))
    });
    if noted && !given_up(&result) {
        (note.take_back)(path);
    }
    result
}

/// Keeps `pass`, made from the content `identity` proves, for this screening.
pub(super) fn keep(
    path: &Path,
    identity: &ObjectIdentity,
    format: &'static str,
    pass: &ArchivePassOutcome,
) {
    #[cfg(test)]
    if KEEP_NOTHING.with(std::cell::Cell::get) {
        return;
    }
    // The proof of a link covers the link, not the file it leads to.
    if !(whole(pass) || cut_by_a_timeout(pass))
        || identity.kind != ObjectKind::RegularFile
        || identity.freshness.is_none()
    {
        return;
    }
    READS.with_borrow_mut(|reads| {
        let Some(reads) = reads.as_mut() else { return };
        if let Some((_, _, old)) = reads.unpacked.remove(path) {
            reads.members -= old.members.len();
        }
        if reads.members + pass.members.len() > MOST_MEMBERS {
            return;
        }
        reads.members += pass.members.len();
        let kept = (identity.clone(), format, pass.clone());
        reads.unpacked.insert(path.to_path_buf(), kept);
    });
}

#[cfg(test)]
thread_local! {
    /// Archives unpacked for one catalogue's audit, on this thread.
    pub(crate) static UNPACKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Files read through because they looked damaged, on this thread.
    pub(crate) static READ_THROUGH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Instead of [`LONG`].
    pub(crate) static LONG_IN_TESTS: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
    /// What unpacking an archive gives instead; `None` for an ordinary one.
    pub(crate) static PRETEND: RefCell<Option<Box<Pretended>>> = const { RefCell::new(None) };
    /// Unpacks for every catalogue again, to compare the answers.
    pub(crate) static KEEP_NOTHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) type Pretended = dyn Fn(
    &Path,
) -> Option<
    Result<ArchivePassOutcome, crate::dat::archive::ArchiveMemberSourceError>,
>;

/// Waits until files written before now can vouch for themselves.
#[cfg(test)]
pub(crate) fn let_files_settle() {
    std::thread::sleep(std::time::Duration::from_secs(SETTLED_SECONDS as u64 + 2));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::archive::{ArchiveMemberEvidence, ArchiveMemberHashes};
    use crate::dat::rename_apply::identity::full_reads;
    use crate::recovery::prepared_media::{FILESYSTEM_OVERRIDE, Filesystem};

    fn pass(statuses: &[ArchiveMemberStatus]) -> ArchivePassOutcome {
        let members: Vec<_> = statuses
            .iter()
            .enumerate()
            .map(|(index, status)| ArchiveMemberEvidence {
                archive_path: PathBuf::from("game.zip"),
                member_name_raw: b"a".to_vec(),
                member_name_display: "a".into(),
                index,
                logical_size: 1,
                is_nested_archive: false,
                status: status.clone(),
                hashes: (*status == ArchiveMemberStatus::HashComplete).then(|| {
                    ArchiveMemberHashes {
                        crc32: String::new(),
                        md5: String::new(),
                        sha1: String::new(),
                        sha256: String::new(),
                    }
                }),
            })
            .collect();
        ArchivePassOutcome {
            total_members: members.len(),
            members,
            completion: ArchivePassCompletion::Complete,
        }
    }

    struct Place {
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    fn place(content: &[u8]) -> Place {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.zip");
        std::fs::write(&path, content).unwrap();
        Place { _dir: dir, path }
    }

    /// Puts other content of the same size in place and restores the modified
    /// time, as `cp -p` or a patcher does.
    fn replace_keeping_time(path: &Path, content: &[u8]) {
        let old = std::fs::metadata(path).unwrap();
        assert_eq!(old.len(), content.len() as u64);
        std::fs::write(path, content).unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old.modified().unwrap())
            .unwrap();
        let new = std::fs::metadata(path).unwrap();
        assert_eq!(
            (old.ino(), old.mtime(), old.mtime_nsec()),
            (new.ino(), new.mtime(), new.mtime_nsec())
        );
    }

    #[test]
    fn a_result_is_used_only_in_its_screening_and_for_the_same_content() {
        let p = place(b"one");
        let one = capture_identity(&p.path).unwrap();
        let found = pass(&[ArchiveMemberStatus::HashComplete]);
        keep(&p.path, &one, "zip", &found);
        assert!(recall(&p.path, &one).is_none(), "no screening is running");
        let screening = Screening::begin();
        keep(&p.path, &one, "zip", &found);
        assert_eq!(recall(&p.path, &one), Some(("zip", found)));
        replace_keeping_time(&p.path, b"two");
        let two = identity(&p.path).unwrap();
        assert!(recall(&p.path, &two).is_none());
        drop(screening);
        assert!(recall(&p.path, &one).is_none());
    }

    #[test]
    fn an_unchanged_file_is_read_once_and_a_replaced_one_again() {
        let p = place(b"one");
        let_files_settle();
        let _screening = Screening::begin();
        let before = full_reads();
        let one = identity(&p.path).unwrap();
        for _ in 0..5 {
            assert_eq!(identity(&p.path).as_ref(), Some(&one));
        }
        assert_eq!(full_reads() - before, 1);
        replace_keeping_time(&p.path, b"two");
        let two = identity(&p.path).unwrap();
        assert!(!identity_matches(&one, &two));
        assert_eq!(full_reads() - before, 2);
    }

    /// Times move in ticks. A file changed within the same tick as the last
    /// change looks untouched, so times that fresh never vouch for it.
    #[test]
    fn a_file_changed_just_now_is_read_every_time() {
        let p = place(b"one");
        let _screening = Screening::begin();
        let before = full_reads();
        identity(&p.path).unwrap();
        identity(&p.path).unwrap();
        assert_eq!(full_reads() - before, 2);
        let meta = std::fs::metadata(&p.path).unwrap();
        let at = |after: u64| UNIX_EPOCH + std::time::Duration::from_secs(after);
        let changed = meta.ctime().max(meta.mtime()) as u64;
        assert!(!settled(&meta, at(changed)));
        assert!(!settled(&meta, at(changed + 2)));
        assert!(settled(&meta, at(changed + 3)));
    }

    /// There the times prove nothing: every use needs its own proof, and a
    /// change between two catalogues is seen.
    #[test]
    fn network_storage_is_proven_every_time() {
        let p = place(b"one");
        let_files_settle();
        FILESYSTEM_OVERRIDE.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|_| {
                Some(Filesystem {
                    id: None,
                    device: 1,
                })
            }));
        });
        let _screening = Screening::begin();
        let before = full_reads();
        let one = identity(&p.path).unwrap();
        keep(
            &p.path,
            &one,
            "zip",
            &pass(&[ArchiveMemberStatus::HashComplete]),
        );
        let again = identity(&p.path).unwrap();
        assert_eq!(full_reads() - before, 2);
        assert!(recall(&p.path, &again).is_some());
        replace_keeping_time(&p.path, b"two");
        let two = identity(&p.path).unwrap();
        assert!(recall(&p.path, &two).is_none());
        FILESYSTEM_OVERRIDE.with(|hook| *hook.borrow_mut() = None);
    }

    /// USB sticks and SD cards: no real change time, so the same rule.
    #[test]
    fn storage_without_change_times_is_proven_every_time() {
        use crate::identity_source::hashing::{FILESYSTEM_TYPE, WITHOUT_CHANGE_TIMES};
        let p = place(b"one");
        let_files_settle();
        for (name, kind) in WITHOUT_CHANGE_TIMES {
            FILESYSTEM_TYPE.with(|pretended| pretended.set(Some(kind)));
            let _screening = Screening::begin();
            let before = full_reads();
            identity(&p.path).unwrap();
            identity(&p.path).unwrap();
            assert_eq!(full_reads() - before, 2, "{name}");
        }
        // The same file on ext4 is proven once.
        FILESYSTEM_TYPE.with(|pretended| pretended.set(Some(0xef53)));
        let _screening = Screening::begin();
        let before = full_reads();
        identity(&p.path).unwrap();
        identity(&p.path).unwrap();
        assert_eq!(full_reads() - before, 1);
        FILESYSTEM_TYPE.with(|pretended| pretended.set(None));
    }

    #[test]
    fn only_an_archive_read_to_its_end_is_kept() {
        use ArchiveMemberStatus as Status;
        let p = place(b"one");
        let one = capture_identity(&p.path).unwrap();
        let _screening = Screening::begin();
        let kept = |found: &ArchivePassOutcome| {
            keep(&p.path, &one, "zip", found);
            recall(&p.path, &one).is_some()
        };
        let whole = [
            Status::HashComplete,
            Status::EmptyFile,
            Status::NestedArchive,
        ];
        for refused in [
            Status::Encrypted,
            Status::Corrupt {
                detail: "cut short".into(),
            },
            Status::RefusedLimits {
                reason: "member size",
            },
            Status::UnsupportedCodec { method: "x".into() },
            Status::NotVerified { reason: "a link" },
        ] {
            let mut statuses = whole.to_vec();
            statuses.push(refused.clone());
            assert!(!kept(&pass(&statuses)), "{refused:?}");
        }
        for reason in [
            ArchivePassStopReason::Cancelled,
            ArchivePassStopReason::RunLogicalBudget,
            ArchivePassStopReason::OuterFileChanged,
        ] {
            let mut cut = pass(&whole);
            cut.completion = ArchivePassCompletion::Incomplete { reason };
            assert!(!kept(&cut));
        }
        let mut missing = pass(&whole);
        missing.total_members += 1;
        assert!(!kept(&missing), "a file is missing from the result");
        assert!(kept(&pass(&whole)));
    }

    /// Another file in its place, with the modified time put back: the answer
    /// about the old one is not used.
    #[test]
    fn whether_a_file_can_be_read_is_asked_again_for_a_replaced_one() {
        let p = place(b"one");
        let_files_settle();
        let _screening = Screening::begin();
        let asked = std::cell::Cell::new(0);
        let ask = |answer| {
            read_through(&p.path, None, || {
                asked.set(asked.get() + 1);
                Ok(answer)
            })
        };
        assert_eq!(ask(None), None);
        assert_eq!(ask(Some("away")), None, "kept");
        assert_eq!(asked.get(), 1);
        replace_keeping_time(&p.path, b"two");
        assert_eq!(ask(Some("away")), Some("away"));
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn a_long_read_is_noted_while_it_runs_and_a_short_one_never() {
        let noted = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let to = noted.clone();
        let taken_back = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let back = taken_back.clone();
        let noting = NotingLongReads::begin(
            move |path| to.lock().unwrap().push(path.to_owned()),
            move |path| back.lock().unwrap().push(path.to_owned()),
        );
        noted_when_long(Path::new("short.rar"), |()| false, || {});
        LONG_IN_TESTS.with(|long| long.set(Some(std::time::Duration::ZERO)));
        for (number, (name, given_up)) in [("long.rar", true), ("sound.rar", false)]
            .into_iter()
            .enumerate()
        {
            noted_when_long(
                Path::new(name),
                |()| given_up,
                || {
                    let started = std::time::Instant::now();
                    while noted.lock().unwrap().len() <= number {
                        assert!(started.elapsed().as_secs() < 30, "not noted while it runs");
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    assert_eq!(taken_back.lock().unwrap().len(), 0, "not before it is over");
                },
            );
        }
        drop(noting);
        noted_when_long(
            Path::new("nobody asks.rar"),
            |()| false,
            || std::thread::sleep(std::time::Duration::from_millis(50)),
        );
        LONG_IN_TESTS.with(|long| long.set(None));
        let both = [PathBuf::from("long.rar"), PathBuf::from("sound.rar")];
        assert_eq!(*noted.lock().unwrap(), both);
        assert_eq!(*taken_back.lock().unwrap(), both[1..], "it was read whole");
    }

    /// Every list would wait as long again.
    #[test]
    fn an_archive_given_up_because_it_took_too_long_is_kept() {
        let p = place(b"one");
        let one = capture_identity(&p.path).unwrap();
        for (detail, kept) in [
            (RarError::Timeout.to_string(), true),
            (LhaError::Timeout.to_string(), true),
            ("7-Zip failed".to_string(), false),
        ] {
            let _screening = Screening::begin();
            let mut given_up = pass(&[ArchiveMemberStatus::HashComplete]);
            given_up.total_members = 5;
            given_up.completion = ArchivePassCompletion::Incomplete {
                reason: ArchivePassStopReason::SourceError {
                    detail: detail.clone(),
                },
            };
            keep(&p.path, &one, "rar", &given_up);
            assert_eq!(recall(&p.path, &one).is_some(), kept, "{detail}");
        }
    }

    #[test]
    fn a_link_is_not_kept_because_its_proof_covers_only_the_link() {
        let p = place(b"one");
        let link = p.path.with_file_name("link.zip");
        std::os::unix::fs::symlink(&p.path, &link).unwrap();
        let _screening = Screening::begin();
        let linked = identity(&link).unwrap();
        keep(
            &link,
            &linked,
            "zip",
            &pass(&[ArchiveMemberStatus::HashComplete]),
        );
        assert!(recall(&link, &linked).is_none());
    }

    #[test]
    fn what_is_kept_is_bounded() {
        let p = place(b"one");
        let one = capture_identity(&p.path).unwrap();
        let _screening = Screening::begin();
        let most = pass(&vec![ArchiveMemberStatus::EmptyFile; MOST_MEMBERS]);
        let more = pass(&vec![ArchiveMemberStatus::EmptyFile; MOST_MEMBERS + 1]);
        keep(&p.path, &one, "zip", &more);
        assert!(recall(&p.path, &one).is_none());
        keep(&p.path, &one, "zip", &most);
        assert!(recall(&p.path, &one).is_some());
        let other = Path::new("/another/game.zip");
        keep(other, &one, "zip", &pass(&[ArchiveMemberStatus::EmptyFile]));
        assert!(recall(other, &one).is_none(), "it is full");
        // The same archive again takes no second place.
        keep(&p.path, &one, "zip", &most);
        assert!(recall(&p.path, &one).is_some());
    }
}
