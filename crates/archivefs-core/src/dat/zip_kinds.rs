//! What kinds of file each ZIP of a library holds, kept between starts.
//!
//! Planning ("Finding out which games to identify") asks of every ZIP whether
//! any installed catalogue could list its contents. That means opening it: tens
//! of thousands of files, at every start. The answer is kept in a notes file
//! beside the library database, so an unchanged ZIP is opened once.
//!
//! Two rules keep a note from ever hiding something:
//!
//! * A note says what is *in the ZIP*, never what a catalogue said about it.
//!   The question is answered from it against the catalogues installed now, so
//!   a new, changed or removed catalogue counts at once.
//! * A note holds only while the file itself, looked at now, has the same
//!   inode, size, modified time and change time. The change time also moves
//!   when a file is replaced by another of the same size and modified time.
//!   Network and FUSE storage, and the FAT and exFAT of USB sticks and SD
//!   cards, cannot show that: a note about a file there lasts only until EmuWiz
//!   closes and is never written.
//!
//! The notes are no evidence and no part of the library: they can be removed at
//! any time, a damaged line is skipped, and when they cannot be written the
//! ZIPs are simply opened again next time.
use std::collections::{BTreeSet, HashMap};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::reaudit::KINDS_NEEDING_THEIR_OWN_LIST;
use crate::identity_source::hashing::storage_shows_every_change;

/// Changes whenever the meaning of a line does; older notes are then dropped.
const VERSION: u32 = 1;
/// A file changed this recently could change again without its times moving, so
/// it is judged but not noted.
const SETTLED_AFTER: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 3 });
/// Notes are written in portions, so closing EmuWiz early loses little.
const PORTION: usize = 256;
const PORTION_EVERY: Duration = Duration::from_secs(10);
/// Beyond these the notes start over.
const MOST_NOTES: usize = 1_000_000;
const MOST_BYTES: u64 = 512 * 1024 * 1024;

/// Inode, size, modified time and change time (seconds, nanoseconds).
type Stamp = (u64, u64, i64, i64, i64, i64);

