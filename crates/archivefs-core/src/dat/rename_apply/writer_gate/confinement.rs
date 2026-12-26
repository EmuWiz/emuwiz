//! Exception for an EmuWiz that the kernel shows cannot write here.
//!
//! A sandboxed test instance (a `bwrap` jail with the real filesystem bound
//! read-only and a private scratch folder) registers inside its own scratch
//! profile under its in-jail PID, so from outside it looks like an older,
//! unregistered writer and closed the gate for every other EmuWiz of the user,
//! the installed one included.
//!
//! Nothing the peer says about itself is believed: not a flag, not its name,
//! not its environment, not its command line. The evidence is the kernel's:
//! the peer's own mount table (`/proc/<pid>/mountinfo`), its capabilities and
//! its open descriptors. The peer is excepted only when
//!
//! - it lives in another mount namespace whose root is this process's root
//!   (so paths mean the same file in both), and in another process
//!   namespace;
//! - none of its mounts is this process's `/proc` (through
//!   `/proc/<pid>/root` that would reach every file here), and none of its
//!   descriptors, nor its working directory, is on it;
//! - it cannot change its mounts: no new privileges, and either no
//!   capabilities or capabilities only inside a user namespace of its own
//!   (a `--fuse` jail: measured on Saltbox 2026-12-25, its root cannot make
//!   the read-only bind of the real filesystem writable, neither by
//!   remounting it nor by binding it again; the kernel locks the flag);
//! - no writable mount of its namespace exposes any place this process keeps
//!   Undo state in or is changing: the profile roots, every journal folder
//!   and every game folder of the work in hand;
//! - no descriptor, unless opened on a read-only mount of its own, nor its
//!   working directory, is in such a place, and no such descriptor is on a folder that contains one (an open
//!   folder handed down from outside the jail reaches everything below it);
//! - none of those places is on a FUSE or union filesystem, whose real
//!   storage a mount of another device could alias;
//! - its identity, namespaces, privileges and mounts read the same before and
//!   after, and its descriptors and working directory are harmless in BOTH
//!   readings. They need not be the same ones: a program at work opens and
//!   closes files all the time, and demanding an unchanged list closed the
//!   gate of the installed EmuWiz at random whenever a sandboxed copy was busy
//!   (two bulk renames cut off, 2026-12-26). Nothing is lost by it: what the
//!   peer opens through its own read-only mounts cannot be written, its writable
//!   mounts are judged themselves and hold still, and a descriptor handed down
//!   from outside stays open until it is closed, so it is seen and judged.
//!
//! Every writable mount counts, reachable or shadowed: the check never tries
//! to work out which mount is on top. Anything unreadable, unparsable or
//! unexpected is "unknown", and unknown blocks as before. A process confined
//! only by rules another process cannot see (Landlock, seccomp) shares this
//! mount namespace and is never excepted here.

use super::Blocked;
use super::profile::{Environment, process_identity, read_bounded_text, resolved, roots};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// One line of a mount table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    id: u64,
    parent: u64,
    device: String,
    /// The part of the filesystem this mount shows.
    root: PathBuf,
    point: PathBuf,
    read_only: bool,
    kind: String,
    super_options: String,
}

