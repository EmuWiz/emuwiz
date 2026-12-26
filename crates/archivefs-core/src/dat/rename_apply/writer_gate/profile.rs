//! Conservative exception for provably separate default GUI profiles.
//!
//! Old builds may ignore newer root overrides, so inspect the union of explicit,
//! XDG and HOME roots, with both application names. Never infer isolation from
//! HOME alone. Non-default command lines remain subject to the original gate:
//! they can select journals outside the profile, including positional paths.
//!
//! Both profiles belong to programs at work, so their files come and go while
//! they are read. What must hold is that each of the two readings shows them
//! separate, not that nothing changed between the readings (demanding that
//! closed the gate at random, 2026-12-26). A reading that could not be
//! completed is [`Unsettled`], never proof, and may be taken again.

use super::Blocked::{self, Conflict, Unsettled};
use super::{executable_identity, start_time};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::{
    ffi::OsStringExt,
    fs::{MetadataExt, OpenOptionsExt},
};
use std::path::{Component, Path, PathBuf};

type Identity = (u64, u64);
pub(super) type Environment = Vec<(OsString, OsString)>;

fn identity(path: &Path) -> Option<Identity> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.dev(), m.ino()))
}

struct RootContext {
    // Retaining the mount object prevents its kernel ID being recycled while
    // this evidence is in use, even if a mount is detached during inspection.
    _directory: std::fs::File,
    identity: (u64, u64, u64),
}

fn root_context(path: &Path) -> Option<RootContext> {
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
        .open(path)
        .ok()?;
    let metadata = directory.metadata().ok()?;
    let info =
        std::fs::read_to_string(format!("/proc/self/fdinfo/{}", directory.as_raw_fd())).ok()?;
    let mount = info
        .lines()
        .find_map(|line| line.strip_prefix("mnt_id:")?.trim().parse::<u64>().ok())?;
    Some(RootContext {
        _directory: directory,
        identity: (metadata.dev(), metadata.ino(), mount),
    })
}

pub(super) fn process_identity(root: &Path, pid: u32) -> Option<(String, Identity)> {
    Some((start_time(root, pid)?, executable_identity(root, pid)?))
}

fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(1_048_577).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= 1_048_576 && bytes.last() == Some(&0)).then_some(bytes)
}

/// A bounded text file of the process table (a mount table, a status).
pub(super) fn read_bounded_text(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(4_194_305).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= 4_194_304)
        .then(|| String::from_utf8(bytes).ok())
        .flatten()
}

fn environment(path: &Path) -> Option<Environment> {
    let bytes = read_bounded(path)?;
    let mut values = Vec::new();
    for entry in bytes[..bytes.len() - 1].split(|b| *b == 0) {
        let split = entry.iter().position(|b| *b == b'=')?;
        let key = OsString::from_vec(entry[..split].to_vec());
        if values.iter().any(|(previous, _)| previous == &key) {
            return None;
        }
        values.push((key, OsString::from_vec(entry[split + 1..].to_vec())));
    }
    Some(values)
}

fn default_gui(path: &Path) -> Option<()> {
    let bytes = read_bounded(path)?;
    // No arguments at all: flags and positional journal paths both fail closed.
    if bytes[..bytes.len() - 1].contains(&0) {
        return None;
    }
    let executable = PathBuf::from(OsString::from_vec(bytes[..bytes.len() - 1].to_vec()));
    matches!(
        executable.file_name()?.to_str()?,
        "emuwiz" | "emuwiz-gui" | "emuwiz-v2" | "archivefs" | "archivefs-gui"
    )
    .then_some(())
}

