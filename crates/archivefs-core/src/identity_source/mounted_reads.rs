//! Checksums of games read through an archive mount.
//!
//! The program behind a mount can return the bytes of another place in the
//! archive, in full length and without an error. So what was read is
//! compared with the CRC-32 the archive itself keeps for the file
//! ([`Member::agrees`]): that catches wrong bytes whatever caused them, also
//! when another program was reading. The CRC-32 is the one made in the same
//! read as the other checksums; only the archive's own index is read besides,
//! once per archive.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::archive_member::{Format, MemberListing, detect_format, list_members};
use crate::dat::archive_mounts::ArchiveMounts;

/// What `statfs` reports for every FUSE mount.
const FUSE: u32 = 0x6573_5546;
/// How long the mount table is taken as read.
const MOUNTS_KEPT: Duration = Duration::from_secs(10);
/// The same for a page, which does not wait for a new look.
const LOADED_AGAIN_AFTER: Duration = Duration::from_secs(30);
/// Archives whose index is kept at a time.
const INDEXES_KEPT: usize = 8;
/// An uncompressed file up to this size is returned in one piece.
const ONE_PIECE: u64 = 4096;

/// The archive a file must take turns in, if any, and when that was looked up.
type LookedUp = HashMap<PathBuf, (Option<PathBuf>, Instant)>;
type MountsLoaded = (Instant, Arc<ArchiveMounts>);
/// An archive, what it was when it was listed, and its list.
type Listed = (PathBuf, Stamp, Option<Arc<Index>>);

static MOUNTS: Mutex<Option<MountsLoaded>> = Mutex::new(None);
/// With `None` for an archive that could not be listed, so that it is not
/// tried again for each of its games.
static INDEXES: Mutex<Vec<Listed>> = Mutex::new(Vec::new());
/// The archives a file is being read from now ([`Member::wait_for_turn`]),
/// with that file and how many hold it.
static READING: Mutex<BTreeMap<PathBuf, (PathBuf, usize)>> = Mutex::new(BTreeMap::new());
/// The archives a page, or a short read, could not read from just now, and
/// when that was. Each by itself: who waits for one never ends another wait.
static ASKED: Mutex<BTreeMap<PathBuf, Instant>> = Mutex::new(BTreeMap::new());
/// How long a check of many games lets a page that asked go first.
const PAGE_FIRST: Duration = Duration::from_millis(1500);

/// How long a short read waits for its turn. A long read gives way between two
/// blocks, so only a mount that has stopped answering takes this long.
const SHORT_READ_WAITS: Duration =
    Duration::from_secs(if cfg!(any(test, feature = "test-support")) {
        1
    } else {
        15
    });
/// How long a wait in vain counts for the next short reads of the archive.
const WAITED_LASTS: Duration = Duration::from_secs(30);
/// For each file a page asked for: the archive it is read from one at a time,
/// if that is so, and when this was looked up.
static LOOKED_UP: Mutex<Option<LookedUp>> = Mutex::new(None);
const LOOKED_UP_LASTS: Duration = Duration::from_secs(600);
const LOOKED_UP_AT_MOST: usize = 4096;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    pub(crate) static PRETENDED: std::cell::RefCell<Option<Arc<ArchiveMounts>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// What [`reads_right`] says of a pretended mount.
    static PRETENDED_RIGHT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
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
    let kept = || MOUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, mounts)) = kept().as_ref()
        && at.elapsed() < MOUNTS_KEPT
    {
        return mounts.clone();
    }
    // Loaded with the lock released: a page looks at what is kept meanwhile.
    let mounts = Arc::new(ArchiveMounts::load());
    *kept() = Some((Instant::now(), mounts.clone()));
    mounts
}

/// A file seen through an archive mount, with what its archive says of it.
pub(crate) struct Member {
    file: PathBuf,
    archive: PathBuf,
    crc32: Option<u32>,
    one_at_a_time: bool,
}

/// Whether the program behind a mount point reads right, and when that was
/// last asked.
static READS_RIGHT: Mutex<BTreeMap<PathBuf, (Instant, bool)>> = Mutex::new(BTreeMap::new());
/// What was found out about a running program, by its process and its start.
/// It stays true for as long as that process runs.
static FOUND_OUT: Mutex<BTreeMap<(u32, SystemTime), bool>> = Mutex::new(BTreeMap::new());

