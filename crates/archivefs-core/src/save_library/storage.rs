//! Where a game file is kept, from the kernel's mount table and never from
//! its name. Classifying a path never touches remote storage: the walk stops
//! at the first remote or unrecognised mount, so nothing is read, mounted or
//! waited for.

use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::fs;
use std::os::fd::AsRawFd;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_LINKS: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Storage {
    /// On a filesystem of this machine's own disks, and there now.
    Local,
    /// Cannot be told, or not there now (for example not mounted).
    Unknown,
    /// Network, or a FUSE mount such as Ratarmount or rclone.
    Remote,
}

impl Storage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Unknown => "Unknown storage",
            Self::Remote => "Ratarmount / remote-backed",
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::Local => "This file is on one of this computer's own disks.",
            Self::Unknown => {
                "EmuWiz cannot tell where this file is kept, or it is not there now (its storage may not be connected)."
            }
            Self::Remote => {
                "This file is on network storage or a mounted archive. Checking it reads that storage, which can be slow or unavailable."
            }
        }
    }
}

/// A path's storage and, unless local, the one mount it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub storage: Storage,
    /// Set while the path is on a mount that is not local. The kernel may
    /// give the id to another mount once this one is gone: see [`MountWatch`].
    pub mount_id: Option<u64>,
    /// Nothing is there: either it never was, or its storage is not connected.
    pub absent: bool,
    /// Absent, and a link leads there: something was meant to be.
    #[serde(default)]
    pub through_link: bool,
}

impl Place {
    /// Whether a look at this place is made directly, as on the disks of the
    /// system and the home folder. False for anything on a mount of its own
    /// (a network share, a mounted archive, a second or removable disk that
    /// [`OwnDisks`] named): that is asked off the calling thread.
    pub fn reads_in_place(&self) -> bool {
        self.storage == Storage::Local && self.mount_id.is_none()
    }
}

/// The disks of this computer that are none of EmuWiz's own places: a second
/// internal disk, a USB drive. They can be asleep, so a look at one must not
/// be made by the window. Its own places are the system disk, the home
/// folder's, and where it keeps its data and its temporary files: a player's
/// games are never kept there, and a look at them is as quick as at home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnDisks {
    system: Option<u64>,
    /// The home folder, the data folder, the temporary folder, the cache.
    places: [Option<u64>; 4],
}

impl Mounts {
    /// Which local mounts count as the system's and as EmuWiz's own places
    /// (`places`: the home folder, the data folder, the temporary folder, the
    /// cache folder; at most four, `None` for one not known), by the
    /// spelling of `/` and of each place alone: nothing is asked of any drive.
    pub fn own_disks(&self, places: &[Option<&Path>]) -> OwnDisks {
        let id_of = |path: &Path| self.on(path).map(|mount| mount.id);
        let mut known = [None; 4];
        for (slot, place) in known.iter_mut().zip(places) {
            *slot = place.and_then(id_of);
        }
        OwnDisks {
            system: id_of(Path::new("/")),
            places: known,
        }
    }
}

impl OwnDisks {
    fn is_own(&self, mount: &Mount) -> bool {
        mount.storage == Storage::Local
            && Some(mount.id) != self.system
            && !self.places.contains(&Some(mount.id))
            // Without a known system mount nothing can be called a second disk.
            && self.system.is_some()
    }
}

/// Notices any mount or unmount since it was started. Mount ids are reused,
/// so nothing else tells that a mount is still the one that was looked at.
/// Asks the kernel about its mount table only, never any storage.
#[derive(Debug, Clone)]
pub struct MountWatch(Arc<Watched>);

#[derive(Debug)]
struct Watched {
    table: fs::File,
    changed: AtomicBool,
}

impl MountWatch {
    pub fn start() -> Option<Self> {
        Self::on("/proc/self/mountinfo")
    }

    /// One that sees no changes but [`Self::note_change`].
    #[cfg(test)]
    pub(super) fn quiet() -> Self {
        Self::on("/dev/null").unwrap()
    }

