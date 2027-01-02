//! Checksums of games read through an archive mount.
//!
//! The program behind a mount can return the bytes of another place in the
//! archive, in full length and without an error. So what was read is
//! compared with the CRC-32 the archive itself keeps for the file
//! ([`Member::agrees`]): that catches wrong bytes whatever caused them, also
//! when another program was reading. The CRC-32 is the one made in the same
//! read as the other checksums; only the archive's own index is read besides,
//! once per archive.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::archive_member::{Format, MemberListing, detect_format, list_members};
use crate::dat::archive_mounts::ArchiveMounts;

/// What `statfs` reports for every FUSE mount.
const FUSE: u32 = 0x6573_5546;
/// How long the mount table is taken as read.
const MOUNTS_KEPT: Duration = Duration::from_secs(10);
/// Archives whose index is kept at a time.
const INDEXES_KEPT: usize = 8;
/// An uncompressed file up to this size is returned in one piece.
const ONE_PIECE: u64 = 4096;

type MountsLoaded = (Instant, Arc<ArchiveMounts>);
/// An archive, what it was when it was listed, and its list.
type Listed = (PathBuf, Stamp, Option<Arc<Index>>);

static MOUNTS: Mutex<Option<MountsLoaded>> = Mutex::new(None);
/// With `None` for an archive that could not be listed, so that it is not
/// tried again for each of its games.
static INDEXES: Mutex<Vec<Listed>> = Mutex::new(Vec::new());
/// The archives a file is being read from now ([`Member::wait_for_turn`]).
static READING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());
/// The archives Play waits for ([`Member::turn_to_play`]).
static PLAY_WAITS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
/// How long Play waits for a game that is being read.
const PLAY_WAITS_FOR: Duration =
    Duration::from_secs(if cfg!(any(test, feature = "test-support")) {
        1
    } else {
        15
    });

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub(crate) static PRETENDED: std::cell::RefCell<Option<Arc<ArchiveMounts>>> =
        const { std::cell::RefCell::new(None) };
}

type Stamp = (u64, Option<SystemTime>);

/// What an archive's own index says.
struct Index {
    /// The stored CRC-32 by name; `None` for a name that comes twice, is
    /// encrypted or has none: nothing to compare with.
    crc32: HashMap<String, Option<u32>>,
    /// A ZIP with an uncompressed file of more than one piece.
    uncompressed: bool,
    truncated: bool,
}

fn index_of(archive: &Path, cancel: &AtomicBool) -> Option<Arc<Index>> {
    let seen = std::fs::metadata(archive).ok()?;
    let stamp = (seen.len(), seen.modified().ok());
    let kept = || INDEXES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((_, _, index)) = kept()
        .iter()
        .find(|(path, at, _)| path == archive && *at == stamp)
    {
        return index.clone();
    }
    // No other format keeps a checksum per file, and the list of a TAR can
    // only be made by going through all of it.
    let listed = matches!(
        detect_format(archive),
        Ok(Format::Zip | Format::SevenZip | Format::Rar)
    )
    .then(|| list_members(archive, cancel).ok())
    .flatten();
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let index = listed.map(|listing| Arc::new(compared_by(archive, listing)));
    let mut all = kept();
    all.retain(|(path, _, _)| path != archive);
    if all.len() >= INDEXES_KEPT {
        all.remove(0);
    }
    all.push((archive.to_path_buf(), stamp, index.clone()));
    index
}

fn compared_by(archive: &Path, listing: MemberListing) -> Index {
    let mut crc32 = HashMap::new();
    for member in listing.members.into_iter().filter(|member| !member.is_dir) {
        let usable = member
            .crc32
            .filter(|_| !member.encrypted && !member.is_link);
        crc32
            .entry(member.name)
            .and_modify(|twice| *twice = None)
            .or_insert(usable);
    }
    Index {
        crc32,
        uncompressed: listing.format == Format::Zip && holds_uncompressed(archive),
        truncated: listing.truncated,
    }
}