pub(super) fn roots(env: &Environment) -> Option<Vec<PathBuf>> {
    let get = |key: &str| {
        env.iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| PathBuf::from(v))
    };
    // HOME is required even with overrides: older builds may ignore those.
    let home = get("HOME").or_else(|| get("USERPROFILE"))?;
    let config = crate::app_dirs::config_dir_in_with_roots(
        &home,
        get("EMUWIZ_CONFIG_HOME").as_deref(),
        get("XDG_CONFIG_HOME").as_deref(),
    )
    .ok()?;
    let data = crate::app_dirs::data_dir_in_with_roots(
        &home,
        get("EMUWIZ_DATA_HOME").as_deref(),
        get("XDG_DATA_HOME").as_deref(),
    )
    .ok()?;
    // A changed HOME string and non-existent projected paths are not enough.
    // Require the active profile roots to be real directories as well.
    if !std::fs::metadata(config).ok()?.is_dir() || !std::fs::metadata(data).ok()?.is_dir() {
        return None;
    }
    let mut roots = Vec::new();
    for (explicit, xdg, default) in [
        ("EMUWIZ_CONFIG_HOME", "XDG_CONFIG_HOME", ".config"),
        ("EMUWIZ_DATA_HOME", "XDG_DATA_HOME", ".local/share"),
    ] {
        if let Some(path) = get(explicit) {
            roots.push(path);
        }
        for base in [Some(home.join(default)), get(xdg)].into_iter().flatten() {
            roots.push(base.join("emuwiz"));
            roots.push(base.join("archivefs"));
        }
    }
    roots.iter().all(|p| p.is_absolute()).then_some(roots)
}

// Missing roots are resolved through their nearest existing ancestor. Permission
// errors, dangling symlinks and ambiguous components never establish isolation.
pub(super) fn resolved(path: &Path) -> Option<PathBuf> {
    if path
        .components()
        .any(|c| !matches!(c, Component::RootDir | Component::Normal(_)))
    {
        return None;
    }
    match std::fs::symlink_metadata(path) {
        Ok(_) => std::fs::canonicalize(path).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Some(resolved(path.parent()?)?.join(path.file_name()?))
        }
        Err(_) => None,
    }
}

struct State {
    paths: Vec<PathBuf>,
    identities: HashSet<Identity>,
}

fn resolved_all(roots: &[PathBuf]) -> Result<Vec<PathBuf>, Blocked> {
    roots
        .iter()
        .map(|path| resolved(path))
        .collect::<Option<_>>()
        .ok_or(Unsettled("a profile folder could not be resolved"))
}

fn state(roots: &[PathBuf]) -> Result<State, Blocked> {
    let gone = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
    let unread = Unsettled("a profile folder could not be read");
    let paths = resolved_all(roots)?;
    let mut identities = HashSet::new();
    let mut pending = paths.clone();
    let mut visited_paths = HashSet::new();
    let mut visited = 0;
    while let Some(path) = pending.pop() {
        if !visited_paths.insert(path.clone()) {
            continue;
        }
        visited += 1;
        if visited > 16_384 {
            return Err(Conflict("its profile is too large to check"));
        }
        let m = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if gone(&e) => continue,
            Err(_) => return Err(unread),
        };
        // A nested alias can route a database or journal outside its root.
        if m.file_type().is_symlink() {
            return Err(Conflict("a profile holds a symbolic link"));
        }
        // Hard-linked files can share data even when canonical paths differ.
        if m.is_file() && m.nlink() != 1 {
            return Err(Unsettled("a profile holds a hard-linked file"));
        }
        if !identities.insert((m.dev(), m.ino())) {
            // Distinct bind aliases can have different child mount topology.
            // Identical inode numbers do not justify skipping the second tree.
            // (A file renamed during the walk also shows twice: only a new
            // reading can tell.)
            return Err(Unsettled("a profile shows one file under two names"));
        }
        if m.is_dir() {
            let entries = match std::fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(e) if gone(&e) => continue,
                Err(_) => return Err(unread),
            };
            for entry in entries {
                pending.push(entry.map_err(|_| unread)?.path());
            }
        } else if !m.is_file() {
            return Err(Conflict("a profile holds something that is not a file"));
        }
    }
    Ok(State { paths, identities })
}