fn stamp(meta: &Metadata) -> Stamp {
    (
        meta.ino(),
        meta.size(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

/// The stamp without the inode, which means nothing on FUSE: there it can be
/// another one each time the same file is looked up.
fn without_inode(stamp: Stamp) -> Stamp {
    (0, stamp.1, stamp.2, stamp.3, stamp.4, stamp.5)
}

/// A member's size and modified time with, in place of its inode and change
/// time (which FUSE cannot be trusted with), the digest of the archives the
/// collection is made from.
fn backed(stamp: Stamp, backing: u64) -> Stamp {
    (0, stamp.1, stamp.2, stamp.3, backing as i64, 1)
}

/// A digest of the archives behind a local archive collection, each as its
/// own filesystem shows it (device, inode, size, modified and change time).
/// `None` when one cannot be looked at, or the mount names none: then no
/// note about its ZIPs is kept.
pub(crate) fn backing_digest(sources: &[PathBuf]) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    if sources.is_empty() {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for source in sources {
        let meta = std::fs::metadata(source).ok()?;
        (
            source,
            meta.dev(),
            meta.ino(),
            meta.size(),
            meta.mtime(),
            meta.mtime_nsec(),
            meta.ctime(),
            meta.ctime_nsec(),
        )
            .hash(&mut hasher);
    }
    Some(hasher.finish())
}

/// `None`: it holds a file no list is needed for (or nothing at all), so it is
/// never refused. Otherwise the kinds it holds, all of which need a list of
/// their own.
type Held = Option<BTreeSet<String>>;

/// One line of the notes: path, stamp, what it holds.
type Line = (String, Stamp, Held);

#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
struct Header {
    emuwiz_zip_kinds: u32,
    needing_their_own_list: Vec<String>,
}

impl Header {
    fn now() -> Self {
        Self {
            emuwiz_zip_kinds: VERSION,
            needing_their_own_list: KINDS_NEEDING_THEIR_OWN_LIST
                .iter()
                .map(|kind| kind.to_string())
                .collect(),
        }
    }
}

#[derive(Default)]
struct Notes {
    known: HashMap<String, (Stamp, Held)>,
    /// The same for files on storage that cannot show every change, without
    /// their inodes.
    until_closed: HashMap<String, (Stamp, Held)>,
    /// Paths noted since the last write.
    unwritten: Vec<String>,
    last_write: Option<Instant>,
    /// The file is missing, of another version or mostly outdated: the next
    /// write replaces it as a whole.
    start_over: bool,
}

pub(crate) struct ZipKinds {
    file: PathBuf,
    settled_after: Duration,
    notes: Mutex<Notes>,
    #[cfg(test)]
    pub(crate) opened: std::sync::atomic::AtomicUsize,
}

/// The kinds the ZIP at `file` holds. Outer `None`: it could not be opened or a
/// member name could not be read, so nothing can be said about it.
fn look_inside(file: File) -> Option<Held> {
    // A normal zip's directory is read from its end. `ZipArchive::new` would
    // read the whole file to look for it.
    let zip = crate::zip_open::open_zip(file).ok()?;
    let mut kinds = BTreeSet::new();
    for name in zip.file_names() {
        let name = name.ok()?;
        let kind = Path::new(&*name)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase());
        match kind {
            Some(kind) if KINDS_NEEDING_THEIR_OWN_LIST.contains(&kind.as_str()) => {
                kinds.insert(kind);
            }
            _ => return Some(None),
        }
    }
    Some((!kinds.is_empty()).then_some(kinds))
}

/// Whether nothing in it is of a kind `listed` holds.
fn unlisted(held: &Held, listed: &BTreeSet<String>) -> bool {
    held.as_ref().is_some_and(|kinds| kinds.is_disjoint(listed))
}

/// Whether no list holding `listed` covers the ZIP at `path`, by opening it.
/// One that cannot be judged is never refused.
pub(crate) fn zip_unlisted(path: &Path, listed: &BTreeSet<String>) -> bool {
    File::open(path)
        .ok()
        .and_then(look_inside)
        .is_some_and(|held| unlisted(&held, listed))
}

impl ZipKinds {
    /// The notes beside this library, read once per process and shared by
    /// everything that plans.
    pub(crate) fn beside(database_path: &Path) -> Arc<Self> {
        static OPEN: OnceLock<Mutex<HashMap<PathBuf, Arc<ZipKinds>>>> = OnceLock::new();
        let mut name = database_path.as_os_str().to_os_string();
        name.push(".zip-kinds.jsonl");
        let file = PathBuf::from(name);
        let mut open = OPEN
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        open.entry(file.clone())
            .or_insert_with(|| Arc::new(Self::open(file, SETTLED_AFTER)))
            .clone()
    }

    pub(crate) fn open(file: PathBuf, settled_after: Duration) -> Self {
        let notes = read_notes(&file).unwrap_or_else(|| Notes {
            start_over: true,
            ..Default::default()
        });
        Self {
            file,
            settled_after,
            notes: Mutex::new(notes),
            #[cfg(test)]
            opened: Default::default(),
        }
    }

    fn notes(&self) -> MutexGuard<'_, Notes> {
        self.notes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// [`zip_unlisted`], opening the ZIP only when it is new or changed. `seen`
    /// is what looking at `path` just now gave (a link itself, not followed).
    #[cfg(test)]
    pub(crate) fn unlisted(&self, path: &Path, seen: &Metadata, listed: &BTreeSet<String>) -> bool {
        self.unlisted_backed(path, seen, listed, None)
    }

    /// [`Self::unlisted`] for a ZIP inside a local archive collection (an
    /// archive mount whose archives are on this computer's own drives).
    /// FUSE shows no change time, but such a collection changes only when its
    /// archives do: `backing` is a digest of their own stamps
    /// ([`backing_digest`]), and a note keyed on it is kept between starts.
    /// Otherwise each start opened every ZIP in the collection again
    /// (owner r9: 3,376 X68000 ZIPs, 60-90 s of every count).
    pub(crate) fn unlisted_backed(
        &self,
        path: &Path,
        seen: &Metadata,
        listed: &BTreeSet<String>,
        backing: Option<u64>,
    ) -> bool {
        // A link says nothing about the file it leads to.
        let followed;
        let seen = if seen.file_type().is_symlink() {
            match std::fs::metadata(path) {
                Ok(target) => {
                    followed = target;
                    &followed
                }
                Err(_) => return false,
            }
        } else {
            seen
        };
        let Some(key) = path.to_str() else {
            return zip_unlisted(path, listed);
        };
        {
            let notes = self.notes();
            let now = backing.map_or_else(|| stamp(seen), |b| backed(stamp(seen), b));
            let holds = |notes: &HashMap<String, (Stamp, Held)>, now: Stamp| {
                let (then, held) = notes.get(key)?;
                (*then == now).then(|| unlisted(held, listed))
            };
            if let Some(answer) =
                holds(&notes.known, now).or_else(|| holds(&notes.until_closed, without_inode(now)))
            {
                return answer;
            }
        }
        let Ok(file) = File::open(path) else {
            return false;
        };
        #[cfg(test)]
        self.opened
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let before = file.metadata().map(|meta| stamp(&meta));
        let Some(held) = look_inside(file) else {
            return false;
        };
        let answer = unlisted(&held, listed);
        // Noted only when the file stayed the same while it was read.
        if let (Ok(before), Ok(after)) = (before, std::fs::metadata(path))
            && without_inode(before) == without_inode(stamp(&after))
            && self.settled(&after)
        {
            // A file put in its place meanwhile has another inode; only on
            // FUSE that can be the same file.
            let lasting = storage_shows_every_change(path);
            if let Some(backing) = backing {
                self.note(key, backed(before, backing), held, true);
            } else if !lasting {
                self.note(key, without_inode(before), held, false);
            } else if before == stamp(&after) {
                self.note(key, before, held, true);
            }
        }
        answer
    }

    fn settled(&self, meta: &Metadata) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |now| now.as_secs() as i64);
        meta.mtime().max(meta.ctime()) <= now - self.settled_after.as_secs() as i64
    }

    fn note(&self, key: &str, stamp: Stamp, held: Held, lasting: bool) {
        let mut notes = self.notes();
        if notes.known.len() + notes.until_closed.len() >= MOST_NOTES {
            *notes = Notes {
                start_over: true,
                ..Default::default()
            };
        }
        if !lasting {
            notes.known.remove(key);
            notes.until_closed.insert(key.to_string(), (stamp, held));
            return;
        }
        notes.until_closed.remove(key);
        notes.known.insert(key.to_string(), (stamp, held));
        notes.unwritten.push(key.to_string());
        let since = *notes.last_write.get_or_insert_with(Instant::now);
        if notes.unwritten.len() >= PORTION || since.elapsed() >= PORTION_EVERY {
            self.write(&mut notes);
        }
    }

    /// Writes what was noted since the last time.
    pub(crate) fn save(&self) {
        let mut notes = self.notes();
        if !notes.unwritten.is_empty() {
            self.write(&mut notes);
        }
    }

    /// Best effort: what cannot be written is only opened again next time.
    fn write(&self, notes: &mut Notes) {
        notes.last_write = Some(Instant::now());
        let written = if notes.start_over {
            self.replace(notes)
        } else {
            self.append(notes)
        };
        // After a failure they stay in memory and are tried again as a whole
        // with the next portion.
        notes.start_over = written.is_err();
        notes.unwritten.clear();
    }

    fn append(&self, notes: &Notes) -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .append(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.file)?;
        // An earlier write cut short must not swallow the first line of this.
        let mut text = b"\n".to_vec();
        for key in &notes.unwritten {
            if let Some((stamp, held)) = notes.known.get(key) {
                push_line(&mut text, key, stamp, held)?;
            }
        }
        // One write: another EmuWiz adding its own never lands inside it.
        file.write_all(&text)
    }

    fn replace(&self, notes: &Notes) -> std::io::Result<()> {
        let mut name = self.file.as_os_str().to_os_string();
        name.push(".new");
        let new = PathBuf::from(name);
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&new)?;
        // SAFETY: the descriptor is open for the whole call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        file.set_len(0)?;
        let mut text = serde_json::to_vec(&Header::now())?;
        text.push(b'\n');
        for (key, (stamp, held)) in &notes.known {
            push_line(&mut text, key, stamp, held)?;
        }
        file.write_all(&text)?;
        std::fs::rename(&new, &self.file)
    }
}