fn holds_uncompressed(archive: &Path) -> bool {
    let Some(mut zip) = std::fs::File::open(archive)
        .ok()
        .and_then(|file| crate::zip_open::open_zip(file).ok())
    else {
        return false;
    };
    (0..zip.len()).any(|index| {
        zip.by_index_raw(index).is_ok_and(|entry| {
            entry.compression() == zip::CompressionMethod::Stored && entry.size() > ONE_PIECE
        })
    })
}

fn mounts_now() -> Arc<ArchiveMounts> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(mounts) = PRETENDED.with_borrow(Clone::clone) {
        return mounts;
    }
    let mut kept = MOUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, mounts)) = kept.as_ref()
        && at.elapsed() < MOUNTS_KEPT
    {
        return mounts.clone();
    }
    let mounts = Arc::new(ArchiveMounts::load());
    *kept = Some((Instant::now(), mounts.clone()));
    mounts
}

/// A file seen through an archive mount, with what its archive says of it.
pub(crate) struct Member {
    archive: PathBuf,
    crc32: Option<u32>,
    one_at_a_time: bool,
}

/// `path` as its archive knows it; `None` when it is not in an archive mount
/// or it cannot be told which one archive it is from.
pub(crate) fn member_at(path: &Path, cancel: Option<&AtomicBool>) -> Option<Member> {
    #[cfg(any(test, feature = "test-support"))]
    let pretended = PRETENDED.with_borrow(Option::is_some);
    #[cfg(not(any(test, feature = "test-support")))]
    let pretended = false;
    if !pretended && super::hashing::filesystem_type(path) != Some(FUSE) {
        return None;
    }
    let never = AtomicBool::new(false);
    let cancel = cancel.unwrap_or(&never);
    let mut found = None;
    for origin in mounts_now().origins(path) {
        let Some(name) = origin.member.as_deref().and_then(Path::to_str) else {
            continue;
        };
        let index = index_of(&origin.file, cancel)?;
        match index.crc32.get(name) {
            Some(_) if found.is_some() => return None,
            Some(crc32) => {
                found = Some(Member {
                    crc32: *crc32,
                    one_at_a_time: index.uncompressed,
                    archive: origin.file,
                });
            }
            None if index.truncated => return None,
            None => {}
        }
    }
    found
}

/// Held while a file of one archive is read.
pub(crate) struct Turn(Option<PathBuf>);

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(archive) = &self.0 {
            READING
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(archive);
        }
    }
}