/// What this process proves about its own profile roots. Aliasing between two
/// profiles is visible from the peer's side: any symlink or hard link in the
/// peer's tree that leads into ours is refused by [`state`], and the peer's
/// tree is small and bounded. Walking this process's own tree as well would
/// make the exception unusable for the one profile that is large: a real
/// library's data folder holds hundreds of thousands of cached files, far past
/// the walk's cap, so every isolated development copy would be treated as a
/// possible second writer. The roots themselves and their direct entries are
/// still inspected, so a root or a top-level folder that is an alias fails
/// closed.
fn own_state(roots: &[PathBuf]) -> Result<State, Blocked> {
    let gone = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
    let unread = Unsettled("this process's own profile could not be read");
    let paths = resolved_all(roots)?;
    let mut identities = HashSet::new();
    let mut visited = HashSet::new();
    for path in &paths {
        // The same folder named twice (an XDG variable set to its default
        // location) is one folder; two different names for one inode are
        // still refused below.
        if !visited.insert(path.clone()) {
            continue;
        }
        let m = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if gone(&e) => continue,
            Err(_) => return Err(unread),
        };
        if m.file_type().is_symlink() {
            return Err(Conflict("this process's own profile is a symbolic link"));
        }
        if !identities.insert((m.dev(), m.ino())) {
            return Err(Conflict("this process's own profile has two names"));
        }
        if m.is_dir() {
            for entry in std::fs::read_dir(path).map_err(|_| unread)? {
                let entry = entry.map_err(|_| unread)?;
                let child = match entry.metadata() {
                    Ok(child) => child,
                    Err(e) if gone(&e) => continue,
                    Err(_) => return Err(unread),
                };
                // `DirEntry::metadata` does not follow a symlink.
                if child.file_type().is_symlink() {
                    return Err(Conflict("this process's own profile holds a symbolic link"));
                }
                identities.insert((child.dev(), child.ino()));
                // Everything is walked in full except the explicitly listed
                // bulky, rebuildable folders: a new or oddly named folder can
                // never silently drop out of the proof.
                if child.is_dir() && !bulky_folder(&entry.file_name()) {
                    let inner = state(&[entry.path()])?;
                    identities.extend(inner.identities);
                }
            }
        }
    }
    Ok(State { paths, identities })
}

/// Known bulky folders of a profile that hold only rebuildable downloads and
/// caches (no database, journal, Undo or recovery state). They are the only
/// folders [`own_state`] does not walk; the list is deliberately explicit.
const BULKY_FOLDERS: &[&str] = &[
    "cheat-sources",
    "cache",
    "audit-cache",
    "gui-v2-thumbnails-v1",
    "gecko-provider-cache",
    "generated-cheats",
];

fn bulky_folder(name: &std::ffi::OsStr) -> bool {
    BULKY_FOLDERS.iter().any(|known| name == *known)
}

fn disjoint(a: &State, b: &State) -> Result<(), Blocked> {
    let apart = a.paths.iter().all(|a| {
        b.paths
            .iter()
            .all(|b| !a.starts_with(b) && !b.starts_with(a))
    });
    if !apart {
        return Err(Conflict("its profile overlaps this process's"));
    }
    // The two walks are moments apart, and the number of a file deleted in
    // one profile may already belong to a new file in the other. A file that
    // is really shared is found again by every reading.
    if !a.identities.is_disjoint(&b.identities) {
        return Err(Unsettled("a file seems to be in both profiles"));
    }
    Ok(())
}