/// `\040`-style escapes of mountinfo fields.
fn unescape(field: &str) -> Option<PathBuf> {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            let digits = field.get(i + 1..i + 4)?;
            out.push(u8::from_str_radix(digits, 8).ok()?);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

/// `kind:[number]`, the name the kernel gives a namespace handle.
fn is_namespace_handle(root: &str) -> bool {
    root.split_once(":[")
        .and_then(|(kind, rest)| Some((kind, rest.strip_suffix(']')?)))
        .is_some_and(|(kind, number)| {
            !kind.is_empty()
                && kind.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                && !number.is_empty()
                && number.bytes().all(|b| b.is_ascii_digit())
        })
}

/// Parses a whole mount table; one bad line makes the table unknown.
fn parse(table: &str) -> Option<Vec<Mount>> {
    let mut mounts = Vec::new();
    for line in table.lines() {
        let (left, right) = line.split_once(" - ")?;
        let mut fields = left.split(' ');
        let id = fields.next()?.parse().ok()?;
        let parent: u64 = fields.next()?.parse().ok()?;
        let device = fields.next()?.to_string();
        let root = unescape(fields.next()?)?;
        let point = unescape(fields.next()?)?;
        let options = fields.next()?;
        let mut right = right.split(' ');
        let kind = right.next()?.to_string();
        let _source = right.next()?;
        let super_options = right.next().unwrap_or_default().to_string();
        // A namespace handle kept open by a bind mount (`net:[4026…]` from
        // Docker or `ip netns`) is not a file tree: nothing of ours can be
        // reached through it. Any other root that is not a path still makes
        // the table unknown.
        if kind == "nsfs" && !root.is_absolute() && root.to_str().is_some_and(is_namespace_handle) {
            continue;
        }
        if !root.is_absolute() || !point.is_absolute() || !device.contains(':') {
            return None;
        }
        let mut read_only = None;
        for option in options.split(',') {
            match option {
                "ro" => read_only = Some(true),
                "rw" => read_only = Some(false),
                _ => {}
            }
        }
        mounts.push(Mount {
            id,
            parent,
            device,
            root,
            point,
            read_only: read_only?,
            kind,
            super_options,
        });
    }
    (!mounts.is_empty()).then_some(mounts)
}

/// A place of this process as the kernel names it: the filesystem's device
/// and the path inside that filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Place {
    host: PathBuf,
    device: String,
    inside: PathBuf,
}

/// The mount a path of this process is on (the kernel's answer, not a guess
/// from the table): the mount id of a descriptor opened on its nearest
/// existing ancestor.
fn mount_id_of(path: &Path) -> Option<u64> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let mut existing = path;
    let file = loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(existing)
        {
            Ok(file) => break file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                existing = existing.parent()?;
            }
            Err(_) => return None,
        }
    };
    std::fs::read_to_string(format!("/proc/self/fdinfo/{}", file.as_raw_fd()))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:")?.trim().parse().ok())
}

/// Filesystems that show files stored elsewhere: a writable mount of the real
/// storage would not share their device, so a place on one is unknown.
fn aliases_other_storage(kind: &str) -> bool {
    kind == "fuse"
        || kind == "fuseblk"
        || kind.starts_with("fuse.")
        || matches!(kind, "overlay" | "aufs" | "unionfs")
}

