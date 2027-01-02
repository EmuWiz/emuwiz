//! Which folders are archives mounted in place (Ratarmount and the like).
//!
//! EmuWiz's own way of reaching games inside archives is to mount the archive
//! (Ratarmount, a FUSE filesystem) and read the games where they are. Those
//! mounts are backed by archive files on local storage, so reading them is
//! ordinary local work that costs a little more than a plain file. They are
//! not network storage, and background identification may read them in its
//! small bounded batches. Any other FUSE or network mount stays out: its
//! cost and reliability are unknown, so only a person includes it.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// The `source` names archive-mounting programs give their FUSE mounts.
const ARCHIVE_MOUNT_SOURCES: &[&str] = &["ratarmount", "fusemount", "archivemount", "fuse-zip"];

/// Whether a mount of `fs_type` whose source is named `source` was made by a
/// program that shows archives as folders.
pub(crate) fn is_archive_mount(fs_type: &str, source: &str) -> bool {
    fs_type.starts_with("fuse")
        && ARCHIVE_MOUNT_SOURCES
            .iter()
            .any(|known| source.eq_ignore_ascii_case(known))
}

/// What storage a path is on, by the mount table alone ([`ArchiveMounts::kind`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageKind {
    /// A disk of this computer, also where a folder of it is mounted a
    /// second time (a bind mount), and NTFS through its FUSE driver.
    LocalDisk,
    /// A network share, also through FUSE (rclone, sshfs and the like).
    Network,
    /// FUSE that does not say what is behind it (mergerfs, a download
    /// service): never taken for local.
    OtherFuse,
    /// Inside an archive shown as a folder (Ratarmount and the like). Its
    /// content is read-only.
    ArchiveCollection {
        /// Every archive behind it is on a disk of this computer, so it is
        /// as quick as that disk. `false` also when that cannot be told.
        local: bool,
    },
    /// Not in the mount table, or the table could not be read.
    NotKnown,
}

impl StorageKind {
    /// On this computer's own disks, as itself or inside an archive there.
    pub fn is_local(self) -> bool {
        matches!(
            self,
            Self::LocalDisk | Self::ArchiveCollection { local: true }
        )
    }
}