    #[cfg(test)]
    pub(super) fn note_change(&self) {
        self.0.changed.store(true, Ordering::Relaxed);
    }

    fn on(path: &str) -> Option<Self> {
        Some(Self(Arc::new(Watched {
            table: fs::File::open(path).ok()?,
            changed: AtomicBool::new(false),
        })))
    }

    /// Stays true once it was.
    pub fn changed(&self) -> bool {
        let mut ask = libc::pollfd {
            fd: self.0.table.as_raw_fd(),
            events: libc::POLLPRI,
            revents: 0,
        };
        // SAFETY: one valid descriptor, and no waiting. The kernel reports
        // an event (or an error, which tells nothing) once per change.
        if unsafe { libc::poll(&mut ask, 1, 0) } != 0 {
            self.0.changed.store(true, Ordering::Relaxed);
        }
        self.0.changed.load(Ordering::Relaxed)
    }
}

impl PartialEq for MountWatch {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for MountWatch {}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    id: u64,
    parent: u64,
    point: PathBuf,
    storage: Storage,
}

/// The mount table as it was when read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mounts {
    mounts: Vec<Mount>,
}

/// A place, the path as resolved so far, and how many links were followed.
type Followed = (Place, PathBuf, usize);

const UNKNOWN_PLACE: Place = Place {
    storage: Storage::Unknown,
    mount_id: None,
    absent: false,
    through_link: false,
};

/// What folders resolved to, for [`Mounts::place_remembering`]. Keep one
/// only as long as the mount table it was filled from.
#[derive(Debug, Default)]
pub struct FolderMemo(std::collections::HashMap<PathBuf, Followed>);