fn place(host: &Path, own: &[Mount], mount_of: &dyn Fn(&Path) -> Option<u64>) -> Option<Place> {
    let host = resolved(host)?;
    let id = mount_of(&host)?;
    let mount = own.iter().find(|mount| mount.id == id)?;
    if aliases_other_storage(&mount.kind) {
        return None;
    }
    let inside = mount.root.join(host.strip_prefix(&mount.point).ok()?);
    Some(Place {
        host,
        device: mount.device.clone(),
        inside,
    })
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Whether a writable mount of the peer could reach `place`.
fn exposes(mount: &Mount, place: &Place) -> Option<bool> {
    if mount.read_only {
        return Some(false);
    }
    // A layered filesystem writes into folders named in its options, on some
    // other filesystem: compare those, as paths.
    if mount.kind == "overlay" {
        for option in mount.super_options.split(',') {
            let Some((key, value)) = option.split_once('=') else {
                continue;
            };
            if matches!(key, "upperdir" | "workdir" | "lowerdir") {
                for folder in value.split(':') {
                    let folder = unescape(folder)?;
                    if !folder.is_absolute() {
                        return None;
                    }
                    if overlaps(&folder, &place.host) || overlaps(&folder, &place.inside) {
                        return Some(true);
                    }
                }
            }
        }
        return Some(false);
    }
    Some(mount.device == place.device && overlaps(&mount.root, &place.inside))
}

/// A jail started with `--ro-bind / / --proc /proc` holds this process's
/// /proc (bind mounts are recursive) with the jail's own /proc mounted on
/// exactly that spot (measured on Saltbox 2026-12-06). It is out of reach
/// when a proc mount sits on it at the same point: the peer has no
/// capabilities and no new privileges (required too), and mounts copied into
/// a less privileged mount namespace are locked by the kernel (MNT_LOCKED),
/// so not even a nested user namespace can take the cover off. Anything it
/// opened before the cover was put on is refused by its descriptors and
/// working folder.
fn covered_by_own_proc(ours: &Mount, mounts: &[Mount]) -> bool {
    mounts.iter().any(|cover| {
        cover.parent == ours.id
            && cover.point == ours.point
            && cover.kind == "proc"
            && cover.device != ours.device
    })
}

/// `key:` line of `/proc/<pid>/status`.
fn status(text: &str, key: &str) -> Option<String> {
    text.lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
        .map(|value| value.trim().to_string())
}

/// What the peer can gain: nothing (`Some(false)`), or capabilities that only
/// hold inside a user namespace of its own (`Some(true)`, a `--fuse` jail
/// whose root can mount inside its own namespace). `None` when it can gain
/// privileges (no `NoNewPrivs`) or any of this cannot be read. Whether those
/// capabilities reach anything of ours is decided by [`Inspector::examine`],
/// from the peer's user namespace and its mounts, never from this alone.
fn powers(process: &Path) -> Option<bool> {
    let text = read_bounded_text(&process.join("status"))?;
    let zero = |key: &str| {
        status(&text, key)
            .is_some_and(|value| !value.is_empty() && value.bytes().all(|b| b == b'0'))
    };
    if status(&text, "NoNewPrivs").as_deref() != Some("1") {
        return None;
    }
    // Every capability set must be readable, so an unreadable one never
    // passes for an empty one.
    for key in ["CapEff", "CapPrm", "CapInh", "CapAmb", "CapBnd"] {
        status(&text, key).filter(|value| !value.is_empty())?;
    }
    Some(!(zero("CapEff") && zero("CapPrm") && zero("CapInh") && zero("CapAmb")))
}

/// What must not change about the peer while it is read, compared before and
/// after.
#[derive(PartialEq, Eq)]
struct Evidence {
    identity: (String, (u64, u64)),
    namespace: PathBuf,
    process_namespace: PathBuf,
    /// The kernel identity (device, inode) of the peer's user namespace:
    /// its capabilities hold in it and in every namespace below it.
    user_namespace: Option<(u64, u64)>,
    /// The peer's network namespace (read only for a capable peer).
    network_namespace: PathBuf,
    /// It holds capabilities (see [`powers`]).
    capable: bool,
    root: (u64, u64),
    mounts: Vec<Mount>,
}

/// What the peer has open right now. It changes all the time in a program at
/// work, so each reading is judged by itself.
struct Openings {
    working_folder: PathBuf,
    /// Open descriptors: where each leads and the mount it is on.
    handles: Vec<(PathBuf, u64)>,
}

/// `None` when any of it cannot be read. A descriptor closed while the list
/// is read is no longer open and is passed over; one whose number was given to
/// another file meanwhile makes the reading unknown.
fn openings(process: &Path) -> Option<Openings> {
    let working_folder = std::fs::read_link(process.join("cwd")).ok()?;
    let mut handles = Vec::new();
    'descriptors: for entry in std::fs::read_dir(process.join("fd")).ok()? {
        let entry = entry.ok()?;
        let link = || match std::fs::read_link(entry.path()) {
            Ok(target) => Some(Some(target)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
            Err(_) => None,
        };
        // Its number may be given to the next file at any moment: only this
        // descriptor is read again then, not the whole list.
        for _ in 0..DESCRIPTOR_READS {
            let Some(target) = link()? else {
                continue 'descriptors;
            };
            let mount = descriptor_mount(&process.join("fdinfo").join(entry.file_name()));
            match link()? {
                None => continue 'descriptors,
                Some(again) if again == target => {
                    handles.push((target, mount?));
                    continue 'descriptors;
                }
                Some(_) => {}
            }
        }
        return None;
    }
    Some(Openings {
        working_folder,
        handles,
    })
}

/// How often one descriptor is read while its number changes hands.
const DESCRIPTOR_READS: usize = 16;

/// The `mnt_id:` line of a descriptor's `fdinfo`.
fn descriptor_mount(fdinfo: &Path) -> Option<u64> {
    read_bounded_text(fdinfo)?
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:")?.trim().parse().ok())
}

fn evidence(
    table: &Path,
    pid: u32,
    user_identity: &dyn Fn(&Path) -> Option<(u64, u64)>,
) -> Option<Evidence> {
    let process = table.join(pid.to_string());
    let root = std::fs::metadata(process.join("root")).ok()?;
    let capable = powers(&process)?;
    Some(Evidence {
        identity: process_identity(table, pid)?,
        namespace: std::fs::read_link(process.join("ns/mnt")).ok()?,
        process_namespace: std::fs::read_link(process.join("ns/pid")).ok()?,
        user_namespace: if capable {
            Some(user_identity(&process.join("ns/user"))?)
        } else {
            None
        },
        network_namespace: if capable {
            std::fs::read_link(process.join("ns/net")).ok()?
        } else {
            PathBuf::new()
        },
        capable,
        root: (root.dev(), root.ino()),
        mounts: parse(&read_bounded_text(&process.join("mountinfo"))?)?,
    })
}

pub(super) struct Inspector<'a> {
    /// The process table (`/proc`, or a test's fake one).
    pub table: &'a Path,
    pub own_pid: u32,
    pub environment: &'a Environment,
    /// Journal folders and game folders of the work in hand.
    pub working: &'a [PathBuf],
    pub mount_of: &'a dyn Fn(&Path) -> Option<u64>,
    /// Whether the user namespace behind a `ns/user` handle lies strictly
    /// below this process's own (see [`peer_is_below_us`]).
    pub peer_below: &'a dyn Fn(&Path) -> bool,
    /// The kernel identity (device, inode) of the namespace a `ns/user`
    /// handle leads to.
    pub user_identity: &'a dyn Fn(&Path) -> Option<(u64, u64)>,
}