impl Member {
    /// TEMPORARY, until the mount program is corrected: Python 3.12's ZIP
    /// reader returns wrong bytes of an uncompressed file when another file
    /// of the same ZIP is read in between. So of such a ZIP, and of no other
    /// archive, EmuWiz reads one file at a time for a checksum. It cannot
    /// hold back other programs; [`Self::agrees`] is what protects.
    /// `None` when `cancel` was raised while waiting.
    pub(crate) fn wait_for_turn(&self, cancel: Option<&AtomicBool>) -> Option<Turn> {
        if !self.one_at_a_time {
            return Some(Turn(None));
        }
        loop {
            if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
                return None;
            }
            // Play goes first: a check of many games takes one after the other.
            let play_waits = PLAY_WAITS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&self.archive);
            if !play_waits && let Some(turn) = self.take() {
                return Some(turn);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn take(&self) -> Option<Turn> {
        READING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(self.archive.clone())
            .then(|| Turn(Some(self.archive.clone())))
    }

    /// The turn for Play, which a check of other games must not hold up: it
    /// goes before those that wait, and waits a short while at most. After
    /// `None` the game is read all the same; [`Self::agrees`] protects.
    pub(crate) fn turn_to_play(&self) -> Option<Turn> {
        struct Waits<'a>(&'a PathBuf);
        impl Drop for Waits<'_> {
            fn drop(&mut self) {
                let mut waits = PLAY_WAITS.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(at) = waits.iter().position(|archive| archive == self.0) {
                    waits.swap_remove(at);
                }
            }
        }
        if !self.one_at_a_time {
            return Some(Turn(None));
        }
        PLAY_WAITS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(self.archive.clone());
        let _waits = Waits(&self.archive);
        let until = Instant::now() + PLAY_WAITS_FOR;
        loop {
            if let Some(turn) = self.take() {
                return Some(turn);
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether the CRC-32 just read (`crc32`, in hex) is the one the archive
    /// keeps. True also when it keeps none: nothing to compare with.
    pub(crate) fn agrees(&self, crc32: &str) -> bool {
        self.crc32
            .is_none_or(|kept| u32::from_str_radix(crc32, 16) == Ok(kept))
    }
}

/// Test-only: folder `point` stands for a mount that shows archive `zip`.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn pretend(point: &Path, zip: &Path) {
    let mounts = ArchiveMounts::parse_with(
        &format!(
            "36 35 98:0 / / rw - ext4 /dev/sda1 rw\n\
             77 36 0:50 / {} rw - fuse FuseMount rw\n",
            point.display()
        ),
        &[vec![
            "/usr/bin/python3".into(),
            "/usr/local/bin/ratarmount".into(),
            zip.display().to_string(),
            point.display().to_string(),
        ]],
    );
    PRETENDED.set(Some(Arc::new(mounts)));
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn stored_zip(path: &Path, files: &[(&str, &[u8])]) {
    use std::io::Write as _;
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in files {
        zip.start_file(*name, options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
}

/// Test-only: a mounted ZIP of which another game is being read.
#[cfg(any(test, feature = "test-support"))]
pub mod for_tests {
    use super::*;

    /// The other game is read until this is dropped.
    pub struct Reading(#[allow(dead_code)] Turn);

    /// From now on folder `point` stands, on this thread, for the mount of a
    /// new archive `zip` with `files` stored uncompressed, and `name`, one of
    /// them, is being read.
    pub fn another_game_is_read(
        point: &Path,
        zip: &Path,
        files: &[(&str, &[u8])],
        name: &str,
    ) -> Reading {
        stored_zip(zip, files);
        pretend(point, zip);
        let member = member_at(&point.join(name), None).expect("in the mount");
        assert!(member.one_at_a_time);
        Reading(member.wait_for_turn(None).expect("nobody else reads it"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity_source::hashing::{HashRefusal, hash_file};
    use crate::safe_read::TrustedRoots;

    /// Wrong bytes of the right length from a mount give no checksum at all:
    /// nothing that could be saved or taken for "not in the catalogue".
    #[test]
    fn bytes_that_disagree_with_the_archive_give_no_checksum() {
        let dir = tempfile::tempdir().unwrap();
        let (point, zip) = (dir.path().join("view"), dir.path().join("games.zip"));
        std::fs::create_dir(&point).unwrap();
        stored_zip(&zip, &[("A.bin", b"the right bytes"), ("B.bin", b"other")]);
        pretend(&point, &zip);
        let read = |name: &str| hash_file(&point.join(name), &TrustedRoots::none(), None);

        std::fs::write(point.join("A.bin"), b"the right bytes").unwrap();
        assert!(read("A.bin").is_ok());
        std::fs::write(point.join("A.bin"), b"the wrong bytes").unwrap();
        let refused = read("A.bin").unwrap_err();
        assert!(matches!(refused, HashRefusal::ReadFailed { .. }));
        assert!(refused.detail().contains("not reliable"), "{refused:?}");
        // Not in the archive's index: nothing to compare with, no refusal.
        std::fs::write(point.join("loose.bin"), b"anything").unwrap();
        assert!(read("loose.bin").is_ok());
    }

    /// Only a ZIP with an uncompressed file of more than one piece waits.
    #[test]
    fn only_a_zip_with_uncompressed_files_is_read_one_file_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let (point, zip) = (dir.path().join("view"), dir.path().join("games.zip"));
        let member = |name: &str| member_at(&point.join(name), None).expect("in the mount");
        stored_zip(&zip, &[("A.bin", &[7; 9000]), ("B.bin", b"b")]);
        pretend(&point, &zip);
        assert!(member_at(&zip, None).is_none(), "the archive itself is not");
        let first = member("A.bin").wait_for_turn(None).unwrap();
        // A stop is not made to wait.
        let stopped = AtomicBool::new(true);
        assert!(member("B.bin").wait_for_turn(Some(&stopped)).is_none());
        let (sent, got) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let other = member("B.bin");
            scope.spawn(move || sent.send(other.wait_for_turn(None).is_some()).unwrap());
            assert!(got.recv_timeout(Duration::from_millis(300)).is_err());
            drop(first);
            assert_eq!(got.recv_timeout(Duration::from_secs(20)), Ok(true));
        });

        // Uncompressed files of one piece only: nobody waits.
        let small = dir.path().join("small.zip");
        stored_zip(&small, &[("A.bin", b"a"), ("B.bin", b"b")]);
        pretend(&point, &small);
        let _first = member("A.bin").wait_for_turn(None).unwrap();
        assert!(member("B.bin").wait_for_turn(None).is_some());
    }

    /// Play waits a short while, goes before a check of other games, and what
    /// it read without its turn is not remembered.
    #[test]
    fn play_goes_first_and_never_waits_for_a_whole_check() {
        use crate::identity_source::hashing::{hash_file_to_play, session_read};
        let dir = tempfile::tempdir().unwrap();
        let (point, zip) = (dir.path().join("view"), dir.path().join("games.zip"));
        std::fs::create_dir(&point).unwrap();
        std::fs::write(point.join("B.iso"), b"the game").unwrap();
        stored_zip(&zip, &[("A.iso", &[7; 9000]), ("B.iso", b"the game")]);
        pretend(&point, &zip);
        let member = |name: &str| member_at(&point.join(name), None).expect("in the mount");
        let play = || hash_file_to_play(&point.join("B.iso"), &TrustedRoots::none());

        let read = member("A.iso").wait_for_turn(None).unwrap();
        let started = Instant::now();
        assert!(play().is_ok(), "read without its turn");
        assert!(started.elapsed() >= PLAY_WAITS_FOR);
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(session_read(&point.join("B.iso")).is_none());
        // Wrong bytes are not taken for the game, with a turn or without.
        std::fs::write(point.join("B.iso"), b"the gone").unwrap();
        assert!(play().unwrap_err().detail().contains("not reliable"));

        // A check that waits for its next game lets Play in before it.
        let (next, mine) = (member("A.iso"), member("B.iso"));
        let (sent, got) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let play_sent = sent.clone();
            scope.spawn(move || {
                let turn = mine.turn_to_play();
                play_sent.send(("play", turn.is_some())).unwrap();
                std::thread::sleep(Duration::from_millis(200));
            });
            while !PLAY_WAITS.lock().unwrap().contains(&zip) {
                std::thread::sleep(Duration::from_millis(1));
            }
            scope.spawn(move || {
                let turn = next.wait_for_turn(None);
                sent.send(("check", turn.is_some())).unwrap();
            });
            std::thread::sleep(Duration::from_millis(40));
            drop(read);
            let soon = Duration::from_secs(20);
            assert_eq!(got.recv_timeout(soon), Ok(("play", true)));
            assert_eq!(got.recv_timeout(soon), Ok(("check", true)));
        });
    }

    /// A TAR keeps no checksums, and listing it would read all of it.
    #[test]
    fn a_tar_is_not_gone_through_for_a_checksum_it_does_not_have() {
        let dir = tempfile::tempdir().unwrap();
        let (point, archive) = (dir.path().join("view"), dir.path().join("games.tar"));
        let mut tar = tar::Builder::new(std::fs::File::create(&archive).unwrap());
        let mut header = tar::Header::new_ustar();
        header.set_size(1);
        header.set_cksum();
        tar.append_data(&mut header, "A.bin", &b"a"[..]).unwrap();
        tar.finish().unwrap();
        pretend(&point, &archive);
        assert_eq!(detect_format(&archive), Ok(Format::Tar));
        assert!(index_of(&archive, &AtomicBool::new(false)).is_none());
        assert!(member_at(&point.join("A.bin"), None).is_none());
    }
}