/// Whether every program that serves `path` was tried and reads a ZIP right,
/// so that its games need not be read one at a time. Not known counts as no.
/// May start a program once: never on the window's thread.
fn reads_right(mounts: &ArchiveMounts, path: &Path) -> bool {
    #[cfg(test)]
    if PRETENDED.with_borrow(Option::is_some) {
        return PRETENDED_RIGHT.get();
    }
    let Some(point) = mounts.point_of(path) else {
        return false;
    };
    let asked = || READS_RIGHT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((at, right)) = asked().get(point)
        && at.elapsed() < MOUNTS_KEPT
    {
        return *right;
    }
    let right = mounts.servers(path).is_some_and(|servers| {
        servers.iter().all(|server| {
            let found = || FOUND_OUT.lock().unwrap_or_else(PoisonError::into_inner);
            let key = (server.pid, server.since);
            if let Some(right) = found().get(&key) {
                return *right;
            }
            let answer = server.running.as_deref().and_then(|running| {
                crate::ratarmount_runtime::running_one_reads_right(
                    &server.command,
                    running,
                    server.since,
                )
            });
            if let Some(right) = answer {
                found().insert(key, right);
            }
            answer == Some(true)
        })
    });
    asked().insert(point.to_path_buf(), (Instant::now(), right));
    right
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
    let mounts = mounts_now();
    for origin in mounts.origins(path) {
        let Some(name) = origin.member.as_deref().and_then(Path::to_str) else {
            continue;
        };
        let index = index_of(&origin.file, cancel)?;
        match index.crc32.get(name) {
            Some(_) if found.is_some() => return None,
            Some(crc32) => {
                found = Some(Member {
                    file: path.to_path_buf(),
                    crc32: *crc32,
                    one_at_a_time: index.uncompressed && !reads_right(&mounts, path),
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
#[derive(Debug)]
pub(crate) struct Turn(Option<(PathBuf, PathBuf)>);

impl Turn {
    /// Between two blocks of a long read: a page that asked for another file
    /// of the archive reads first. Reading on afterwards where this read
    /// stopped is right: only a jump after another file was read is not, and
    /// the checksum compared at the end would show it. Comes back when the
    /// page is done, or when `cancel` is raised (the reader looks at it next).
    pub(crate) fn let_a_page_read(&mut self, cancel: Option<&AtomicBool>) {
        let Some((archive, file)) = self.0.clone() else {
            return;
        };
        let alone = READING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&archive)
            .is_some_and(|(_, holders)| *holders == 1);
        if !alone || !page_waits_for(&archive) {
            return;
        }
        *self = Turn(None);
        if let Some(turn) = wait_for(&archive, &file, cancel) {
            *self = turn;
        }
    }
}

fn page_waits_for(archive: &Path) -> bool {
    ASKED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(archive)
        .is_some_and(|at| at.elapsed() < PAGE_FIRST)
}

/// Waits for the turn to read `file` of `archive`, after any page that asked.
/// `None` when `cancel` was raised.
fn wait_for(archive: &Path, file: &Path, cancel: Option<&AtomicBool>) -> Option<Turn> {
    loop {
        if cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
            return None;
        }
        // Not before a reader that already holds this very file.
        let ours = READING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(archive)
            .is_some_and(|(now, _)| now == file);
        if (ours || !page_waits_for(archive))
            && let Some(turn) = take(archive, file)
        {
            return Some(turn);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The same file may be taken again: a worker that holds its turn for a game
/// calls others that take it too.
fn take(archive: &Path, file: &Path) -> Option<Turn> {
    let mut reading = READING.lock().unwrap_or_else(PoisonError::into_inner);
    match reading.get_mut(archive) {
        Some((now, holders)) if now == file => *holders += 1,
        Some(_) => return None,
        None => {
            reading.insert(archive.to_path_buf(), (file.to_path_buf(), 1));
        }
    }
    Some(Turn(Some((archive.to_path_buf(), file.to_path_buf()))))
}

/// Another file of the archive was being read all the while.
#[derive(Debug)]
pub(crate) struct NotNow;

pub(crate) const NOT_NOW: &str = "Another game in the same mounted archive was being read, so this one may not have been read reliably. Nothing was saved about it; try again in a moment.";

/// The turn for a short read of `path` (who is this game: Play's own checks,
/// Game Details, a scan), on a thread that may wait. It goes before a long
/// read, which lets it in between two blocks. After [`NotNow`] the file may be
/// read to compare it with what is known; nothing found so is saved, and what
/// is not found says nothing.
pub(crate) fn turn_for_a_short_read(path: &Path) -> Result<Option<Turn>, NotNow> {
    short_read_within(path, SHORT_READ_WAITS)
}

pub(crate) const NOT_AS_ARCHIVED: &str = "the mounted archive did not return this game as the archive on disk has it, so it was not started and nothing was copied or changed. Try again in a moment; if it stays so, mount the archive again, or the archive itself may be damaged.";

/// Reads `path` whole with `read` for something that is found again by its
/// contents (a private copy and the saves beside it): wrong bytes would name
/// another copy. `read` adds what it got to the CRC-32 it is given; there is
/// one only where the archive keeps something to compare with. Read once more
/// when it differs, then refused.
pub(crate) fn read_as_archived<T>(
    path: &Path,
    mut read: impl FnMut(Option<&mut super::hashing::Crc32>) -> Result<T, String>,
) -> Result<T, String> {
    let Some(member) = member_at(path, None) else {
        return read(None);
    };
    for _ in 0..2 {
        // Read without its turn after a wait in vain: compared all the same.
        let _turn = turn_for_a_short_read(path);
        if member.crc32.is_none() {
            return read(None);
        }
        let mut crc = super::hashing::Crc32::new();
        let found = read(Some(&mut crc))?;
        if member.agrees(&crc.finish_hex()) {
            return Ok(found);
        }
    }
    Err(NOT_AS_ARCHIVED.into())
}

/// Since when each short read waits for its turn, and how often a person said
/// not to wait any longer.
static WAITS: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
static NO_MORE_WAITING: AtomicU64 = AtomicU64::new(0);

/// For how long a short read has been waiting for its turn, if one is.
pub(crate) fn waiting_for() -> Option<Duration> {
    let waits = WAITS.lock().unwrap_or_else(PoisonError::into_inner);
    waits.iter().min().map(Instant::elapsed)
}

/// The short reads that wait now read without their turn.
pub(crate) fn wait_no_longer() {
    NO_MORE_WAITING.fetch_add(1, Ordering::Relaxed);
}

/// Noted in [`WAITS`] until dropped.
struct Waiting(Instant);

impl Waiting {
    fn since(now: Instant) -> Self {
        let mut waits = WAITS.lock().unwrap_or_else(PoisonError::into_inner);
        waits.push(now);
        Self(now)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waits = WAITS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = waits.iter().position(|since| *since == self.0) {
            waits.swap_remove(at);
        }
    }
}

fn short_read_within(path: &Path, limit: Duration) -> Result<Option<Turn>, NotNow> {
    let Some(member) = member_at(path, None).filter(|member| member.one_at_a_time) else {
        return Ok(None);
    };
    // One Play asks several times: it waits for the same archive once.
    static GAVE_UP: Mutex<Option<(PathBuf, Instant)>> = Mutex::new(None);
    let gave_up = || GAVE_UP.lock().unwrap_or_else(PoisonError::into_inner);
    let waited = gave_up()
        .as_ref()
        .is_some_and(|(archive, at)| *archive == member.archive && at.elapsed() < WAITED_LASTS);
    let until = Instant::now() + if waited { Duration::ZERO } else { limit };
    let told = NO_MORE_WAITING.load(Ordering::Relaxed);
    let mut noted = None;
    loop {
        {
            let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(turn) = take(&member.archive, &member.file) {
                asked.remove(&member.archive);
                drop(asked);
                gave_up().take_if(|(archive, _)| *archive == member.archive);
                return Ok(Some(turn));
            }
            asked.insert(member.archive.clone(), Instant::now());
        }
        if Instant::now() >= until || NO_MORE_WAITING.load(Ordering::Relaxed) != told {
            if !waited {
                *gave_up() = Some((member.archive, Instant::now()));
            }
            return Err(NotNow);
        }
        noted.get_or_insert_with(|| Waiting::since(Instant::now()));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A page's answer to "may `path` be read now?".
pub(crate) enum Now {
    /// Yes; keep the turn while reading.
    Yes(Option<Turn>),
    /// Another file of the same archive is being read.
    Busy,
    /// It has to be looked up first, off this thread ([`look_up`]).
    NotKnown,
}

/// Loads the mount table on a thread of its own, once at a time: a table that
/// does not come back never holds the window.
pub(crate) fn load_mounts() {
    static LOADING: AtomicBool = AtomicBool::new(false);
    if !LOADING.swap(true, Ordering::Relaxed) {
        let started = std::thread::Builder::new()
            .name("mount-table".into())
            .spawn(|| {
                mounts_now();
                LOADING.store(false, Ordering::Relaxed);
            });
        if started.is_err() {
            LOADING.store(false, Ordering::Relaxed);
        }
    }
}

/// For a page, which must not wait: reads nothing of any drive.
pub(crate) fn turn_now(path: &Path) -> Now {
    #[cfg(test)]
    if PRETENDED.with_borrow(Option::is_none) {
        return Now::Yes(None);
    }
    let held = MOUNTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    #[cfg(test)]
    let held = held.or_else(|| Some((Instant::now(), mounts_now())));
    #[cfg(test)]
    let held = held.map(|(at, _)| (at, mounts_now()));
    // A mount made since the last look is seen from the next question on.
    if held
        .as_ref()
        .is_none_or(|(at, _)| at.elapsed() >= LOADED_AGAIN_AFTER)
    {
        load_mounts();
    }
    // Not loaded yet (the moment the window is made): read as without this.
    let Some((_, mounts)) = held else {
        return Now::Yes(None);
    };
    if !mounts.covers(path) {
        return Now::Yes(None);
    }
    let looked_up = LOOKED_UP.lock().unwrap_or_else(PoisonError::into_inner);
    let Some((archive, _)) = looked_up
        .as_ref()
        .and_then(|all| all.get(path))
        .filter(|(_, at)| at.elapsed() < LOOKED_UP_LASTS)
    else {
        return Now::NotKnown;
    };
    let Some(archive) = archive else {
        return Now::Yes(None);
    };
    let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
    match take(archive, path) {
        Some(turn) => {
            asked.remove(archive);
            Now::Yes(Some(turn))
        }
        None => {
            asked.insert(archive.clone(), Instant::now());
            Now::Busy
        }
    }
}

/// Looks up what [`turn_now`] has to know of `path`. Reads the archive's
/// index, so never on the window's thread.
pub(crate) fn look_up(path: &Path) {
    mounts_now();
    let archive = member_at(path, None)
        .filter(|member| member.one_at_a_time)
        .map(|member| member.archive);
    let mut looked_up = LOOKED_UP.lock().unwrap_or_else(PoisonError::into_inner);
    let all = looked_up.get_or_insert_default();
    if all.len() >= LOOKED_UP_AT_MOST {
        all.clear();
    }
    all.insert(path.to_path_buf(), (archive, Instant::now()));
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some((archive, _)) = &self.0 {
            let mut reading = READING.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, holders)) = reading.get_mut(archive) {
                *holders -= 1;
                if *holders == 0 {
                    reading.remove(archive);
                }
            }
        }
    }
}

impl Member {
    /// Some versions of Python's ZIP reader return wrong bytes of an
    /// uncompressed file when another file of the same ZIP is read in
    /// between. So of such a ZIP, and of no other archive, EmuWiz reads one
    /// file at a time, unless the program that serves the mount was tried and
    /// reads right ([`reads_right`]). It cannot hold back other programs;
    /// [`Self::agrees`] is what protects.
    /// `None` when `cancel` was raised while waiting.
    pub(crate) fn wait_for_turn(&self, cancel: Option<&AtomicBool>) -> Option<Turn> {
        if !self.one_at_a_time {
            return Some(Turn(None));
        }
        wait_for(&self.archive, &self.file, cancel)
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

    /// A page is told at once, goes before the next game of a long check, and
    /// may read on through others that take the turn for the same game.
    #[test]
    fn a_page_waits_for_nothing_and_goes_first() {
        let dir = tempfile::tempdir().unwrap();
        let (point, zip) = (dir.path().join("view"), dir.path().join("games.zip"));
        stored_zip(&zip, &[("A.bin", &[7; 9000]), ("B.bin", b"b")]);
        pretend(&point, &zip);
        let (a, b) = (point.join("A.bin"), point.join("B.bin"));
        assert!(matches!(turn_now(&zip), Now::Yes(None)), "not in a mount");
        assert!(matches!(turn_now(&b), Now::NotKnown));
        look_up(&b);
        let member = |path: &Path| member_at(path, None).unwrap();
        let checking = member(&a).wait_for_turn(None).unwrap();
        assert!(matches!(turn_now(&b), Now::Busy));
        drop(checking);
        // The check would take its next game now: the page comes first.
        let (sent, got) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let next = member(&a);
            scope.spawn(move || sent.send(next.wait_for_turn(None).is_some()).unwrap());
            let Now::Yes(Some(page)) = turn_now(&b) else {
                panic!("the page may read");
            };
            let again = member(&b).wait_for_turn(None).unwrap();
            drop(page);
            assert!(got.recv_timeout(Duration::from_millis(300)).is_err());
            drop(again);
            assert_eq!(got.recv_timeout(Duration::from_secs(20)), Ok(true));
        });
    }

    /// Play's own check waits a while for its turn, and says so when it does
    /// not come; the turn its caller holds for the same game is no obstacle.
    #[test]
    fn a_short_read_waits_for_its_turn_and_says_when_it_did_not_come() {
        let dir = tempfile::tempdir().unwrap();
        let (point, zip) = (dir.path().join("view"), dir.path().join("games.zip"));
        stored_zip(&zip, &[("A.bin", &[7; 9000]), ("B.bin", b"b")]);
        pretend(&point, &zip);
        let (a, b) = (point.join("A.bin"), point.join("B.bin"));
        let short = |path: &Path| short_read_within(path, Duration::from_millis(100));
        assert!(matches!(short(&zip), Ok(None)), "not in a mount");
        let held = member_at(&a, None).unwrap().wait_for_turn(None).unwrap();
        assert!(matches!(short(&a), Ok(Some(_))), "the same game");
        // Seen while it waits, and ended by the person.
        let mounts = PRETENDED.with_borrow(Clone::clone);
        std::thread::scope(|scope| {
            let waiting = scope.spawn(|| {
                PRETENDED.set(mounts);
                let asked = Instant::now();
                let answer = short_read_within(&b, Duration::from_secs(60));
                (answer.is_err(), asked.elapsed())
            });
            while waiting_for().is_none() && !waiting.is_finished() {
                std::thread::sleep(Duration::from_millis(5));
            }
            // Again until it ends: another test may have been the one seen.
            while !waiting.is_finished() {
                wait_no_longer();
                std::thread::sleep(Duration::from_millis(5));
            }
            let (refused, after) = waiting.join().unwrap();
            assert!(refused && after < Duration::from_secs(40), "{after:?}");
        });
        assert!(short(&b).is_err());
        std::fs::create_dir(&point).unwrap();
        std::fs::write(&b, b"b").unwrap();
        let inspect =
            || crate::game_identity::inspect_catalogued_game_identity(&b, Some("PlayStation"));
        assert!(inspect().read_out_of_turn());
        drop(held);
        assert!(!inspect().read_out_of_turn());
        assert!(matches!(short(&b), Ok(Some(_))));
    }

    /// A long read stops between two blocks for a page, then goes on.
    #[test]
    fn a_long_read_lets_a_page_in_between_two_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let (point, zip) = (dir.path().join("view"), dir.path().join("games.zip"));
        stored_zip(&zip, &[("A.bin", &[7; 9000]), ("B.bin", b"b")]);
        pretend(&point, &zip);
        let (a, b) = (point.join("A.bin"), point.join("B.bin"));
        look_up(&b);
        let mut long = member_at(&a, None).unwrap().wait_for_turn(None).unwrap();
        long.let_a_page_read(None);
        assert!(
            matches!(turn_now(&b), Now::Busy),
            "nobody asked: it kept on"
        );
        let (sent, got) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                long.let_a_page_read(None);
                sent.send(long).unwrap();
            });
            let until = Instant::now() + Duration::from_secs(20);
            let page = loop {
                match turn_now(&b) {
                    Now::Yes(Some(turn)) => break turn,
                    _ => assert!(Instant::now() < until, "the page never got its turn"),
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            assert!(got.recv_timeout(Duration::from_millis(300)).is_err());
            drop(page);
            let long = got.recv_timeout(Duration::from_secs(20)).unwrap();
            assert!(matches!(turn_now(&b), Now::Busy), "it reads on");
            drop(long);
        });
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

        let _read = member("A.iso").wait_for_turn(None).unwrap();
        let started = Instant::now();
        assert!(play().is_ok(), "read without its turn");
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(session_read(&point.join("B.iso")).is_none());
        // Wrong bytes are not taken for the game, with a turn or without.
        std::fs::write(point.join("B.iso"), b"the gone").unwrap();
        assert!(play().unwrap_err().detail().contains("not reliable"));
    }

    /// Between two games of a long check the short read that waits comes first.
    #[test]
    fn a_short_read_goes_before_the_next_game_of_a_check() {
        let dir = tempfile::tempdir().unwrap();
        let (point, zip) = (dir.path().join("view"), dir.path().join("games.zip"));
        stored_zip(
            &zip,
            &[("A.iso", &[7; 9000]), ("B.iso", b"b"), ("C.iso", b"c")],
        );
        pretend(&point, &zip);
        let (a, b) = (point.join("A.iso"), point.join("B.iso"));
        // Another game than the one being read: that one is never waited for.
        let next = member_at(&point.join("C.iso"), None).unwrap();
        let read = member_at(&a, None).unwrap().wait_for_turn(None).unwrap();
        let mounts = PRETENDED.with_borrow(Clone::clone);
        let order = Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                PRETENDED.set(mounts);
                // Again when another test ended all waits.
                let turn = loop {
                    if let Ok(turn) = short_read_within(&b, Duration::from_secs(60)) {
                        break turn;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                };
                order.lock().unwrap().push("play");
                std::thread::sleep(Duration::from_millis(200));
                drop(turn);
            });
            while !page_waits_for(&zip) {
                std::thread::sleep(Duration::from_millis(1));
            }
            scope.spawn(|| {
                let turn = next.wait_for_turn(None);
                order.lock().unwrap().push("check");
                drop(turn);
            });
            std::thread::sleep(Duration::from_millis(100));
            drop(read);
        });
        assert_eq!(*order.lock().unwrap(), ["play", "check"]);
    }

    /// What a private copy is named by is read again when it differs from the
    /// archive, and refused when it still does.
    #[test]
    fn a_game_is_kept_only_as_its_archive_has_it() {
        let dir = tempfile::tempdir().unwrap();
        let (point, zip) = (dir.path().join("view"), dir.path().join("games.zip"));
        stored_zip(&zip, &[("A.hdf", b"the right bytes")]);
        pretend(&point, &zip);
        let times = std::cell::Cell::new(0);
        let read = |answers: [&'static [u8]; 2], path: &Path| {
            times.set(0);
            read_as_archived(path, |crc| {
                let bytes = answers[times.replace(times.get() + 1)];
                if let Some(crc) = crc {
                    crc.update(bytes);
                }
                Ok(bytes)
            })
        };
        let (right, wrong): (&[u8], &[u8]) = (b"the right bytes", b"the wrong bytes");
        let game = point.join("A.hdf");
        assert_eq!(read([right, wrong], &game), Ok(right));
        assert_eq!(times.get(), 1);
        assert_eq!(read([wrong, right], &game), Ok(right));
        assert_eq!(
            read([wrong, wrong], &game),
            Err(NOT_AS_ARCHIVED.to_string())
        );
        assert_eq!(times.get(), 2);
        // Nothing to compare with: read once, as ever.
        assert_eq!(
            read([wrong, right], &dir.path().join("loose.hdf")),
            Ok(wrong)
        );
    }

    /// A mount whose program reads right is read by several at once; what is
    /// read is compared all the same.
    #[test]
    fn a_mount_that_reads_right_makes_nobody_wait() {
        let dir = tempfile::tempdir().unwrap();
        let (point, zip) = (dir.path().join("view"), dir.path().join("games.zip"));
        std::fs::create_dir(&point).unwrap();
        stored_zip(&zip, &[("A.bin", &[7; 9000]), ("B.bin", b"b")]);
        pretend(&point, &zip);
        PRETENDED_RIGHT.set(true);
        let (a, b) = (point.join("A.bin"), point.join("B.bin"));
        let _first = member_at(&a, None).unwrap().wait_for_turn(None).unwrap();
        assert!(member_at(&b, None).unwrap().wait_for_turn(None).is_some());
        assert!(matches!(turn_for_a_short_read(&b), Ok(None)));
        look_up(&b);
        assert!(matches!(turn_now(&b), Now::Yes(None)));
        std::fs::write(&b, b"x").unwrap();
        let read = hash_file(&b, &TrustedRoots::none(), None);
        assert!(read.unwrap_err().detail().contains("not reliable"));
        PRETENDED_RIGHT.set(false);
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