impl Inspector<'_> {
    /// `Some` only when the kernel shows `pid` cannot write any place of ours.
    #[cfg(test)]
    fn confined(&self, pid: u32, between: impl FnOnce()) -> Option<()> {
        self.examine(pid, between).ok()
    }

    /// As [`Self::confined`], naming the first thing that kept the gate
    /// closed, and whether it was shown ([`Blocked::Conflict`]) or only could
    /// not be settled in this reading ([`Blocked::Unsettled`]).
    pub(super) fn examine(&self, pid: u32, between: impl FnOnce()) -> Result<(), Blocked> {
        use Blocked::{Conflict, Unsettled};
        let own_process = self.table.join(self.own_pid.to_string());
        let own_table = || parse(&read_bounded_text(&own_process.join("mountinfo"))?);
        let own = own_table().ok_or(Unsettled(
            "this process's own mount table could not be read",
        ))?;
        let own_namespace = std::fs::read_link(own_process.join("ns/mnt"))
            .map_err(|_| Unsettled("this process's own mount namespace could not be read"))?;
        let own_root = std::fs::metadata(own_process.join("root"))
            .map_err(|_| Unsettled("this process's own root could not be read"))?;
        let before = evidence(self.table, pid, self.user_identity).ok_or(Unsettled(
            "its mounts or privileges could not be read, or it can remount",
        ))?;
        // The same namespace proves nothing here (the profile proof covers
        // that case); another root would make paths incomparable.
        if before.namespace == own_namespace {
            return Err(Conflict("it shares this process's mount namespace"));
        }
        if before.root != (own_root.dev(), own_root.ino()) {
            return Err(Conflict("its root folder is not this process's root"));
        }
        let own_process_namespace = std::fs::read_link(own_process.join("ns/pid"))
            .map_err(|_| Unsettled("this process's own process namespace could not be read"))?;
        if before.process_namespace == own_process_namespace {
            return Err(Conflict("it shares this process's process namespace"));
        }
        // Capabilities are harmless to us only inside a user namespace that
        // is not ours: there they hold over that namespace's own mounts, and
        // the read-only flag of a mount copied in from here is locked by the
        // kernel. The namespaces themselves are compared (their kernel
        // identities), never a name or a variable. In our own user namespace
        // the same capabilities could remount anything.
        if before.capable {
            // Capabilities hold in their own user namespace and in every
            // namespace below it. They are harmless to us only if that
            // namespace is shown to lie strictly below ours; a sibling, an
            // ancestor (the checking EmuWiz may itself run in a container,
            // with the peer a real root process outside it), our own, or
            // anything not shown is conflicting.
            if before.user_namespace.is_none()
                || !(self.peer_below)(&self.table.join(pid.to_string()).join("ns/user"))
            {
                return Err(Conflict(
                    "its capabilities are not shown to be confined to a user namespace below this process's own",
                ));
            }
            // In our network namespace it could reach this user's abstract
            // sockets (services that write for it, such as another EmuWiz).
            let own_network = std::fs::read_link(own_process.join("ns/net"))
                .map_err(|_| Unsettled("this process's own network namespace could not be read"))?;
            if before.network_namespace == own_network {
                return Err(Conflict(
                    "it holds capabilities in this process's network namespace",
                ));
            }
        }
        // This process's /proc: through /proc/<pid>/root it reaches every
        // file here, whatever its own mount flags say.
        let own_proc: Vec<&Mount> = own.iter().filter(|mount| mount.kind == "proc").collect();
        if before.mounts.iter().any(|mount| {
            mount.kind == "proc"
                && own_proc.iter().any(|ours| ours.device == mount.device)
                && !covered_by_own_proc(mount, &before.mounts)
        }) {
            return Err(Conflict("it can see this process's /proc"));
        }
        // A descriptor on our /proc, through our own mount or through the
        // jail's copy of it (another mount id, the same procfs device).
        let proc_copies: Vec<u64> = before
            .mounts
            .iter()
            .filter(|mount| {
                mount.kind == "proc" && own_proc.iter().any(|ours| ours.device == mount.device)
            })
            .map(|mount| mount.id)
            .collect();
        let mut places = Vec::new();
        let roots = roots(self.environment)
            .ok_or(Conflict("this process's profile folders are not set"))?;
        for host in roots.iter().chain(self.working) {
            places.push(place(host, &own, self.mount_of).ok_or(Unsettled(
                "a folder of this process could not be placed on a mount",
            ))?);
        }
        for mount in &before.mounts {
            for place in &places {
                if exposes(mount, place)
                    .ok_or(Conflict("one of its mounts could not be understood"))?
                {
                    return Err(Conflict(
                        "one of its writable mounts reaches a folder of this process",
                    ));
                }
            }
        }
        // Judged by itself in each reading (see the module text).
        let open_files = || -> Result<(), Blocked> {
            let open = openings(&self.table.join(pid.to_string()))
                .ok_or(Unsettled("its open files could not be read"))?;
            if open.handles.iter().any(|(_, mount)| {
                own_proc.iter().any(|ours| ours.id == *mount) || proc_copies.contains(mount)
            }) || own_proc
                .iter()
                .any(|ours| open.working_folder.starts_with(&ours.point))
            {
                return Err(Conflict("it has this process's /proc open"));
            }
            // Pipes, sockets and anonymous objects are not files of ours;
            // "/memfd:name (deleted)" and the like never lie under a place.
            if places
                .iter()
                .any(|place| open.working_folder.starts_with(&place.host))
            {
                return Err(Conflict("it has a file or folder of this process open"));
            }
            // Opened through one of its own READ-ONLY mounts (its mount id is
            // in the peer's table): nothing can be written through it. So a
            // sandboxed copy that lists `/mnt` or reads a file of ours through
            // its read-only view is no writer. What was opened on any other
            // mount, a writable one of its own included, is judged by name.
            let could_write = |mount: &u64| {
                !before
                    .mounts
                    .iter()
                    .any(|own| own.id == *mount && own.read_only)
            };
            for (handle, _) in open
                .handles
                .iter()
                .filter(|(path, mount)| path.is_absolute() && could_write(mount))
            {
                if places.iter().any(|place| handle.starts_with(&place.host)) {
                    return Err(Conflict("it has a file or folder of this process open"));
                }
                // A folder above a place, opened outside the jail and handed
                // down, reaches the place through its own mount, not the
                // jail's. (The working folder needs no such check: entering a
                // namespace moves it onto that namespace's mounts, checked
                // above.)
                if places.iter().any(|place| place.host.starts_with(handle)) {
                    return Err(Conflict(
                        "it has a folder containing one of this process's folders open",
                    ));
                }
            }
            Ok(())
        };
        open_files()?;
        between();
        open_files()?;
        let after = evidence(self.table, pid, self.user_identity)
            .ok_or(Unsettled("it could not be read a second time"))?;
        if after != before {
            return Err(Unsettled(
                "its mounts or privileges changed while they were read",
            ));
        }
        if own_table().ok_or(Unsettled(
            "this process's own mount table could not be read",
        ))? != own
        {
            return Err(Unsettled(
                "this process's own mounts changed while they were read",
            ));
        }
        Ok(())
    }
}