impl FolderMemo {
    /// How many folders are remembered (tests).
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Mounts {
    /// An unreadable table knows no mounts: everything is then unknown.
    pub fn live() -> Self {
        #[cfg(test)]
        LIVE_READS.with(|reads| reads.set(reads.get() + 1));
        fs::read("/proc/self/mountinfo")
            .map(|table| Self::parse(&table))
            .unwrap_or_default()
    }

    pub fn parse(table: &[u8]) -> Self {
        let mounts = table
            .split(|byte| *byte == b'\n')
            .filter_map(|line| {
                let mut fields = line.split(|byte| *byte == b' ');
                let id = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
                let parent = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
                let point = crate::mountinfo_path_for_diagnostics(fields.nth(2)?)?;
                let mut rest = fields.skip_while(|field| *field != b"-").skip(1);
                let kind = std::str::from_utf8(rest.next()?).ok()?;
                let source = std::str::from_utf8(rest.next().unwrap_or_default()).unwrap_or("");
                Some(Mount {
                    id,
                    parent,
                    point,
                    storage: classify(kind, source),
                })
            })
            .collect();
        Self { mounts }
    }

    /// The mount `path` is on by its spelling: down from the root, each mount
    /// on the one below it, so a mount hidden by a later one does not count.
    fn on(&self, path: &Path) -> Option<&Mount> {
        let known = |id: u64| self.mounts.iter().any(|mount| mount.id == id);
        let mut mount = self.mounts.iter().find(|mount| {
            mount.point == Path::new("/") && (mount.parent == mount.id || !known(mount.parent))
        })?;
        let mut at = PathBuf::new();
        for part in path.components() {
            at.push(part);
            while let Some(above) = self
                .mounts
                .iter()
                .find(|other| other.parent == mount.id && other.id != mount.id && other.point == at)
            {
                mount = above;
            }
        }
        Some(mount)
    }

    /// Follows `path` one name at a time, looking only at names that are
    /// themselves on local storage.
    pub fn place(&self, path: &Path) -> Place {
        self.follow(path).0
    }

    /// `path` with its links followed as far as that needs local storage
    /// only; the rest as it is spelt.
    pub fn resolved(&self, path: &Path) -> PathBuf {
        self.follow(path).1
    }

    /// Where the mount is that `path` is on, or would be.
    pub fn mount_point(&self, path: &Path) -> Option<PathBuf> {
        self.on(&self.resolved(path))
            .map(|mount| mount.point.clone())
    }

    /// [`Self::mount_point`] by the spelling of `path` alone: links are not
    /// followed and nothing is asked of any drive, so it never waits.
    pub fn mount_point_as_spelt(&self, path: &Path) -> Option<PathBuf> {
        self.on(path).map(|mount| mount.point.clone())
    }

    /// The kind of storage of the mount `path` is on by its spelling alone:
    /// nothing is asked of any drive, so it never waits.
    pub fn storage_as_spelt(&self, path: &Path) -> Storage {
        self.on(path)
            .map_or(Storage::Unknown, |mount| mount.storage)
    }

    /// Whether anything but local storage is mounted somewhere inside.
    pub fn other_inside(&self, path: &Path) -> bool {
        let (_, path) = self.follow(path);
        self.mounts.iter().any(|mount| {
            mount.storage != Storage::Local && mount.point != path && mount.point.starts_with(&path)
        })
    }

    fn follow(&self, path: &Path) -> (Place, PathBuf) {
        if !path.is_absolute() {
            return (UNKNOWN_PLACE, path.to_path_buf());
        }
        let (place, resolved, _) = self.walk(PathBuf::from("/"), names(path), 0, None);
        (place, resolved)
    }

    /// As [`place`](Self::place), remembering in `folders` what each folder
    /// resolved to, so the games of one folder cost one look at their own
    /// file instead of one at every folder above it. Only for a look that
    /// decides nothing about writing: [`Guard`] always asks afresh.
    pub fn place_remembering(&self, path: &Path, folders: &mut FolderMemo) -> Place {
        self.follow_remembering(path, folders).0
    }

    fn follow_remembering(&self, path: &Path, folders: &mut FolderMemo) -> Followed {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            let (place, resolved) = self.follow(path);
            return (place, resolved, 0);
        };
        if !path.is_absolute() {
            return (UNKNOWN_PLACE, path.to_path_buf(), 0);
        }
        let (above, resolved, links) = match folders.0.get(parent) {
            Some(known) => known.clone(),
            None => {
                let found = self.follow_remembering(parent, folders);
                folders.0.insert(parent.to_path_buf(), found.clone());
                found
            }
        };
        // Only a folder that resolved to local storage all the way is walked
        // on from; for any other the walk had already stopped above, at the
        // same place, with the rest of the path spelt as it is.
        if above.storage == Storage::Local {
            self.walk(resolved, vec![name.to_os_string()], links, None)
        } else {
            (above, resolved.join(name), links)
        }
    }

    /// As [`place_remembering`](Self::place_remembering) for a memo that
    /// several threads share. The memo is locked only to read or to store one
    /// folder, never while a drive is being looked at, so a drive that is slow
    /// to answer holds up the thread that asked about it and nobody else.
    ///
    /// With `own`, the walk stops at a mount of [`OwnDisks`] without looking at
    /// any name on it: the place then says `Local` with that mount's id, so
    /// [`Place::reads_in_place`] is false and the answer is asked off the
    /// calling thread.
    pub fn place_remembering_shared(
        &self,
        path: &Path,
        folders: &std::sync::Mutex<FolderMemo>,
        own: Option<&OwnDisks>,
    ) -> Place {
        self.follow_remembering_shared(path, folders, own).0
    }