/// The kind of a filesystem by its type as the mount table names it, for
/// every place that asks; archive mounts are told apart by [`is_archive_mount`].
pub(crate) fn kind_of_type(fs_type: &str) -> StorageKind {
    match fs_type {
        // A disk of this computer whose driver runs as a program (NTFS).
        "fuseblk" => StorageKind::LocalDisk,
        "nfs" | "nfs4" | "cifs" | "smb3" | "smbfs" | "9p" | "ceph" | "afs" | "coda" | "ncpfs"
        | "glusterfs" | "lustre" | "sshfs" | "fuse.rclone" | "fuse.sshfs" | "fuse.s3fs"
        | "fuse.davfs" | "fuse.davfs2" | "fuse.glusterfs" | "fuse.smbnetfs" | "fuse.gvfsd-fuse" => {
            StorageKind::Network
        }
        // Mounted when first looked at: what it will be is not known yet.
        "autofs" => StorageKind::NotKnown,
        other if other.starts_with("fuse") => StorageKind::OtherFuse,
        _ => StorageKind::LocalDisk,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ArchiveMount {
    point: PathBuf,
    /// Every archive the mount serves is a file on local storage (not FUSE,
    /// not network). Decided from the mounting program's own command line,
    /// never from where the mount point sits; `false` when the archives
    /// cannot be told. A source shown by another archive mount is followed
    /// to the archives behind that one.
    local_backing: bool,
    /// The other archive mounts this one shows (places in the list of
    /// mounts): reading it reads through them too.
    through: Vec<usize>,
    /// The archives it serves, from the same command line; empty when they
    /// cannot be told.
    sources: Vec<PathBuf>,
    /// Whether the mount answered a quick look; `None` until probed.
    responsive: Option<bool>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArchiveMounts {
    mounts: Vec<ArchiveMount>,
    /// Every mount of the system with its filesystem type, archives or not.
    all: Vec<(PathBuf, String)>,
}

/// Where a file seen through an archive mount really is.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MountedOrigin {
    /// The file on disk: the archive, or the file itself when a mount merely
    /// shows a folder that holds it.
    pub file: PathBuf,
    /// The path inside the archive; `None` when `file` is the file itself.
    pub member: Option<PathBuf>,
}

/// Mounts of mounts followed at most (an archive view shown by another).
const MAX_MOUNTS_DEEP: usize = 4;

/// Mount points whose quick look has not come back: never looked at again
/// until it does, so a stalled mount costs one parked thread, not one per
/// pass.
static STUCK: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

impl ArchiveMounts {
    /// The archive mounts of this system now (`/proc/self/mountinfo`), and the
    /// archives each serves (from the mounting programs' command lines).
    pub fn load() -> Self {
        let processes = running_command_lines();
        std::fs::read_to_string("/proc/self/mountinfo")
            .map(|text| Self::parse_with(&text, &processes))
            .unwrap_or_default()
    }

    /// Parses mountinfo with no process information: no mount counts as
    /// locally backed.
    pub fn parse(mountinfo: &str) -> Self {
        Self::parse_with(mountinfo, &[])
    }

    /// Parses the text of a mountinfo file; `processes` are command lines
    /// (one `Vec` of arguments each).
    pub fn parse_with(mountinfo: &str, processes: &[Vec<String>]) -> Self {
        let mut all: Vec<(PathBuf, String)> = Vec::new();
        let mut archive: Vec<PathBuf> = Vec::new();
        for line in mountinfo.lines() {
            let fields: Vec<&str> = line.split(' ').collect();
            let Some(dash) = fields.iter().position(|field| *field == "-") else {
                continue;
            };
            let (Some(mount_point), Some(fs_type), Some(source)) =
                (fields.get(4), fields.get(dash + 1), fields.get(dash + 2))
            else {
                continue;
            };
            let point = PathBuf::from(unescape(mount_point));
            all.push((point.clone(), (*fs_type).to_string()));
            if is_archive_mount(fs_type, source) {
                archive.push(point);
            }
        }
        let mounts = archive
            .into_iter()
            .map(|point| ArchiveMount {
                local_backing: false,
                through: Vec::new(),
                sources: archives_served(&point, processes),
                point,
                responsive: None,
            })
            .collect();
        let mut this = Self { mounts, all };
        for index in 0..this.mounts.len() {
            let mut through = Vec::new();
            let local = this.ends_on_local_disk(index, 0, &mut through);
            through.sort_unstable();
            through.dedup();
            this.mounts[index].local_backing = local;
            this.mounts[index].through = through;
        }
        this
    }

    /// The archives behind `path`, when it is inside an archive mount that
    /// answered its quick look (call [`Self::probe`] first). Empty when the
    /// mounting program does not say which.
    pub fn answering_sources(&self, path: &Path) -> Option<Vec<PathBuf>> {
        self.mounts
            .iter()
            .filter(|mount| path.starts_with(&mount.point))
            .max_by_key(|mount| mount.point.as_os_str().len())
            .filter(|mount| mount.responsive == Some(true))
            .map(|mount| mount.sources.clone())
    }

    /// The files on disk that `path`, seen through an archive mount, may come
    /// from: the archive and the path inside it. Mounts shown through other
    /// mounts are followed down to the real archive.
    ///
    /// Nothing is read but the kind of a few local files; the mount itself is
    /// never touched, so this also answers while the mount is slow. A mount
    /// of several archives shows them together and does not say which one a
    /// file is from, so there may be several answers:
    /// [`Self::confirmed_origin`] settles that by the archives' own indexes.
    /// Empty when it cannot be told: not in an archive mount, the mounting
    /// program is not seen, the archive is gone, or it is on network or other
    /// FUSE storage, which is never looked at here.
    pub fn origins(&self, path: &Path) -> Vec<MountedOrigin> {
        let mut found = Vec::new();
        self.follow(path, 0, &mut found);
        found.sort();
        found.dedup();
        found
    }

    /// The mount point `path` is seen through, when it is an archive mount.
    pub(crate) fn point_of(&self, path: &Path) -> Option<&Path> {
        self.index_of(path)
            .map(|index| self.mounts[index].point.as_path())
    }

    fn index_of(&self, path: &Path) -> Option<usize> {
        self.mounts
            .iter()
            .enumerate()
            .filter(|(_, mount)| path.starts_with(&mount.point))
            .max_by_key(|(_, mount)| mount.point.as_os_str().len())
            .map(|(index, _)| index)
    }

    /// Every program that serves `path` now: of its mount and of the mounts
    /// that one shows. Of two for one mount point, both: which of them answers
    /// cannot be told. `None` when one of the mounts has none that is seen.
    pub(crate) fn servers(&self, path: &Path) -> Option<Vec<Server>> {
        let top = self.index_of(path)?;
        let processes = running_processes();
        let mut servers = Vec::new();
        for index in std::iter::once(&top).chain(&self.mounts[top].through) {
            let point = self.mounts[*index].point.as_path();
            let before = servers.len();
            for (pid, command) in &processes {
                if command.last().is_some_and(|last| Path::new(last) == point)
                    && program_at(command).is_some()
                {
                    servers.push(server(*pid, command.clone())?);
                }
            }
            if servers.len() == before {
                return None;
            }
        }
        Some(servers)
    }

    /// The one archive that really holds the file seen at `path`, with its
    /// entry there (size, and the stored CRC-32 where the format keeps one).
    /// Reads the index of each archive [`Self::origins`] names, never a
    /// game's contents. `None` when no archive, or more than one, has it.
    /// For many files of one archive, group [`Self::origins`] by archive and
    /// read each index once.
    pub fn confirmed_origin(
        &self,
        path: &Path,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Option<(MountedOrigin, crate::archive_member::MemberInfo)> {
        let mut confirmed = None;
        for origin in self.origins(path) {
            let Some(name) = origin.member.as_deref().and_then(Path::to_str) else {
                continue;
            };
            let listing = crate::archive_member::list_members(&origin.file, cancel).ok()?;
            let mut entries = listing
                .members
                .into_iter()
                .filter(|member| !member.is_dir && member.name == name);
            let Some(entry) = entries.next() else {
                if listing.truncated {
                    return None;
                }
                continue;
            };
            if entries.next().is_some() || confirmed.is_some() {
                return None;
            }
            confirmed = Some((origin, entry));
        }
        confirmed
    }

    fn follow(&self, path: &Path, deep: usize, found: &mut Vec<MountedOrigin>) {
        if deep >= MAX_MOUNTS_DEEP {
            return;
        }
        let Some(mount) = self
            .mounts
            .iter()
            .filter(|mount| path.starts_with(&mount.point))
            .max_by_key(|mount| mount.point.as_os_str().len())
        else {
            return;
        };
        let Ok(inside) = path.strip_prefix(&mount.point) else {
            return;
        };
        let only_names = inside
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        if inside.as_os_str().is_empty() || !only_names {
            return;
        }
        for source in &mount.sources {
            // A mount that serves itself would never end.
            if source.starts_with(&mount.point) {
                continue;
            }
            if self.covers(source) {
                self.follow(&source.join(inside), deep + 1, found);
                continue;
            }
            if !self.on_local_disk(source) {
                continue;
            }
            // An archive shows its contents at the mount point. A folder
            // shows its files, and its archives as folders of their names.
            let mut file = source.clone();
            let mut rest = inside.components();
            loop {
                match std::fs::metadata(&file) {
                    Ok(kind) if kind.is_dir() => match rest.next() {
                        Some(part) => file.push(part),
                        None => break,
                    },
                    Ok(kind) if kind.is_file() => {
                        let member = rest.as_path();
                        found.push(MountedOrigin {
                            file,
                            member: (!member.as_os_str().is_empty()).then(|| member.to_path_buf()),
                        });
                        break;
                    }
                    _ => break,
                }
            }
        }
    }

    /// Whether every archive behind the mount at `index` is on a local disk,
    /// through as many archive mounts as [`Self::follow`] follows. A link
    /// that is remote, unknown, a circle or deeper is not local. `through`
    /// collects the mounts passed on the way.
    fn ends_on_local_disk(&self, index: usize, deep: usize, through: &mut Vec<usize>) -> bool {
        if deep >= MAX_MOUNTS_DEEP {
            return false;
        }
        let sources = &self.mounts[index].sources;
        !sources.is_empty()
            && sources.iter().all(|source| {
                let shown_by = self
                    .mounts
                    .iter()
                    .enumerate()
                    .filter(|(_, mount)| source.starts_with(&mount.point))
                    .max_by_key(|(_, mount)| mount.point.as_os_str().len())
                    .map(|(inner, _)| inner);
                match shown_by {
                    Some(inner) => {
                        through.push(inner);
                        self.ends_on_local_disk(inner, deep + 1, through)
                    }
                    None => self.on_local_disk(source),
                }
            })
    }

    /// A mount that shows another mount is local ([`Self::kind`]) but not read
    /// in the background: whole games would be read through two mounts. That
    /// comes with the checksums stored in the archives themselves, which need
    /// no such read.
    fn read_in_background(&self, mount: &ArchiveMount) -> bool {
        mount.local_backing && mount.through.is_empty() && self.answers_all_the_way(mount)
    }

    /// Whether the mount, and every mount it reads through, answered its
    /// quick look: one that answers over one that hangs would hang a reader.
    fn answers_all_the_way(&self, mount: &ArchiveMount) -> bool {
        mount.responsive == Some(true)
            && mount
                .through
                .iter()
                .all(|inner| self.mounts[*inner].responsive == Some(true))
    }

    /// Whether the filesystem holding `path` is neither network nor FUSE.
    fn on_local_disk(&self, path: &Path) -> bool {
        self.all
            .iter()
            .filter(|(point, _)| path.starts_with(point))
            .max_by_key(|(point, _)| point.as_os_str().len())
            .is_some_and(|(_, kind)| kind_of_type(kind) == StorageKind::LocalDisk)
    }

    /// What storage `path` is on: the one answer for every part of EmuWiz
    /// (owner, 2027-01-02: "determine storage characteristics from actual
    /// mount information, filesystem type and backing devices, not directory
    /// names."). Only the mount table already read is used; the storage
    /// itself is never touched, so this cannot wait for a stalled drive, and
    /// says nothing about whether it answers now. A link is judged by where
    /// it lies, not where it leads: resolve it first.
    pub fn kind(&self, path: &Path) -> StorageKind {
        let Some((point, fs_type)) = self
            .all
            .iter()
            .filter(|(point, _)| path.starts_with(point))
            .max_by_key(|(point, _)| point.as_os_str().len())
        else {
            return StorageKind::NotKnown;
        };
        // The mount made last at a place is the one seen there.
        match self.mounts.iter().rev().find(|mount| mount.point == *point) {
            Some(mount) if fs_type.starts_with("fuse") => StorageKind::ArchiveCollection {
                local: mount.local_backing,
            },
            _ => kind_of_type(fs_type),
        }
    }

    /// [`Self::kind`] of the storage `path` really leads to. Links are
    /// followed one part at a time, and every part is judged by the mount
    /// table before it is looked at: nothing on a network, behind FUSE or on
    /// storage that cannot be told is ever asked, so nothing there can hold
    /// this up or be mounted by it. The first such part is the answer.
    pub fn kind_reached(&self, path: &Path) -> StorageKind {
        let parts = |path: &Path| -> Vec<std::ffi::OsString> {
            path.components()
                .rev()
                .map(|part| part.as_os_str().to_owned())
                .collect()
        };
        if !path.is_absolute() {
            return StorageKind::NotKnown;
        }
        let mut left = parts(path);
        let mut real = PathBuf::from("/");
        let mut links = 0;
        while let Some(part) = left.pop() {
            if part == "/" {
                real = PathBuf::from("/");
            } else if part == ".." {
                real.pop();
                continue;
            } else {
                real.push(&part);
            }
            let kind = self.kind(&real);
            if kind != StorageKind::LocalDisk {
                return kind;
            }
            if let Ok(to) = std::fs::read_link(&real) {
                links += 1;
                // A ring of links leads nowhere.
                if links > 40 {
                    return StorageKind::NotKnown;
                }
                real.pop();
                left.extend(parts(&to));
            }
        }
        StorageKind::LocalDisk
    }

    /// Whether `path` is inside an archive mount.
    pub fn covers(&self, path: &Path) -> bool {
        self.mounts
            .iter()
            .any(|mount| path.starts_with(&mount.point))
    }

    /// Whether the archive at `path` is, or may be, shown by a mount, or lies
    /// inside one: its name must stay then. A mount that does not say which
    /// archives it serves may serve any.
    pub fn may_serve(&self, path: &Path) -> bool {
        self.mounts.iter().any(|mount| {
            path.starts_with(&mount.point)
                || mount.sources.is_empty()
                || mount.sources.iter().any(|source| path.starts_with(source))
        })
    }

    /// Whether `path` is inside an archive mount whose archives are on this
    /// computer's own disks, answering or not: when it is slow, the drive
    /// under it is busy; it is not remote storage. No probe needed.
    pub fn local(&self, path: &Path) -> bool {
        self.mounts
            .iter()
            .any(|mount| path.starts_with(&mount.point) && mount.local_backing)
    }

    /// Whether background identification may read `path`: inside an archive
    /// mount whose archives are on local storage, and the mount answered its
    /// quick look. Call [`Self::probe`] first.
    pub fn readable(&self, path: &Path) -> bool {
        self.mounts
            .iter()
            .any(|mount| path.starts_with(&mount.point) && self.read_in_background(mount))
    }

    /// The mount points [`Self::readable`] answers yes for.
    pub fn readable_points(&self) -> impl Iterator<Item = &Path> {
        self.mounts
            .iter()
            .filter(|mount| self.read_in_background(mount))
            .map(|mount| mount.point.as_path())
    }

    /// Whether the archive mount holding `path` answered its quick look
    /// (`None`: not in an archive mount, or not looked at yet).
    pub fn answered(&self, path: &Path) -> Option<bool> {
        self.mounts
            .iter()
            .filter(|mount| path.starts_with(&mount.point))
            .max_by_key(|mount| mount.point.as_os_str().len())
            .and_then(|mount| mount.responsive)
    }

    pub fn is_empty(&self) -> bool {
        self.mounts.is_empty()
    }

    /// Looks at each mount once, off this thread, and waits at most `wait`
    /// for each. A mount that does not answer (a stalled drive) is marked
    /// unresponsive and never read from.
    pub fn probe(&mut self, wait: Duration) {
        for mount in &mut self.mounts {
            mount.responsive = Some(responds(&mount.point, wait));
        }
    }
}

/// Command lines of the processes this user can read, as argument lists.
fn running_command_lines() -> Vec<Vec<String>> {
    running_processes()
        .into_iter()
        .map(|(_, command)| command)
        .collect()
}

/// A program that serves an archive mount, as it runs now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Server {
    pub(crate) pid: u32,
    pub(crate) command: Vec<String>,
    /// The program file it runs; `None` for a process of somebody else.
    pub(crate) running: Option<PathBuf>,
    /// When it began, in clock ticks since the computer started.
    pub(crate) began: u64,
    pub(crate) since: SystemTime,
}

/// The process `pid`, if it still is the one whose command line was seen.
fn server(pid: u32, command: Vec<String>) -> Option<Server> {
    let folder = PathBuf::from(format!("/proc/{pid}"));
    let stat = std::fs::read_to_string(folder.join("stat")).ok()?;
    // After the name, which may hold anything: the 20th field is the start.
    let began: u64 = stat
        .rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()?;
    let started: u64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    // SAFETY: asks for a constant of the system.
    let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
        .ok()
        .filter(|ticks| *ticks > 0)?;
    Some(Server {
        pid,
        command,
        running: std::fs::read_link(folder.join("exe")).ok(),
        began,
        since: SystemTime::UNIX_EPOCH + Duration::from_secs(started + began / ticks),
    })
}

fn running_processes() -> Vec<(u32, Vec<String>)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let bytes = std::fs::read(entry.path().join("cmdline")).ok()?;
            let command: Vec<String> = bytes
                .split(|b| *b == 0)
                .filter(|part| !part.is_empty())
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect();
            (!command.is_empty()).then_some((pid, command))
        })
        .collect()
}

