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
//!   the archive was read to its end or is one that is never read.
//!
//! What a catalogue says about it is never kept: each one judges for itself.
//! Saving a result is no screening, so it reads the file afresh as before.
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::dat::archive::{ArchiveMemberStatus, ArchivePassOutcome};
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
    /// Why a file that looked damaged could not be read through, if it could not.
    read_through: HashMap<PathBuf, Option<&'static str>>,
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
/// A cancelled read is no answer.
pub(crate) fn read_through(
    path: &Path,
    read: impl FnOnce() -> Result<Option<&'static str>, ()>,
) -> Option<&'static str> {
    let known = READS.with_borrow(|reads| reads.as_ref()?.read_through.get(path).copied());
    if let Some(answer) = known {
        return answer;
    }
    #[cfg(test)]
    READ_THROUGH.with(|count| count.set(count.get() + 1));
    let answer = read().ok()?;
    READS.with_borrow_mut(|reads| {
        if let Some(reads) = reads.as_mut() {
            reads.read_through.insert(path.to_path_buf(), answer);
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
    if !whole(pass) || identity.kind != ObjectKind::RegularFile || identity.freshness.is_none() {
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
    /// Unpacks for every catalogue again, to compare the answers.
    pub(crate) static KEEP_NOTHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Waits until files written before now can vouch for themselves.
#[cfg(test)]
pub(crate) fn let_files_settle() {
    std::thread::sleep(std::time::Duration::from_secs(SETTLED_SECONDS as u64 + 2));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::archive::{
        ArchiveMemberEvidence, ArchiveMemberHashes, ArchivePassCompletion, ArchivePassStopReason,
    };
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