fn push_line(text: &mut Vec<u8>, key: &str, stamp: &Stamp, held: &Held) -> std::io::Result<()> {
    serde_json::to_writer(&mut *text, &(key, stamp, held))?;
    text.push(b'\n');
    Ok(())
}

/// `None` when there are none to use: missing, unreadable, another version.
fn read_notes(path: &Path) -> Option<Notes> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MOST_BYTES {
        return None;
    }
    let mut text = Vec::new();
    file.take(MOST_BYTES).read_to_end(&mut text).ok()?;
    let mut lines = text
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty());
    let header: Header = serde_json::from_slice(lines.next()?).ok()?;
    if header != Header::now() {
        return None;
    }
    let mut notes = Notes::default();
    let mut read = 0_usize;
    for line in lines {
        read += 1;
        if let Ok((key, stamp, held)) = serde_json::from_slice::<Line>(line) {
            // The last line about a file is the newest.
            notes.known.insert(key, (stamp, held));
        }
    }
    notes.start_over = read > 1_000 + 2 * notes.known.len();
    Some(notes)
}

/// Saves the notes when planning ends, also when it was stopped or failed.
pub(crate) struct SaveAtEnd(pub(crate) Arc<ZipKinds>);

impl Drop for SaveAtEnd {
    fn drop(&mut self) {
        self.0.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn kinds(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn put(path: &Path, members: &[(&str, &[u8])]) {
        std::fs::write(path, crate::synthetic_media::stored_zip(members)).unwrap();
    }

    fn ask(notes: &ZipKinds, path: &Path, listed: &[&str]) -> bool {
        let seen = std::fs::symlink_metadata(path).unwrap();
        notes.unlisted(path, &seen, &kinds(listed))
    }

    fn opened(notes: &ZipKinds) -> usize {
        notes.opened.load(Ordering::Relaxed)
    }

    struct Place {
        dir: tempfile::TempDir,
    }

    impl Place {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
            }
        }
        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }
        /// What a new start of EmuWiz reads.
        fn start(&self) -> ZipKinds {
            ZipKinds::open(self.path("notes"), Duration::ZERO)
        }
    }

    #[test]
    fn an_unchanged_zip_is_not_opened_again_after_a_restart() {
        let place = Place::new();
        for n in 0..600 {
            put(&place.path(&format!("{n}.zip")), &[("a.dim", b"disk")]);
        }
        let all = |notes: &ZipKinds| {
            (0..600).all(|n| ask(notes, &place.path(&format!("{n}.zip")), &["adf"]))
        };
        let first = place.start();
        assert!(all(&first));
        assert_eq!(opened(&first), 600);
        // Two portions are on disk before planning ends: closing early keeps them.
        assert!(place.start().notes().known.len() >= 512);
        first.save();
        let second = place.start();
        assert!(all(&second));
        assert_eq!(opened(&second), 0);
    }

    /// A ZIP inside a local archive collection: FUSE cannot be trusted with
    /// change times, so the note is keyed on the archives behind it. It lasts
    /// between starts while they are unchanged, and only then.
    #[test]
    fn a_zip_in_a_local_archive_collection_is_opened_again_only_when_its_archive_changes() {
        let place = Place::new();
        let zip = place.path("game.zip");
        put(&zip, &[("a.dim", b"disk")]);
        let archive = place.path("collection.tar");
        std::fs::write(&archive, b"one").unwrap();
        let ask_backed = |notes: &ZipKinds| {
            let seen = std::fs::symlink_metadata(&zip).unwrap();
            let backing = backing_digest(std::slice::from_ref(&archive));
            assert!(backing.is_some());
            notes.unlisted_backed(&zip, &seen, &kinds(&["adf"]), backing)
        };
        let first = place.start();
        assert!(ask_backed(&first));
        assert_eq!(opened(&first), 1);
        first.save();
        let second = place.start();
        assert!(ask_backed(&second));
        assert_eq!(opened(&second), 0, "kept between starts");
        second.save();
        // The archive behind the collection is replaced: judged again.
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&archive, b"two!").unwrap();
        let third = place.start();
        assert!(ask_backed(&third));
        assert_eq!(opened(&third), 1);
        // No archive to look at: no note can hold.
        assert_eq!(backing_digest(&[place.path("gone.tar")]), None);
        assert_eq!(backing_digest(&[]), None);
    }

    #[test]
    fn a_new_catalogue_counts_at_once_without_opening_the_zip() {
        let place = Place::new();
        let zip = place.path("game.zip");
        put(&zip, &[("a.dim", b"a"), ("b.xdf", b"b")]);
        let first = place.start();
        assert!(ask(&first, &zip, &["adf"]));
        first.save();
        let second = place.start();
        assert!(!ask(&second, &zip, &["adf", "xdf"]));
        assert!(!ask(&second, &zip, &["dim"]));
        assert!(ask(&second, &zip, &["adf"]));
        assert_eq!(opened(&second), 0);
    }

    #[test]
    fn a_replaced_file_is_judged_again_even_with_the_same_size_and_modified_time() {
        let place = Place::new();
        let zip = place.path("game.zip");
        put(&zip, &[("a.dim", b"disk")]);
        let first = place.start();
        assert!(ask(&first, &zip, &["adf"]));
        first.save();
        let old = std::fs::metadata(&zip).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        put(&zip, &[("a.adf", b"disk")]);
        File::options()
            .write(true)
            .open(&zip)
            .unwrap()
            .set_modified(old.modified().unwrap())
            .unwrap();
        let new = std::fs::metadata(&zip).unwrap();
        assert_eq!((old.len(), old.mtime()), (new.len(), new.mtime()));
        assert_eq!(old.mtime_nsec(), new.mtime_nsec());
        let second = place.start();
        assert!(!ask(&second, &zip, &["dim"]));
        assert_eq!(opened(&second), 1);
        // The newer line wins at the start after that.
        second.save();
        let third = place.start();
        assert!(!ask(&third, &zip, &["dim"]));
        assert_eq!(opened(&third), 0);
    }

    #[test]
    fn a_link_led_to_another_file_is_judged_again() {
        let place = Place::new();
        let (one, two) = (place.path("1.zip"), place.path("2.zip"));
        let link = place.path("link.zip");
        put(&one, &[("a.dim", b"disk")]);
        std::thread::sleep(Duration::from_millis(30));
        put(&two, &[("a.adf", b"disk")]);
        std::os::unix::fs::symlink(&one, &link).unwrap();
        let notes = place.start();
        assert!(ask(&notes, &link, &["tap"]));
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&two, &link).unwrap();
        assert!(!ask(&notes, &link, &["tap"]));
    }

    #[test]
    fn a_note_about_network_storage_ends_when_emuwiz_closes() {
        use crate::recovery::prepared_media::{FILESYSTEM_OVERRIDE, Filesystem};
        let place = Place::new();
        let zip = place.path("game.zip");
        put(&zip, &[("a.dim", b"disk")]);
        FILESYSTEM_OVERRIDE.with(|hook| {
            let network = |_: &Path| {
                Some(Filesystem {
                    id: None,
                    device: 1,
                })
            };
            *hook.borrow_mut() = Some(Box::new(network));
        });
        let first = place.start();
        assert!(ask(&first, &zip, &["adf"]) && ask(&first, &zip, &["adf"]));
        assert_eq!(opened(&first), 1);
        first.save();
        let second = place.start();
        assert!(ask(&second, &zip, &["adf"]));
        assert_eq!(opened(&second), 1);
        FILESYSTEM_OVERRIDE.with(|hook| *hook.borrow_mut() = None);
    }

    /// A USB stick or SD card, by the type its filesystem reports.
    #[test]
    fn a_note_about_storage_without_change_times_ends_when_emuwiz_closes() {
        use crate::identity_source::hashing::{FILESYSTEM_TYPE, WITHOUT_CHANGE_TIMES};
        let place = Place::new();
        let zip = place.path("game.zip");
        put(&zip, &[("a.dim", b"disk")]);
        for (name, kind) in WITHOUT_CHANGE_TIMES {
            FILESYSTEM_TYPE.with(|pretended| pretended.set(Some(kind)));
            let first = place.start();
            assert!(ask(&first, &zip, &["adf"]) && ask(&first, &zip, &["adf"]));
            assert_eq!(opened(&first), 1, "{name}: once while EmuWiz runs");
            first.save();
            let second = place.start();
            assert!(ask(&second, &zip, &["adf"]));
            assert_eq!(opened(&second), 1, "{name}: again after a restart");
        }
        FILESYSTEM_TYPE.with(|pretended| pretended.set(Some(0xef53)));
        let first = place.start();
        assert!(ask(&first, &zip, &["adf"]));
        first.save();
        let second = place.start();
        assert!(ask(&second, &zip, &["adf"]));
        assert_eq!(opened(&second), 0, "ext4: the note lasts");
        FILESYSTEM_TYPE.with(|pretended| pretended.set(None));
    }

    #[test]
    fn a_note_holds_only_for_the_same_inode() {
        let place = Place::new();
        let zip = place.path("game.zip");
        put(&zip, &[("a.dim", b"disk")]);
        let notes = place.start();
        assert!(ask(&notes, &zip, &["adf"]));
        let key = zip.to_str().unwrap();
        notes.notes().known.get_mut(key).unwrap().0.0 += 1;
        assert!(ask(&notes, &zip, &["adf"]));
        assert_eq!(opened(&notes), 2);
    }

    #[test]
    fn an_unreadable_zip_and_a_file_still_being_written_are_never_noted() {
        let place = Place::new();
        let zip = place.path("game.zip");
        std::fs::write(&zip, b"not a zip").unwrap();
        let notes = place.start();
        assert!(!ask(&notes, &zip, &["adf"]));
        assert!(notes.notes().known.is_empty());
        put(&zip, &[("a.dim", b"disk")]);
        let cautious = ZipKinds::open(place.path("other"), Duration::from_secs(3600));
        assert!(ask(&cautious, &zip, &["adf"]));
        assert!(cautious.notes().known.is_empty());
    }

    #[test]
    fn damaged_notes_only_cost_opening_the_zips_again() {
        let place = Place::new();
        let (a, b) = (place.path("a.zip"), place.path("b.zip"));
        put(&a, &[("a.dim", b"disk")]);
        put(&b, &[("b.dim", b"disk")]);
        let first = place.start();
        assert!(ask(&first, &a, &["adf"]));
        first.save();
        // A line cut short, as after a power cut; then another is added.
        OpenOptions::new()
            .append(true)
            .open(place.path("notes"))
            .unwrap()
            .write_all(br#"["/games/cut-sho"#)
            .unwrap();
        let second = place.start();
        assert!(ask(&second, &a, &["adf"]));
        assert!(ask(&second, &b, &["adf"]));
        assert_eq!(opened(&second), 1);
        second.save();
        let third = place.start();
        assert!(ask(&third, &a, &["adf"]) && ask(&third, &b, &["adf"]));
        assert_eq!(opened(&third), 0);
        // Notes of another version are not used, and are replaced.
        std::fs::write(place.path("notes"), b"{\"emuwiz_zip_kinds\":0}\n").unwrap();
        let fourth = place.start();
        assert!(ask(&fourth, &a, &["adf"]));
        assert_eq!(opened(&fourth), 1);
        fourth.save();
        assert_eq!(place.start().notes().known.len(), 1);
    }

    #[test]
    fn notes_that_cannot_be_written_change_no_answer() {
        let place = Place::new();
        let zip = place.path("game.zip");
        put(&zip, &[("a.dim", b"disk")]);
        let notes = ZipKinds::open(place.path("no-such-folder/notes"), Duration::ZERO);
        assert!(ask(&notes, &zip, &["adf"]));
        notes.save();
        assert!(ask(&notes, &zip, &["adf"]));
        assert_eq!(opened(&notes), 1);
    }
}