/// The options of `ratarmount` whose value may be a path, which is none of the
/// archives it shows.
const TAKES_A_VALUE: [&str; 12] = [
    "-o",
    "--fuse",
    "--index-file",
    "--index-folders",
    "-w",
    "--write-overlay",
    "--log-file",
    "--password-file",
    "--transform",
    "--transform-recursive-mount-point",
    "-p",
    "--prefix",
];

/// Where `ratarmount` stands in a command line that runs it: as the program
/// itself, or as what a Python runs, its script or its module. That is told
/// by how a Python reads its own command line, never by counting words.
fn program_at(args: &[String]) -> Option<usize> {
    let name = |at: usize| args.get(at).and_then(|arg: &String| arg.rsplit('/').next());
    let program = name(0)?;
    if program == "ratarmount" {
        return Some(0);
    }
    if !program.starts_with("python") && !program.starts_with("pypy") {
        return None;
    }
    let mut at = 1;
    while let Some(switch) = args.get(at).filter(|arg| arg.starts_with('-')) {
        if switch == "--check-hash-based-pycs" {
            at += 2;
            continue;
        }
        at += 1;
        let Some(letters) = switch.strip_prefix('-').filter(|l| !l.starts_with('-')) else {
            continue;
        };
        // Letters may stand together ("-Im"). The first of these four takes
        // the rest of the word, or the next word when nothing is left.
        let Some(takes) = letters.find(['m', 'c', 'W', 'X']) else {
            continue;
        };
        let rest = &letters[takes + 1..];
        match letters.as_bytes()[takes] {
            b'm' if rest.is_empty() => {
                return (args.get(at)? == "ratarmount").then_some(at);
            }
            b'm' => return (rest == "ratarmount").then_some(at - 1),
            b'c' => return None,
            _ if rest.is_empty() => at += 1,
            _ => {}
        }
    }
    (name(at) == Some("ratarmount")).then_some(at)
}