/// Whether nothing the process has open (its working folder included) is ours.
/// A descriptor closed while the list is read is no longer open and is passed
/// over; any other unreadable one is unknown, never proof of separation.
fn opens_nothing_of(ours: &State, process: &Path) -> Result<(), Blocked> {
    let unread = Unsettled("its open files could not be read");
    let mut handles = vec![process.join("cwd")];
    std::fs::read_link(&handles[0]).map_err(|_| unread)?;
    for entry in std::fs::read_dir(process.join("fd")).map_err(|_| unread)? {
        handles.push(entry.map_err(|_| unread)?.path());
    }
    for handle in handles {
        let target = match std::fs::read_link(&handle) {
            Ok(target) => target,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(unread),
        };
        if !target.is_absolute() {
            continue;
        }
        let held = Conflict("it has a file or folder of this process open");
        // By the kernel's own name first: it also names a file of ours that
        // was deleted or replaced while the peer kept it open.
        if ours.paths.iter().any(|path| target.starts_with(path)) {
            return Err(held);
        }
        let closed = || {
            std::fs::read_link(&handle)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        match std::fs::canonicalize(&handle) {
            Ok(canonical) => {
                if ours.paths.iter().any(|path| canonical.starts_with(path)) {
                    return Err(held);
                }
            }
            // An unresolvable name is accepted only for a provably anonymous
            // memory file (a software graphics driver keeps
            // "/memfd:... (deleted)" open), never for any deleted file:
            // a file of ours replaced by rename keeps its old inode open
            // in the peer, and that inode is one we cannot name.
            Err(_) => {
                if closed() {
                    continue;
                }
                if !anonymous_memory_file(&handle) {
                    return Err(Unsettled("it has a deleted file open"));
                }
            }
        }
        match identity(&handle) {
            Some(identity) if ours.identities.contains(&identity) => {
                return Err(Unsettled("a file it has open seems to be this process's"));
            }
            None if !closed() => return Err(unread),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
fn isolated(root: &Path, pid: u32, ours: &Environment, after: impl FnOnce()) -> Option<()> {
    isolated_in_context(root, pid, ours, after, root_context)
}

#[cfg(test)]
fn isolated_in_context(
    root: &Path,
    pid: u32,
    ours: &Environment,
    after: impl FnOnce(),
    context: impl FnMut(&Path) -> Option<RootContext>,
) -> Option<()> {
    examine(root, pid, ours, after, context).ok()
}

/// `Ok` only when both readings show the peer's profile separate from ours.
fn examine(
    root: &Path,
    pid: u32,
    ours: &Environment,
    after: impl FnOnce(),
    mut context: impl FnMut(&Path) -> Option<RootContext>,
) -> Result<(), Blocked> {
    let unread = Unsettled("the process could not be read");
    let process = root.join(pid.to_string());
    // Retain the kernel process-directory object: a replacement with the same
    // PID and a coincidentally equal start-time tick is still a different task.
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(&process)
        .map_err(|_| unread)?;
    let metadata = directory.metadata().map_err(|_| unread)?;
    let directory_identity = (metadata.dev(), metadata.ino());
    let before = process_identity(root, pid).ok_or(unread)?;
    let namespace = std::fs::read_link(process.join("ns/mnt")).map_err(|_| unread)?;
    let peer_root = context(&process.join("root")).ok_or(unread)?;
    let own_root = context(Path::new("/")).ok_or(unread)?;
    let command = read_bounded(&process.join("cmdline")).ok_or(unread)?;
    // Environment paths must mean the same thing in both processes.
    if namespace != std::fs::read_link("/proc/self/ns/mnt").map_err(|_| unread)?
        || peer_root.identity != own_root.identity
    {
        return Err(Conflict("it sees another file tree than this process"));
    }
    default_gui(&process.join("cmdline")).ok_or(Conflict("it was started with arguments"))?;
    default_gui(&root.join(std::process::id().to_string()).join("cmdline"))
        .ok_or(Conflict("this process was started with arguments"))?;
    let peer_env = environment(&process.join("environ")).ok_or(unread)?;
    let our_roots = roots(ours).ok_or(Conflict("this process's profile folders are not set"))?;
    let peer_roots = roots(&peer_env).ok_or(Conflict("its profile folders are not set"))?;
    let read_profiles = || -> Result<(State, State), Blocked> {
        let ours = own_state(&our_roots)?;
        let theirs = state(&peer_roots)?;
        disjoint(&ours, &theirs)?;
        // Even a default-profile process may retain a previously selected
        // journal.
        opens_nothing_of(&ours, &process)?;
        Ok((ours, theirs))
    };
    let first = read_profiles()?;
    after();
    let second = read_profiles()?;
    // Bracket the evidence with process identity and filesystem observations.
    // Exit, exec, PID reuse or a changed root/alias invalidates the exception.
    let unchanged = identity(&process) == Some(directory_identity)
        && process_identity(root, pid) == Some(before)
        && std::fs::read_link(process.join("ns/mnt")).is_ok_and(|now| now == namespace)
        && context(&process.join("root")).is_some_and(|now| now.identity == peer_root.identity)
        && read_bounded(&process.join("cmdline")).is_some_and(|now| now == command)
        && environment(&process.join("environ")).is_some_and(|now| now == peer_env)
        && first.0.paths == second.0.paths
        && first.1.paths == second.1.paths;
    if unchanged {
        Ok(())
    } else {
        Err(Unsettled("the process changed while it was read"))
    }
}

/// The device of the kernel's internal memory-file filesystem, read from a
/// memory file this process makes itself once. `None` when that fails.
fn memory_file_device() -> Option<u64> {
    #[cfg(test)]
    {
        if MEMFD_PROBE_FAILS.with(|fails| fails.get()) {
            return None;
        }
    }
    static DEVICE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *DEVICE.get_or_init(|| {
        use std::os::fd::FromRawFd;
        // SAFETY: a plain syscall; the result is a descriptor owned here.
        let raw = unsafe { libc::memfd_create(c"emuwiz-probe".as_ptr(), 0) };
        if raw < 0 {
            return None;
        }
        // SAFETY: `raw` is a fresh descriptor that nothing else owns.
        let file = unsafe { std::fs::File::from_raw_fd(raw) };
        Some(file.metadata().ok()?.dev())
    })
}

#[cfg(test)]
thread_local! {
    static MEMFD_PROBE_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the open handle is provably an anonymous memory file: its kernel
/// name starts with "/memfd:", it has no name at all (link count 0), and it
/// lives on the same device as a memory file this process makes itself (so a
/// deleted file on a real filesystem that is merely called "/memfd:..." is
/// not taken for one). Any read that fails is "no".
fn anonymous_memory_file(handle: &Path) -> bool {
    let Ok(name) = std::fs::read_link(handle) else {
        return false;
    };
    // A fake process table points its handles at the real descriptors.
    #[cfg(test)]
    let name = if name.starts_with("/proc/") {
        std::fs::read_link(&name).unwrap_or(name)
    } else {
        name
    };
    let Ok(facts) = std::fs::metadata(handle) else {
        return false;
    };
    name.to_str()
        .is_some_and(|name| name.starts_with("/memfd:"))
        && facts.nlink() == 0
        && memory_file_device() == Some(facts.dev())
}

/// Whether a running EmuWiz is shown to be unable to touch anything of this
/// process. Which proof applies is the kernel's answer: a process that sees
/// the same file tree must have a separate profile; one in another mount
/// namespace (a sandboxed instance) must be unable to write here.
pub(super) fn separate(root: &Path, pid: u32) -> Result<(), Blocked> {
    let ours = std::env::vars_os().collect();
    // The existing fake process table also supplies this process's environment,
    // so gate tests never share or mutate the test runner's profile roots.
    #[cfg(test)]
    let ours = if super::process_root_overridden() {
        environment(&root.join(std::process::id().to_string()).join("environ"))
            .ok_or(Conflict("this process's own environment could not be read"))?
    } else {
        ours
    };
    let unread = Unsettled("its mount namespace could not be read");
    let namespace =
        std::fs::read_link(root.join(pid.to_string()).join("ns/mnt")).map_err(|_| unread)?;
    if namespace == std::fs::read_link("/proc/self/ns/mnt").map_err(|_| unread)? {
        examine(root, pid, &ours, || {}, root_context)
    } else {
        super::confinement::verified_confined(root, pid, &ours)
    }
}

#[cfg(test)]
pub(super) mod tests;