    fn follow_remembering_shared(
        &self,
        path: &Path,
        folders: &std::sync::Mutex<FolderMemo>,
        own: Option<&OwnDisks>,
    ) -> Followed {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            let (place, resolved, links) = self.walk(PathBuf::from("/"), names(path), 0, own);
            return (place, resolved, links);
        };
        if !path.is_absolute() {
            return (UNKNOWN_PLACE, path.to_path_buf(), 0);
        }
        let known = folders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0
            .get(parent)
            .cloned();
        let (above, resolved, links) = match known {
            Some(known) => known,
            None => {
                let found = self.follow_remembering_shared(parent, folders, own);
                folders
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0
                    .insert(parent.to_path_buf(), found.clone());
                found
            }
        };
        // A folder that stopped at a mount of its own is not walked on from.
        if above.storage == Storage::Local && above.mount_id.is_none() {
            self.walk(resolved, vec![name.to_os_string()], links, own)
        } else {
            (above, resolved.join(name), links)
        }
    }

    /// The walk from `at` through `left` (names in reverse order), with
    /// `links` links followed already.
    fn walk(
        &self,
        mut at: PathBuf,
        mut left: Vec<OsString>,
        mut links: usize,
        own: Option<&OwnDisks>,
    ) -> Followed {
        let mut place = UNKNOWN_PLACE;
        // How many of the names left are from a link's target.
        let mut from_link = 0;
        let whole = |at: &Path, left: &[OsString]| {
            let mut whole = at.to_path_buf();
            whole.extend(left.iter().rev());
            whole
        };
        loop {
            match self.on(&at) {
                None => return (place, whole(&at, &left), links),
                Some(mount) if mount.storage != Storage::Local => {
                    place.storage = mount.storage;
                    place.mount_id = Some(mount.id);
                    return (place, whole(&at, &left), links);
                }
                // A disk of its own: nothing on it is looked at from here.
                Some(mount) if own.is_some_and(|own| own.is_own(mount)) => {
                    place.storage = Storage::Local;
                    place.mount_id = Some(mount.id);
                    return (place, whole(&at, &left), links);
                }
                Some(_) => {}
            }
            let Some(name) = left.pop() else { break };
            let led_here = from_link > 0;
            from_link -= usize::from(led_here);
            if name == ".." {
                at.pop();
                continue;
            }
            let next = at.join(&name);
            // A mount on this very folder decides before it is looked at.
            if self.on(&next).is_some_and(|mount| {
                mount.storage != Storage::Local || own.is_some_and(|own| own.is_own(mount))
            }) {
                at = next;
                continue;
            }
            let target = fs::symlink_metadata(&next).and_then(|meta| {
                meta.file_type()
                    .is_symlink()
                    .then(|| fs::read_link(&next))
                    .transpose()
            });
            match target {
                Ok(None) => at = next,
                Ok(Some(target)) if links < MAX_LINKS => {
                    links += 1;
                    if target.is_absolute() {
                        at = PathBuf::from("/");
                    }
                    let target = names(&target);
                    from_link += target.len();
                    left.extend(target);
                }
                Ok(Some(_)) => return (place, whole(&next, &left), links),
                Err(error) => {
                    place.absent = error.kind() == std::io::ErrorKind::NotFound;
                    place.through_link = place.absent && led_here;
                    return (place, whole(&next, &left), links);
                }
            }
        }
        place.storage = Storage::Local;
        (place, at, links)
    }
}

/// How long the mount table read during [one search](for_one_search) is
/// used again.
pub const SEARCH_TABLE_FOR: std::time::Duration = std::time::Duration::from_millis(250);