/// The archives `point` serves, from the command line of the program that
/// mounted it: `ratarmount [options] <archive>... <mount point>`. Only
/// absolute-path arguments before the mount point count, and an option's
/// value (`-o allow_other`) is skipped. Empty when no such program is seen.
fn archives_served(point: &Path, processes: &[Vec<String>]) -> Vec<PathBuf> {
    for args in processes {
        let (Some(last), Some(at)) = (args.last(), program_at(args)) else {
            continue;
        };
        if Path::new(last) != point {
            continue;
        }
        let mut sources = Vec::new();
        let mut skip_value = false;
        for arg in &args[at + 1..args.len() - 1] {
            if skip_value {
                skip_value = false;
            } else if TAKES_A_VALUE.contains(&arg.as_str()) {
                skip_value = true;
            } else if arg.starts_with('/') {
                sources.push(PathBuf::from(arg));
            }
        }
        return sources;
    }
    Vec::new()
}

fn responds(point: &Path, wait: Duration) -> bool {
    {
        let mut guard = STUCK.lock().unwrap_or_else(|e| e.into_inner());
        if guard.get_or_insert_with(HashSet::new).contains(point) {
            return false;
        }
        guard
            .get_or_insert_with(HashSet::new)
            .insert(point.to_path_buf());
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    let owned = point.to_path_buf();
    std::thread::spawn(move || {
        let ok = std::fs::read_dir(&owned).is_ok_and(|mut entries| {
            // One entry is enough to show the mount is serving.
            let _ = entries.next();
            true
        });
        // Answered: no longer stuck, whatever the receiver is doing.
        STUCK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashSet::new)
            .remove(&owned);
        let _ = sender.send(ok);
    });
    receiver.recv_timeout(wait).unwrap_or(false)
}