/// The kernel identity of the namespace a `ns/*` handle leads to.
fn namespace_identity(handle: &Path) -> Option<(u64, u64)> {
    let file = std::fs::File::open(handle).ok()?;
    let facts = file.metadata().ok()?;
    Some((facts.dev(), facts.ino()))
}

/// Whether the user namespace behind this `ns/user` handle lies strictly
/// BELOW this process's own: walking up from it (`NS_GET_PARENT`) meets ours
/// after at least one step. Capabilities held there reach only namespaces
/// below it, never ours. Positive proof only: an error (EPERM included, which
/// also means "the parent is outside what we may see"), a walk of more than 32
/// steps, or never meeting ours is "not shown", and not shown counts as
/// conflicting. A sibling or an ancestor is never shown below us.
fn peer_is_below_us(handle: &Path) -> bool {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // _IO(0xb7, 2)
    const NS_GET_PARENT: libc::c_ulong = 0xb702;
    let Some(ours) = namespace_identity(Path::new("/proc/self/ns/user")) else {
        return false;
    };
    let Ok(file) = std::fs::File::open(handle) else {
        return false;
    };
    let mut current = OwnedFd::from(file);
    for _ in 0..32 {
        // SAFETY: a plain ioctl on an open namespace descriptor; the result
        // is a new descriptor owned here, or -1.
        let parent = unsafe { libc::ioctl(current.as_raw_fd(), NS_GET_PARENT) };
        if parent < 0 {
            return false;
        }
        // SAFETY: `parent` is a fresh descriptor returned by the kernel
        // that nothing else owns.
        current = unsafe { OwnedFd::from_raw_fd(parent) };
        let Ok(facts) = std::fs::File::from(match current.try_clone() {
            Ok(copy) => copy,
            Err(_) => return false,
        })
        .metadata() else {
            return false;
        };
        if (facts.dev(), facts.ino()) == ours {
            return true;
        }
    }
    false
}