#[cfg(test)]
thread_local! {
    /// How often this thread read the kernel's mount table.
    pub(crate) static LIVE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A mount table and when it was read.
type ReadTable = (std::time::Instant, Arc<Mounts>);

thread_local! {
    /// Inside [`for_one_search`] on this thread: the table last read and
    /// when (`Some(None)` before the first read).
    static SEARCH_TABLE: std::cell::RefCell<Option<Option<ReadTable>>> =
        const { std::cell::RefCell::new(None) };
}

/// Runs one read-only search of many files (the memory-card search of the
/// Save Centre read the table ~6,000 times, 10 s on a large library) with
/// the live guards on this thread reading the mount table again only once
/// it is older than [`SEARCH_TABLE_FOR`]: a drive mounted or gone during the
/// search is still noticed within that time, as it is between any look and
/// the read after it. Never around a save the person acts on: everywhere
/// else a guard reads the table as it is at that moment.
pub fn for_one_search<T>(search: impl FnOnce() -> T) -> T {
    struct Leave(Option<Option<ReadTable>>);
    impl Drop for Leave {
        fn drop(&mut self) {
            let before = self.0.take();
            SEARCH_TABLE.with(|table| *table.borrow_mut() = before);
        }
    }
    let _leave = Leave(SEARCH_TABLE.with(|table| table.borrow_mut().replace(None)));
    search()
}

/// The kernel's mount table: as it is now, or within one search as read at
/// most [`SEARCH_TABLE_FOR`] ago.
fn live_table() -> Arc<Mounts> {
    SEARCH_TABLE.with(|table| {
        let mut table = table.borrow_mut();
        let Some(recent) = table.as_mut() else {
            return Arc::new(Mounts::live());
        };
        match recent {
            Some((read, mounts)) if read.elapsed() < SEARCH_TABLE_FOR => mounts.clone(),
            _ => {
                let mounts = Arc::new(Mounts::live());
                *recent = Some((std::time::Instant::now(), mounts.clone()));
                mounts
            }
        }
    })
}

/// Decides what may be read without being asked: local storage only. The
/// mount table is read again for every question (within
/// [`for_one_search`], at most every [`SEARCH_TABLE_FOR`]).
#[derive(Debug, Clone, Default)]
pub struct Guard {
    /// A fixed table (tests); otherwise the kernel's, as it is now.
    pub fixed: Option<Mounts>,
}

impl Guard {
    pub fn mounts(&self) -> Mounts {
        match &self.fixed {
            Some(mounts) => mounts.clone(),
            None => (*live_table()).clone(),
        }
    }

    pub fn place(&self, path: &Path) -> Place {
        match &self.fixed {
            Some(mounts) => mounts.place(path),
            None => live_table().place(path),
        }
    }
    pub fn is_local(&self, path: &Path) -> bool {
        self.place(path).storage == Storage::Local
    }

    /// For a save the person acts on: it may have moved since it was listed.
    pub fn require_local(&self, path: &Path) -> Result<(), String> {
        let place = self.place(path);
        if place.storage == Storage::Local {
            return Ok(());
        }
        Err(format!(
            "{} was not read: {}",
            path.display(),
            place.because()
        ))
    }

    /// For what is read with all in it: no other storage is mounted inside.
    pub fn require_whole(&self, path: &Path) -> Result<(), String> {
        self.require_local(path)?;
        if self.mounts().other_inside(path) {
            return Err(format!("{} was not read: {OTHER_INSIDE}", path.display()));
        }
        Ok(())
    }

    /// For a folder of copies EmuWiz writes: local, or not made yet on local
    /// storage. A link to nowhere may be storage that is not connected.
    pub fn require_local_destination(&self, path: &Path) -> Result<(), String> {
        let place = self.place(path);
        if place.storage == Storage::Local || (place.absent && !place.through_link) {
            return Ok(());
        }
        Err(format!(
            "{} cannot be used: {}. Choose a folder on local storage",
            path.display(),
            place.because()
        ))
    }
}

/// Why a folder on local storage is not read either.
pub const OTHER_INSIDE: &str = "other storage is mounted inside it";

impl Place {
    /// Why a save here is not read.
    pub fn because(&self) -> &'static str {
        match (self.storage, self.absent) {
            (Storage::Remote, _) => "it is on remote-backed storage (network or mounted archive)",
            (_, true) => "nothing is there now; its storage may not be connected",
            _ => "EmuWiz cannot tell what storage it is on",
        }
    }
}

/// Names of `path`, last first, so the next one is popped off the end.
fn names(path: &Path) -> Vec<OsString> {
    path.components()
        .rev()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_os_string()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        })
        .collect()
}