/// mountinfo writes a space, tab, newline or backslash as `\040` and so on.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let value =
                (bytes[i + 1] - b'0') * 64 + (bytes[i + 2] - b'0') * 8 + (bytes[i + 3] - b'0');
            out.push(value);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: &str = "\
36 35 98:0 / / rw,noatime - ext4 /dev/sda1 rw
77 36 0:50 / /mnt/usbdrive/games/gba/ratarmount rw,nosuid,nodev - fuse FuseMount rw,user_id=1000
78 36 0:51 / /mnt/with\\040space/ratarmount rw - fuse.ratarmount ratarmount rw
79 36 0:52 / /mnt/cloud rw - fuse rclone rw
80 36 0:53 / /mnt/share rw - cifs //nas/share rw
";

    fn zip_with(path: &Path, names: &[&str]) {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for name in names {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    fn command(sources: &[&Path], point: &str) -> Vec<String> {
        let mut line = vec![
            "/usr/bin/python3".into(),
            "/usr/local/bin/ratarmount".into(),
        ];
        line.extend(["-o".to_string(), "allow_other,ro".to_string()]);
        line.extend(sources.iter().map(|source| source.display().to_string()));
        line.push(point.to_string());
        line
    }

    const DISK: &str = "36 35 98:0 / / rw - ext4 /dev/sda1 rw\n";
    fn fuse(point: &str) -> String {
        format!("77 36 0:50 / {point} rw - fuse FuseMount rw\n")
    }

    /// The program behind a mount is found with what it runs and since when.
    #[test]
    fn the_program_that_serves_a_mount_is_found() {
        use std::os::unix::process::CommandExt as _;
        let dir = tempfile::tempdir().unwrap();
        let point = dir.path().canonicalize().unwrap().join("view");
        let info = format!("77 36 0:50 / {} rw - fuse FuseMount rw\n", point.display());
        let mounts = ArchiveMounts::parse_with(&info, &[]);
        assert_eq!(mounts.servers(&point.join("game.bin")), None, "none runs");
        let asked = SystemTime::now();
        let mut child = std::process::Command::new("/bin/sh")
            .arg0("/nowhere/ratarmount")
            .args(["-c", "read line"])
            .arg(&point)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(20);
        let servers = loop {
            match mounts.servers(&point.join("game.bin")) {
                Some(servers) => break servers,
                None => assert!(std::time::Instant::now() < until, "not seen"),
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        drop(child.stdin.take());
        child.wait().unwrap();
        let [server] = servers.as_slice() else {
            panic!("{servers:?}");
        };
        assert_eq!(server.pid, child.id());
        assert_eq!(server.command[0], "/nowhere/ratarmount");
        let shell = Path::new("/bin/sh").canonicalize().unwrap();
        assert_eq!(server.running.as_deref(), Some(shell.as_path()));
        let off = match server.since.duration_since(asked) {
            Ok(later) => later,
            Err(earlier) => earlier.duration(),
        };
        assert!(off < Duration::from_secs(20), "{off:?}");
        assert_eq!(mounts.servers(dir.path()), None, "not in the mount");
    }

    /// However its Python is started, the archives behind a mount are known;
    /// a command that only has the name among its arguments is none.
    #[test]
    fn a_mount_is_known_however_ratarmount_was_started() {
        let words = |line: &str| line.split(' ').map(String::from).collect::<Vec<_>>();
        let point = Path::new("/games/psx/mounted");
        for program in [
            "ratarmount",
            "/usr/local/bin/ratarmount",
            "/usr/bin/python3 /usr/local/bin/ratarmount",
            "/opt/py/bin/python -I -m ratarmount",
            "/opt/py/bin/python -I -E -s -m ratarmount",
            "/opt/py/bin/python -I /opt/py/bin/ratarmount",
            "/opt/py/bin/python3.14 -X utf8 -W ignore -B -I -m ratarmount",
            "/opt/py/bin/python -Xutf8 -Wignore -Im ratarmount",
            "python3 -mratarmount",
        ] {
            let line = format!(
                "{program} -o allow_other --index-folders /var/index /games/a.zip /games/b.zip {}",
                point.display()
            );
            assert_eq!(
                archives_served(point, &[words(&line)]),
                ["/games/a.zip", "/games/b.zip"].map(PathBuf::from),
                "{program}"
            );
        }
        for other in [
            "/bin/cp -v /games/a.zip /opt/x /opt/ratarmount /games/psx/mounted",
            "/bin/cp /opt/ratarmount /games/a.zip /games/psx/mounted",
            "/usr/bin/python3 /opt/tool.py /opt/ratarmount /games/a.zip /games/psx/mounted",
            "/usr/bin/python3 -m tool ratarmount /games/a.zip /games/psx/mounted",
            "/usr/bin/python3 -W ratarmount /opt/tool.py /games/a.zip /games/psx/mounted",
            "/usr/bin/python3 -c pass ratarmount /games/a.zip /games/psx/mounted",
        ] {
            assert!(
                archives_served(point, &[words(other)]).is_empty(),
                "{other}"
            );
        }
    }

    /// The shape of a real collection: a folder of archives shown by one
    /// mount, and that view shown again, with a folder of loose files, by
    /// another.
    #[test]
    fn a_file_in_a_mount_of_a_mount_is_found_in_its_archive() {
        let dir = tempfile::tempdir().unwrap();
        let archives = dir.path().join("archives");
        let launchers = dir.path().join("launchers");
        std::fs::create_dir_all(&archives).unwrap();
        std::fs::create_dir_all(&launchers).unwrap();
        zip_with(&archives.join("Game.zip"), &["GAME/DATA.1", "readme.txt"]);
        std::fs::write(launchers.join("Game.scummvm"), b"id").unwrap();
        let mounts = ArchiveMounts::parse_with(
            &format!("{DISK}{}{}", fuse("/m/view"), fuse("/m/games")),
            &[
                command(&[&archives], "/m/view"),
                command(&[Path::new("/m/view"), &launchers], "/m/games"),
            ],
        );
        let seen = Path::new("/m/games/Game.zip/GAME/DATA.1");
        let expected = MountedOrigin {
            file: archives.join("Game.zip"),
            member: Some("GAME/DATA.1".into()),
        };
        assert_eq!(mounts.origins(seen), vec![expected.clone()]);
        let (origin, entry) = mounts
            .confirmed_origin(seen, &std::sync::atomic::AtomicBool::new(false))
            .unwrap();
        assert_eq!(origin, expected);
        assert_eq!(entry.size, Some("GAME/DATA.1".len() as u64));
        assert!(entry.crc32.is_some(), "the archive's stored checksum");
        // A loose file the outer mount shows is that file, in no archive.
        assert_eq!(
            mounts.origins(Path::new("/m/games/Game.scummvm")),
            vec![MountedOrigin {
                file: launchers.join("Game.scummvm"),
                member: None
            }]
        );
        // Not in a mount, and an archive that is not there: nothing is claimed.
        assert!(mounts.origins(&archives.join("Game.zip")).is_empty());
        assert!(mounts.origins(Path::new("/m/games/Gone.zip/A")).is_empty());
    }

    /// Several archives shown together: both may hold the file, and only
    /// their indexes say which does.
    #[test]
    fn archives_shown_together_are_told_apart_by_their_indexes() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("1.zip"), dir.path().join("2.zip"));
        zip_with(&one, &["A.gba", "Both.gba"]);
        zip_with(&two, &["B.gba", "Both.gba"]);
        let mounts = ArchiveMounts::parse_with(
            &format!("{DISK}{}", fuse("/m/set")),
            &[command(&[&one, &two], "/m/set")],
        );
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let found = |name: &str| {
            mounts
                .confirmed_origin(&Path::new("/m/set").join(name), &cancel)
                .map(|(origin, _)| origin.file)
        };
        assert_eq!(mounts.origins(Path::new("/m/set/B.gba")).len(), 2);
        assert_eq!(found("A.gba"), Some(one));
        assert_eq!(found("B.gba"), Some(two));
        assert_eq!(found("Both.gba"), None, "in both: not decided");
        assert_eq!(found("Neither.gba"), None);
    }

    /// Two mounts, the second showing the first: `inner` are the sources of
    /// `/m/view`, `extra` more mount table lines.
    fn stacked(inner: &[&Path], extra: &str) -> ArchiveMounts {
        ArchiveMounts::parse_with(
            &format!("{DISK}{extra}{}{}", fuse("/m/view"), fuse("/m/games")),
            &[
                command(inner, "/m/view"),
                command(&[Path::new("/m/view")], "/m/games"),
            ],
        )
    }
    const SEEN: &str = "/m/games/Game.zip/A";

    #[test]
    fn a_mount_of_a_mount_is_local_when_it_ends_in_archives_on_a_local_disk() {
        let mounts = stacked(&[Path::new("/data/archives")], "");
        assert!(mounts.local(Path::new("/m/view/Game.zip/A")));
        assert!(mounts.local(Path::new(SEEN)));
    }

    #[test]
    fn a_mount_of_a_mount_over_remote_archives_is_not_local() {
        let remote = "80 36 0:53 / /data/cloud rw - fuse rclone rw\n";
        let mounts = stacked(
            &[
                Path::new("/data/archives"),
                Path::new("/data/cloud/Set.zip"),
            ],
            remote,
        );
        assert!(
            !mounts.local(Path::new(SEEN)),
            "one remote source is enough"
        );
    }

    #[test]
    fn a_mount_of_a_mount_whose_archives_are_not_known_is_not_local() {
        let mounts = ArchiveMounts::parse_with(
            &format!("{DISK}{}{}", fuse("/m/view"), fuse("/m/games")),
            &[command(&[Path::new("/m/view")], "/m/games")],
        );
        assert!(!mounts.local(Path::new(SEEN)));
    }

    #[test]
    fn mounts_that_show_each_other_are_not_local() {
        let mounts = stacked(&[Path::new("/m/games")], "");
        assert!(!mounts.local(Path::new(SEEN)));
        assert!(mounts.origins(Path::new(SEEN)).is_empty());
    }

    #[test]
    fn more_mounts_deep_than_are_followed_is_not_local() {
        let point = |n: usize| format!("/m/{n}");
        let chain = |length: usize| {
            let table: String = (0..length).map(|n| fuse(&point(n))).collect();
            let commands: Vec<_> = (0..length)
                .map(|n| {
                    let source = match n {
                        0 => "/data/archives".to_string(),
                        _ => point(n - 1),
                    };
                    command(&[Path::new(&source)], &point(n))
                })
                .collect();
            ArchiveMounts::parse_with(&format!("{DISK}{table}"), &commands)
                .local(&Path::new(&point(length - 1)).join("Game.zip/A"))
        };
        assert!(chain(MAX_MOUNTS_DEEP));
        assert!(!chain(MAX_MOUNTS_DEEP + 1));
    }

    #[test]
    fn a_mount_over_one_that_does_not_answer_is_not_read() {
        let mut mounts = stacked(&[Path::new("/data/archives")], "");
        let seen = Path::new(SEEN);
        let mut answers = |view: Option<bool>, games: Option<bool>| {
            for mount in &mut mounts.mounts {
                mount.responsive = if mount.point == Path::new("/m/view") {
                    view
                } else {
                    games
                };
            }
            let outer = mounts.mounts.iter().find(|m| seen.starts_with(&m.point));
            (
                mounts.answers_all_the_way(outer.unwrap()),
                mounts.readable(seen),
                mounts.readable_points().count(),
            )
        };
        // Local and answering all the way, yet no background work reads whole
        // games through two mounts; the inner one is read as before.
        assert_eq!(answers(Some(true), Some(true)), (true, false, 1));
        assert_eq!(answers(Some(false), Some(true)), (false, false, 0));
        assert_eq!(answers(None, Some(true)), (false, false, 0));
        assert_eq!(answers(Some(true), Some(false)), (false, false, 1));
    }

    /// Archives on network or other FUSE storage are never looked at.
    #[test]
    fn an_archive_on_remote_storage_is_never_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("Set.zip");
        zip_with(&archive, &["A.gba"]);
        let remote = format!(
            "80 36 0:53 / {} rw - fuse rclone rw\n",
            dir.path().display()
        );
        let mounts = ArchiveMounts::parse_with(
            &format!("{DISK}{remote}{}", fuse("/m/set")),
            &[command(&[&archive], "/m/set")],
        );
        assert!(mounts.origins(Path::new("/m/set/A.gba")).is_empty());
    }

    #[test]
    fn only_archive_mounts_are_recognised() {
        let mounts = ArchiveMounts::parse(INFO);
        assert!(mounts.covers(Path::new("/mnt/usbdrive/games/gba/ratarmount/Game.gba")));
        assert!(mounts.covers(Path::new("/mnt/with space/ratarmount/x/y.zip")));
        assert!(
            !mounts.covers(Path::new("/mnt/cloud/Game.gba")),
            "other FUSE stays out"
        );
        assert!(
            !mounts.covers(Path::new("/mnt/share/Game.gba")),
            "network stays out"
        );
        assert!(!mounts.covers(Path::new("/home/me/Game.gba")));
    }

    fn cmd(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    /// The real shapes: archives under /mnt/remote/decypharr (a local ext4
    /// disk here) are local; under the decypharr or rclone FUSE mounts, or
    /// not told at all, they are not.
    #[test]
    fn the_archive_decides_not_the_folder_the_mount_sits_in() {
        let info = "\
36 35 98:0 / / rw - ext4 /dev/sda1 rw
40 36 0:60 / /mnt/remote/decypharr rw - ext4 /dev/sdc1 rw
41 36 0:61 / /mnt/decypharr rw - fuse.decypharr decypharr rw
42 36 0:62 / /mnt/remote/google rw - fuse.rclone google rw
50 36 0:70 / /mnt/usbdrive rw - ext4 /dev/sdd1 rw
51 50 0:71 / /mnt/usbdrive/games/x68000/ratarmount rw - fuse FuseMount rw
52 50 0:72 / /mnt/usbdrive/games/debrid/ratarmount rw - fuse FuseMount rw
53 50 0:73 / /mnt/usbdrive/games/cloud/ratarmount rw - fuse FuseMount rw
54 50 0:74 / /mnt/usbdrive/games/unknown/ratarmount rw - fuse FuseMount rw
";
        let processes = vec![
            cmd(&[
                "/usr/bin/python3",
                "/usr/local/bin/ratarmount",
                "-o",
                "allow_other",
                "/mnt/remote/decypharr/games/Sharp_X68000_Collection.zip/Sharp_X68000_Collection.zip",
                "/mnt/usbdrive/games/x68000/ratarmount",
            ]),
            cmd(&[
                "/usr/bin/python3",
                "/usr/local/bin/ratarmount",
                "-o",
                "allow_other",
                "/mnt/decypharr/games/Pack.zip",
                "/mnt/usbdrive/games/debrid/ratarmount",
            ]),
            cmd(&[
                "/usr/bin/python3",
                "/usr/local/bin/ratarmount",
                "-o",
                "allow_other",
                "/mnt/remote/google/Pack.zip",
                "/mnt/usbdrive/games/cloud/ratarmount",
            ]),
        ];
        let mounts = ArchiveMounts::parse_with(info, &processes);
        let backed = |name: &str| {
            mounts
                .mounts
                .iter()
                .find(|m| m.point.ends_with(name))
                .unwrap()
                .local_backing
        };
        assert!(
            backed("x68000/ratarmount"),
            "ext4 under /mnt/remote/decypharr is local"
        );
        assert!(
            !backed("debrid/ratarmount"),
            "the decypharr FUSE is not local"
        );
        assert!(!backed("cloud/ratarmount"), "rclone is not local");
        assert!(
            !backed("unknown/ratarmount"),
            "unknown archives are not local"
        );
    }

    /// Owner, 2027-01-02: "Distinguish local storage, bind mounts, network
    /// storage, FUSE mounts and archive-mounted collections correctly."
    #[test]
    fn storage_is_told_by_its_mount_and_never_by_its_folder_name() {
        let info = "\
36 35 98:0 / / rw - ext4 /dev/sda1 rw
40 36 8:33 /remote-pack-mnt /mnt/remote/pack rw - ext4 /dev/sdc1 rw
41 36 0:61 / /mnt/local-pack rw - fuse.rclone cloud: rw
42 36 0:62 / /mnt/pool rw - fuse.mergerfs mergerfs rw
43 36 8:81 / /mnt/windows rw - fuseblk /dev/sdf1 rw
44 36 0:63 / /mnt/share rw - nfs4 server:/games rw
45 36 0:64 / /mnt/later rw - autofs systemd-1 rw
50 36 8:49 / /mnt/usb rw - ext4 /dev/sdd1 rw
51 50 0:71 / /mnt/usb/remote/view rw - fuse FuseMount rw
52 50 0:72 / /mnt/usb/cloud/view rw - fuse FuseMount rw
53 50 0:73 / /mnt/usb/unknown/view rw - fuse FuseMount rw
";
        let served = |archive: &str, point: &str| {
            cmd(&[
                "/usr/bin/python3",
                "/usr/local/bin/ratarmount",
                archive,
                point,
            ])
        };
        let mounts = ArchiveMounts::parse_with(
            info,
            &[
                served("/mnt/remote/pack/Pack.zip", "/mnt/usb/remote/view"),
                served("/mnt/local-pack/Pack.zip", "/mnt/usb/cloud/view"),
            ],
        );
        for (path, expected) in [
            ("/home/user/a.gb", StorageKind::LocalDisk),
            // A bind mount of a folder on a local disk.
            ("/mnt/remote/pack/a.gb", StorageKind::LocalDisk),
            ("/mnt/local-pack/a.gb", StorageKind::Network),
            ("/mnt/pool/a.gb", StorageKind::OtherFuse),
            ("/mnt/windows/a.gb", StorageKind::LocalDisk),
            ("/mnt/share/a.gb", StorageKind::Network),
            ("/mnt/later/a.gb", StorageKind::NotKnown),
            (
                "/mnt/usb/remote/view/a.gb",
                StorageKind::ArchiveCollection { local: true },
            ),
            (
                "/mnt/usb/cloud/view/a.gb",
                StorageKind::ArchiveCollection { local: false },
            ),
            (
                "/mnt/usb/unknown/view/a.gb",
                StorageKind::ArchiveCollection { local: false },
            ),
            ("/mnt/usb/remote/viewer.gb", StorageKind::LocalDisk),
        ] {
            assert_eq!(mounts.kind(Path::new(path)), expected, "{path}");
        }
        assert_eq!(
            ArchiveMounts::parse("").kind(Path::new("/a")),
            StorageKind::NotKnown
        );
    }

    /// A folder that links to a share is the share, and what lies on one is
    /// never looked at: the mount table alone answers for it.
    #[test]
    fn a_path_is_judged_by_where_its_links_lead_part_by_part() {
        let dir = tempfile::tempdir().expect("folder");
        let root = dir.path().canonicalize().expect("real folder");
        let (share, later) = (root.join("share"), root.join("later"));
        for folder in [&share, &later, &root.join("games")] {
            std::fs::create_dir(folder).expect("folder");
        }
        let link = |to: &Path, at: &str| {
            std::os::unix::fs::symlink(to, root.join(at)).expect("link");
        };
        link(&share, "nes");
        link(Path::new("../share/game.zip"), "games/one.zip");
        link(Path::new("plain.zip"), "games/two.zip");
        link(&later, "waiting");
        link(&root.join("ring-b"), "ring-a");
        link(&root.join("ring-a"), "ring-b");
        // On the share itself a link leads back to the local disk: it is not
        // followed, because reading it would already ask the share.
        link(&root.join("games"), "share/back");
        let mounts = ArchiveMounts::parse(&format!(
            "36 35 98:0 / / rw - ext4 /dev/sda1 rw\n\
             44 36 0:63 / {} rw - nfs4 server:/games rw\n\
             45 36 0:64 / {} rw - autofs systemd-1 rw\n",
            share.display(),
            later.display()
        ));
        let at = |path: &str| mounts.kind_reached(&root.join(path));
        assert_eq!(at("games/two.zip"), StorageKind::LocalDisk);
        assert_eq!(at("games/missing.zip"), StorageKind::LocalDisk);
        assert_eq!(at("nes/game.zip"), StorageKind::Network);
        assert_eq!(at("games/one.zip"), StorageKind::Network);
        assert_eq!(at("share/back/two.zip"), StorageKind::Network);
        assert_eq!(at("waiting/game.zip"), StorageKind::NotKnown);
        assert_eq!(at("ring-a/game.zip"), StorageKind::NotKnown);
    }

    #[test]
    fn with_no_process_information_nothing_is_called_local() {
        let info = "\
36 35 98:0 / / rw - ext4 /dev/sda1 rw
42 36 0:62 / /mnt/usb/ratarmount rw - fuse FuseMount rw
";
        let mut mounts = ArchiveMounts::parse(info);
        mounts.probe(Duration::from_secs(5));
        assert!(mounts.mounts.iter().all(|m| !m.local_backing));
        assert!(!mounts.readable(Path::new("/mnt/usb/ratarmount/a.gba")));
    }

    #[test]
    fn a_mount_that_does_not_answer_is_never_read() {
        let mut mounts = ArchiveMounts::parse(INFO);
        // Not present on this machine, so the quick look fails: not readable.
        mounts.probe(Duration::from_secs(5));
        assert!(!mounts.readable(Path::new("/mnt/usbdrive/games/gba/ratarmount/Game.gba")));
    }

    #[test]
    fn a_neighbouring_folder_is_not_inside_the_mount() {
        let mounts = ArchiveMounts::parse(INFO);
        assert!(!mounts.covers(Path::new("/mnt/usbdrive/games/gba/ratarmount-old/a.gba")));
    }
}