/// Journal folders and game folders this process is working on, remembered
/// for the rest of its life: a peer that can write any of them conflicts.
fn working() -> &'static std::sync::Mutex<Vec<PathBuf>> {
    static WORKING: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());
    &WORKING
}

/// Remembers a journal folder or game folder of the work in hand.
pub(in crate::dat::rename_apply) fn protect(path: &Path) {
    if !path.is_absolute() {
        return;
    }
    if let Ok(mut guard) = working().lock()
        && !guard.iter().any(|known| known == path)
    {
        guard.push(path.to_path_buf());
    }
}

/// Whether the kernel shows that `pid` cannot write any place of ours.
pub(super) fn verified_confined(
    table: &Path,
    pid: u32,
    environment: &Environment,
) -> Result<(), Blocked> {
    let Ok(working) = working().lock().map(|guard| guard.clone()) else {
        return Err(Blocked::Conflict(
            "the list of folders in hand could not be read",
        ));
    };
    Inspector {
        table,
        own_pid: std::process::id(),
        environment,
        working: &working,
        mount_of: &mount_id_of,
        peer_below: &peer_is_below_us,
        user_identity: &namespace_identity,
    }
    .examine(pid, || {})
}

/// Why the EmuWiz with this PID is not shown to be unable to write here
/// (`None` when it is shown so). A diagnostic only; it decides nothing.
pub(in crate::dat::rename_apply) fn why_not_confined(pid: u32) -> Option<&'static str> {
    let Ok(working) = working().lock().map(|guard| guard.clone()) else {
        return Some("the list of folders in hand could not be read");
    };
    let environment: Environment = std::env::vars_os().collect();
    Inspector {
        table: Path::new("/proc"),
        own_pid: std::process::id(),
        environment: &environment,
        working: &working,
        mount_of: &mount_id_of,
        peer_below: &peer_is_below_us,
        user_identity: &namespace_identity,
    }
    .examine(pid, || {})
    .err()
    .map(Blocked::reason)
}

#[cfg(test)]
mod tests;