fn classify(kind: &str, source: &str) -> Storage {
    match kind {
        "ext2" | "ext3" | "ext4" | "btrfs" | "xfs" | "f2fs" | "zfs" | "bcachefs" | "jfs"
        | "reiserfs" | "vfat" | "exfat" | "ntfs" | "ntfs3" | "fuseblk" | "hfsplus" | "iso9660"
        | "udf" | "tmpfs" | "overlay" => Storage::Local,
        "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "9p" | "ceph" | "afs" | "coda" | "ncpfs"
        | "glusterfs" | "lustre" | "autofs" => Storage::Remote,
        // What Ratarmount's FUSE library mounts as.
        "fuse" if source == "FuseMount" || source == "ratarmount" => Storage::Remote,
        "fuse.ratarmount" | "fuse.rclone" | "fuse.sshfs" | "fuse.s3fs" | "fuse.davfs"
        | "fuse.glusterfs" | "fuse.decypharr" | "fuse.altmount" | "fuse.archivemount"
        | "fuse.fuse-zip" | "fuse.gvfsd-fuse" => Storage::Remote,
        // Including mergerfs, whose branches can be either.
        _ => Storage::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Save Centre's card search asked the kernel for the mount table
    /// for every file (~6,000 times, 10 s on a large library). A
    /// guard for one search answers exactly as a fresh one does, reading the
    /// table once per quarter second.
    #[test]
    fn a_guard_for_one_search_answers_alike_and_reads_the_table_seldom() {
        let folder = tempfile::tempdir().unwrap();
        let mut paths = vec![
            folder.path().to_path_buf(),
            PathBuf::from("/proc/self"),
            PathBuf::from("/"),
            folder.path().join("missing"),
        ];
        for index in 0..50 {
            let file = folder.path().join(format!("save-{index}.srm"));
            fs::write(&file, b"x").unwrap();
            paths.push(file);
        }
        let guard = Guard::default();
        let fresh: Vec<Place> = paths.iter().map(|path| guard.place(path)).collect();
        let (alike, reads) = for_one_search(|| {
            let alike: Vec<Place> = paths.iter().map(|path| guard.place(path)).collect();
            let before = LIVE_READS.with(std::cell::Cell::get);
            for path in &paths {
                let _ = guard.place(path);
                let _ = guard.mounts();
            }
            (alike, LIVE_READS.with(std::cell::Cell::get) - before)
        });
        assert_eq!(alike, fresh);
        let questions = paths.len() * 2;
        // However slow the machine: far fewer reads than questions.
        assert!(
            reads * 10 < questions,
            "{reads} table reads for {questions} questions"
        );
        // Older than a quarter second: read again, so a drive that came or
        // went is noticed.
        let again = for_one_search(|| {
            let _ = guard.place(folder.path());
            std::thread::sleep(SEARCH_TABLE_FOR + std::time::Duration::from_millis(20));
            let before = LIVE_READS.with(std::cell::Cell::get);
            let _ = guard.place(folder.path());
            LIVE_READS.with(std::cell::Cell::get) - before
        });
        assert_eq!(again, 1);
        // Outside a search (a save the person acts on): read every time.
        let before = LIVE_READS.with(std::cell::Cell::get);
        for _ in 0..5 {
            let _ = guard.place(folder.path());
        }
        assert_eq!(LIVE_READS.with(std::cell::Cell::get) - before, 5);
    }
    use std::os::unix::fs::symlink;

    fn line(id: u64, parent: u64, point: &Path, kind: &str, source: &str) -> String {
        let point = point.to_str().unwrap().replace(' ', "\\040");
        format!("{id} {parent} 0:{id} / {point} rw,relatime shared:1 - {kind} {source} rw\n")
    }

    #[test]
    fn a_watch_stays_changed() {
        let quiet = MountWatch::quiet();
        assert!(!quiet.changed());
        quiet.note_change();
        assert!(quiet.changed() && quiet.clone().changed());
        assert!(MountWatch::start().is_some());
    }

    /// Run in a mount namespace of its own, where it may mount.
    #[test]
    #[ignore = "mounts a tmpfs: run it under unshare -Urm"]
    fn a_real_mount_or_unmount_is_noticed() {
        if std::env::var_os("EMUWIZ_OWN_MOUNTS").is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let run = |program: &str, arguments: &[&str]| {
            let status = std::process::Command::new(program)
                .args(arguments)
                .arg(dir.path())
                .status();
            assert!(status.unwrap().success());
        };
        let idle = MountWatch::start().unwrap();
        let before = Mounts::live();
        assert!(!idle.changed());
        run("mount", &["-t", "tmpfs", "none"]);
        assert!(idle.changed());
        let first = Mounts::live();
        let mounted = MountWatch::start().unwrap();
        assert!(!mounted.changed());
        run("umount", &[]);
        run("mount", &["-t", "tmpfs", "none"]);
        // The table alone cannot tell the two mounts apart.
        println!("same table: {}", first == Mounts::live());
        assert!(first != before && mounted.changed());
        run("umount", &[]);
    }

    #[test]
    fn the_mount_decides_not_the_name_and_remote_paths_are_never_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        // A folder merely called ratarmount, and one a mount really covers.
        fs::create_dir_all(root.join("ratarmount")).unwrap();
        fs::write(root.join("ratarmount/a.chd"), b"x").unwrap();
        fs::create_dir_all(root.join("plain name")).unwrap();
        symlink(root.join("plain name/x.chd"), root.join("link.chd")).unwrap();
        symlink("loop2", root.join("loop")).unwrap();
        symlink("loop", root.join("loop2")).unwrap();
        let mut table = line(1, 1, Path::new("/"), "ext4", "/dev/a");
        table += &line(2, 1, &root.join("plain name"), "fuse", "FuseMount");
        table += &line(3, 1, &root.join("merged"), "fuse.mergerfs", "mergerfs");
        table += &line(4, 1, &root.join("odd"), "fuse", "something");
        let mounts = Mounts::parse(table.as_bytes());
        let of = |name: &str| mounts.place(&root.join(name));
        assert_eq!(of("ratarmount/a.chd").storage, Storage::Local);
        // Never looked at: there is no such file under it.
        assert_eq!(
            of("plain name/x.chd"),
            Place {
                storage: Storage::Remote,
                mount_id: Some(2),
                absent: false,
                through_link: false
            }
        );
        assert_eq!(of("link.chd").storage, Storage::Remote);
        // By spelling alone, also for names that are not there.
        assert_eq!(
            mounts.mount_point_as_spelt(&root.join("plain name/no such/x.chd")),
            Some(root.join("plain name"))
        );
        assert_eq!(
            mounts.mount_point_as_spelt(&root.join("link.chd")),
            Some(PathBuf::from("/"))
        );
        assert_eq!(
            of("ratarmount/../plain name/x.chd").storage,
            Storage::Remote
        );
        assert_eq!(of("merged/a.chd").storage, Storage::Unknown);
        assert_eq!(of("odd/a.chd").storage, Storage::Unknown);
        assert_eq!(of("loop").storage, Storage::Unknown);
        // Not there, as when its mount is gone.
        assert_eq!(of("ratarmount/gone.chd").storage, Storage::Unknown);
        assert_eq!(
            mounts.place(Path::new("relative.chd")).storage,
            Storage::Unknown
        );
        assert!(of("ratarmount/gone.chd").absent && !of("odd/a.chd").absent);
        assert!(!of("ratarmount/gone.chd").through_link);
        symlink(root.join("nowhere"), root.join("dangling")).unwrap();
        assert!(of("dangling").absent && of("dangling/x").through_link);
        // A link that leads somewhere: what is not made there yet is only that.
        symlink(root.join("real"), root.join("leads")).unwrap();
        fs::create_dir(root.join("real")).unwrap();
        assert!(of("leads/new/x").absent && !of("leads/new/x").through_link);
        symlink(root.join("real/gone/deep"), root.join("half")).unwrap();
        assert!(of("half").through_link && of("half/x").through_link);
        symlink(root.join("leads/gone"), root.join("twice")).unwrap();
        assert!(of("twice").through_link);
        assert_eq!(
            mounts.resolved(&root.join("link.chd")),
            root.join("plain name/x.chd")
        );
        assert_eq!(
            mounts.resolved(&root.join("plain name/a/b")),
            root.join("plain name/a/b")
        );
        // Without the mount, the same path is an ordinary absent file.
        let unmounted = Mounts::parse(line(1, 1, Path::new("/"), "ext4", "/dev/a").as_bytes());
        assert_eq!(
            unmounted.place(&root.join("plain name/x.chd")).storage,
            Storage::Unknown
        );
        assert_eq!(
            Mounts::default()
                .place(&root.join("ratarmount/a.chd"))
                .storage,
            Storage::Unknown
        );
        // The mount on top counts.
        let stacked = table.clone() + &line(9, 2, &root.join("plain name"), "ext4", "/dev/b");
        fs::write(root.join("plain name/x.chd"), b"x").unwrap();
        assert_eq!(
            Mounts::parse(stacked.as_bytes())
                .place(&root.join("plain name/x.chd"))
                .storage,
            Storage::Local
        );
        // A mount over a parent folder hides the mounts below it.
        fs::create_dir_all(root.join("plain name")).unwrap();
        let hidden = table + &line(8, 1, &root, "ext4", "/dev/c");
        assert_eq!(
            Mounts::parse(hidden.as_bytes())
                .place(&root.join("plain name/x.chd"))
                .storage,
            Storage::Local
        );
    }
}

#[cfg(test)]
mod folder_memo_tests {
    use super::*;

    /// Remembering what folders resolved to gives every path exactly the
    /// place and resolution the full walk gives: local files, a missing file,
    /// a missing folder, a folder reached through a link, a link to a file,
    /// and files on a mount that is not local. Each folder is walked once.
    #[test]
    fn remembered_folders_give_the_same_places_as_walking_each_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let games = root.join("games");
        fs::create_dir_all(games.join("nes")).unwrap();
        fs::create_dir_all(games.join("snes")).unwrap();
        fs::create_dir_all(root.join("elsewhere")).unwrap();
        fs::write(root.join("elsewhere/real.sfc"), b"x").unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere"), games.join("linked")).unwrap();
        std::os::unix::fs::symlink(root.join("elsewhere/real.sfc"), games.join("snes/link.sfc"))
            .unwrap();
        let remote = root.join("remote");
        fs::create_dir_all(&remote).unwrap();
        let mut paths = Vec::new();
        for n in 0..50 {
            let file = games.join("nes").join(format!("game {n}.nes"));
            fs::write(&file, b"x").unwrap();
            paths.push(file);
            paths.push(remote.join("sub").join(format!("game {n}.iso")));
        }
        paths.extend([
            games.join("nes/not here.nes"),
            games.join("gone/folder/game.nes"),
            games.join("linked/real.sfc"),
            games.join("linked/not here.sfc"),
            games.join("snes/link.sfc"),
            games.clone(),
        ]);
        let table = format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {} rw - fuse.rclone remote:x rw\n",
            remote.display()
        );
        let mounts = Mounts::parse(table.as_bytes());
        let mut folders = FolderMemo::default();
        for path in &paths {
            let walked = mounts.follow(path);
            let remembered = mounts.follow_remembering(path, &mut folders);
            assert_eq!(
                (walked.0, walked.1.clone()),
                (remembered.0, remembered.1),
                "{}",
                path.display()
            );
        }
        let remote_place = mounts.place_remembering(&remote.join("sub/game 1.iso"), &mut folders);
        assert_ne!(remote_place.storage, Storage::Local);
        assert!(
            mounts
                .place_remembering(&games.join("nes/not here.nes"), &mut folders)
                .absent
        );
        // Every folder once, not once per game.
        let distinct: std::collections::HashSet<&Path> = paths
            .iter()
            .flat_map(|path| path.ancestors().skip(1))
            .collect();
        assert!(
            folders.len() <= distinct.len(),
            "{} > {}",
            folders.len(),
            distinct.len()
        );
    }
}
