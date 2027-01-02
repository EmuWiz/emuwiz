//! Leftover session folders (owner follow-up F-scratch-sweep).
//!
//! **Tier A, for the reviewer.** A session folder stays behind when the
//! finder ends without its close step (a crash, a power cut, a kill). This
//! module lists such folders and removes one, only when the user names it.
//!
//! [`list_leftovers`] is read-only. A folder is offered for removal only
//! when every check holds:
//! - its name is `session-<16 hex>` in the scratch parent (which passes the
//!   same checks as at creation: real path, ours, not writable by others);
//! - it is a real directory (not a link), owned by this user;
//! - its marker is a regular file (not a link) holding a 32-hex token;
//! - no running session holds its lock (see [`super::scratch_cleanup`]);
//! - no process of this user has it as working folder or root, has a file
//!   open or mapped in it, or names it in its environment (a session started
//!   by an older build holds no lock; a RetroArch left running after the
//!   finder was killed has its HOME there); /proc unreadable keeps it, and so
//!   does any live process of this user that cannot be checked: keeping a
//!   folder nobody needs is better than removing one in use. Run with the
//!   read-only rights to look at every process, the same check can decide;
//! - nothing in it was modified in the last [`LEFTOVER_MIN_AGE`];
//! - nothing is mounted inside and every folder is on its device.
//!
//! [`remove_leftover`] needs the folder's name *and* the token the listing
//! showed, so only the folder the user saw is removed. It repeats every
//! check, keeps the lock for the whole removal, and then deletes through
//! [`ScratchFolder::discard`], which checks identity, marker and mounts
//! once more. Any failed check keeps everything and says why.

use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::scratch_cleanup::{
    Counts, Discard, MARKER, SESSION_PREFIX, ScratchFolder, check_parent, open_dir, survey_tree,
    try_lock,
};

/// A folder changed more recently than this is never offered.
pub const LEFTOVER_MIN_AGE: Duration = Duration::from_secs(10 * 60);
/// Most `session-*` entries of the scratch parent looked at.
const PARENT_ENTRY_LIMIT: usize = 4096;

/// The note a session leaves in its folder while it holds saves the player
/// asked to keep that have not been kept or offered for recovery yet. A
/// folder with it is never removed: the saves are offered first.
pub const UNKEPT_PROGRESS: &str = "keep-progress.json";

/// A leftover session folder that may be removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    pub name: String,
    pub folder: PathBuf,
    /// The marker's token: [`remove_leftover`] needs it back.
    pub token: String,
    pub counts: Counts,
    /// Since the newest change inside.
    pub age: Duration,
}

/// What is known about a folder that is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// In use now: a session holds its lock, or a process is seen using it.
    Active,
    /// Not seen in use, but that it is unused is not established.
    NotEstablished,
    /// Not a session folder this user's Cheat Finder made.
    NotASession,
}

impl Status {
    pub fn words(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::NotEstablished => "not established",
            Self::NotASession => "not a session folder",
        }
    }
}

/// A folder that is kept, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kept {
    pub name: String,
    pub status: Status,
    pub reason: String,
    /// Size and time since the newest change, if they could be read.
    pub counts: Option<Counts>,
    pub age: Option<Duration>,
    /// Kept only because processes could not be checked (see
    /// [`list_leftovers`]): a run that may check them can decide.
    pub uncheckable: bool,
}

/// Why a folder was not offered.
struct Refusal {
    status: Status,
    reason: String,
    uncheckable: bool,
}

impl From<String> for Refusal {
    fn from(reason: String) -> Self {
        Self {
            status: Status::NotEstablished,
            reason,
            uncheckable: false,
        }
    }
}

fn refusal(status: Status, reason: impl Into<String>) -> Refusal {
    Refusal {
        status,
        reason: reason.into(),
        uncheckable: false,
    }
}

/// What [`list_leftovers`] found. Nothing is changed by finding it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    pub leftovers: Vec<Leftover>,
    pub kept: Vec<Kept>,
}

fn is_session_name(name: &str) -> bool {
    name.strip_prefix(SESSION_PREFIX).is_some_and(|hex| {
        hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn is_token(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A leftover folder that is still here after a sweep, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StillHere {
    pub name: String,
    pub path: PathBuf,
    pub reason: String,
    /// Kept only because some process could not be checked.
    pub uncheckable: bool,
    /// A running session (or a process seen using it) holds it: it is not
    /// something to remove.
    pub active: bool,
}

/// What a sweep did: how many folders are really gone, and which are still
/// here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sweep {
    pub cleared: usize,
    pub still_here: Vec<StillHere>,
}

/// Looks at the leftover folders `wanted` picks and, with `remove`, removes
/// those that pass every check of this module (never relaxed). Only a folder
/// that is really gone (`Discard::Removed`) counts as cleared; every other
/// wanted folder is reported with its reason. Without `remove`, only the
/// folders that would be kept are reported (the others are cleared at the
/// next start).
pub fn sweep(parent: &Path, wanted: &dyn Fn(&Path) -> bool, remove: bool) -> Result<Sweep, String> {
    sweep_among(parent, &every_process, wanted, remove)
}

fn sweep_among(
    parent: &Path,
    among: Among,
    wanted: &dyn Fn(&Path) -> bool,
    remove: bool,
) -> Result<Sweep, String> {
    let listing = list_among(parent, among)?;
    let mut out = Sweep::default();
    for found in &listing.leftovers {
        if !wanted(&found.folder) || !remove {
            continue;
        }
        match remove_among(parent, &found.name, &found.token, among) {
            Ok(Discard::Removed { .. }) => out.cleared += 1,
            Ok(Discard::Kept { reason, .. } | Discard::PartlyRemoved { reason, .. }) => {
                out.still_here.push(StillHere {
                    name: found.name.clone(),
                    path: found.folder.clone(),
                    reason,
                    uncheckable: false,
                    active: false,
                });
            }
            Err(reason) => out.still_here.push(StillHere {
                name: found.name.clone(),
                path: found.folder.clone(),
                reason,
                uncheckable: false,
                active: false,
            }),
        }
    }
    for kept in &listing.kept {
        let path = parent.join(&kept.name);
        if wanted(&path) {
            out.still_here.push(StillHere {
                name: kept.name.clone(),
                path,
                reason: kept.reason.clone(),
                uncheckable: kept.uncheckable,
                active: kept.status == Status::Active,
            });
        }
    }
    Ok(out)
}

/// Lists the session folders under `parent`. A missing parent lists
/// nothing.
pub fn list_leftovers(parent: &Path) -> Result<Listing, String> {
    list_among(parent, &every_process)
}

fn list_among(parent: &Path, among: Among) -> Result<Listing, String> {
    let mut listing = Listing::default();
    match fs::symlink_metadata(parent) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(listing),
        _ => check_parent(parent)?,
    }
    let mut names: Vec<String> = Vec::new();
    for entry in fs::read_dir(parent).map_err(|e| format!("{}: {e}", parent.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", parent.display()))?;
        if names.len() >= PARENT_ENTRY_LIMIT {
            return Err(format!(
                "{} holds more than {PARENT_ENTRY_LIMIT} session folders",
                parent.display()
            ));
        }
        if let Some(name) = entry.file_name().to_str()
            && name.starts_with(SESSION_PREFIX)
        {
            names.push(name.to_string());
        }
    }
    names.sort();
    for name in names {
        match examine(parent, &name, among) {
            // The lock is released when `held` is dropped here.
            Ok((leftover, _held)) => listing.leftovers.push(leftover),
            Err(r) => {
                let (counts, age) = match size_and_age(&parent.join(&name)) {
                    Some((counts, age)) if r.status != Status::NotASession => {
                        (Some(counts), Some(age))
                    }
                    _ => (None, None),
                };
                listing.kept.push(Kept {
                    name,
                    status: r.status,
                    reason: r.reason,
                    counts,
                    age,
                    uncheckable: r.uncheckable,
                });
            }
        }
    }
    Ok(listing)
}

/// Removes the leftover `name` under `parent` if it still passes every
/// check and still holds `token` (as listed). `Err`: nothing was removed.
pub fn remove_leftover(parent: &Path, name: &str, token: &str) -> Result<Discard, String> {
    remove_among(parent, name, token, &every_process)
}

fn remove_among(parent: &Path, name: &str, token: &str, among: Among) -> Result<Discard, String> {
    check_parent(parent)?;
    if !is_token(token) {
        return Err("the token must be the 32 hex characters the listing showed".into());
    }
    let (leftover, held) = examine(parent, name, among).map_err(|r| r.reason)?;
    if leftover.token != token {
        return Err(format!(
            "{name} no longer holds the listed token; list the leftovers again"
        ));
    }
    if fs::symlink_metadata(leftover.folder.join(UNKEPT_PROGRESS)).is_ok() {
        return Err(format!(
            "{name} holds saves from a session that was keeping its progress, and they have not \
             been offered to you yet, so it was not removed. Open the Save Manager in EmuWiz \
             (Keep Progress), or run emuwiz-cli cheat-finder leftovers, and they are put with \
             the saves waiting for your decision; then it can be removed."
        ));
    }
    let meta = held.metadata().map_err(|e| format!("{name}: {e}"))?;
    log::info!(
        "cheat finder: removing leftover session folder {} on request ({} files, {} bytes)",
        leftover.folder.display(),
        leftover.counts.files,
        leftover.counts.bytes
    );
    // `held` keeps the lock until the folder is gone or kept.
    Ok(ScratchFolder::adopt(
        leftover.folder,
        held,
        leftover.token,
        meta.dev(),
        meta.ino(),
    )
    .discard())
}

/// Every check of the module doc. On success returns the folder's open,
/// locked descriptor: the lock lasts as long as it.
fn examine(parent: &Path, name: &str, among: Among) -> Result<(Leftover, File), Refusal> {
    if !is_session_name(name) {
        return Err(refusal(Status::NotASession, "not a session folder name"));
    }
    let folder = parent.join(name);
    let before = fs::symlink_metadata(&folder).map_err(|e| e.to_string())?;
    if !before.file_type().is_dir() {
        return Err(refusal(
            Status::NotASession,
            "not a real folder (a link or a file)",
        ));
    }
    // SAFETY: geteuid has no preconditions.
    if before.uid() != unsafe { libc::geteuid() } {
        return Err(refusal(Status::NotASession, "not owned by this user"));
    }
    let held = open_dir(&folder)?;
    let meta = held.metadata().map_err(|e| e.to_string())?;
    if meta.dev() != before.dev() || meta.ino() != before.ino() {
        return Err("the folder changed while it was checked".to_string().into());
    }
    // Up to three tries 100 ms apart: a process forked at this moment holds
    // a copy of a lock-holding descriptor until it execs. A running session
    // holds its lock for its whole life and is refused every time.
    let mut locked = try_lock(&held)?;
    for _ in 0..2 {
        if locked {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        locked = try_lock(&held)?;
    }
    if !locked {
        return Err(refusal(
            Status::Active,
            "in use: a running Cheat Finder session holds it",
        ));
    }
    let token = read_marker(&folder).map_err(|e| refusal(Status::NotASession, e))?;
    match still_used_by(&folder, among)? {
        InUse::No => {}
        InUse::By(pid) => {
            return Err(refusal(
                Status::Active,
                format!("in use: process {pid} uses a file or folder in it"),
            ));
        }
        InUse::CannotTell(who) => {
            const SHOWN: usize = 8;
            let mut list: Vec<String> = who
                .iter()
                .take(SHOWN)
                .map(|(pid, name)| format!("{pid} ({name})"))
                .collect();
            if who.len() > SHOWN {
                list.push(format!("and {} more", who.len() - SHOWN));
            }
            return Err(Refusal {
                status: Status::NotEstablished,
                reason: format!(
                    "process {} cannot be checked and may be using it",
                    list.join(", ")
                ),
                uncheckable: true,
            });
        }
    }
    let (counts, newest) = survey_tree(&folder, meta.dev())?;
    let age = since(newest.max(meta.mtime()))?;
    if age < LEFTOVER_MIN_AGE {
        return Err(format!(
            "changed {} s ago; it may still be in use (try again later)",
            age.as_secs()
        )
        .into());
    }
    Ok((
        Leftover {
            name: name.to_string(),
            folder,
            token,
            counts,
            age,
        },
        held,
    ))
}

fn since(seconds: i64) -> Result<Duration, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs() as i64;
    Ok(Duration::from_secs(
        now.saturating_sub(seconds).max(0) as u64
    ))
}

/// For showing only; decides nothing.
fn size_and_age(folder: &Path) -> Option<(Counts, Duration)> {
    let meta = fs::symlink_metadata(folder).ok()?;
    if !meta.file_type().is_dir() {
        return None;
    }
    let (counts, newest) = survey_tree(folder, meta.dev()).ok()?;
    Some((counts, since(newest.max(meta.mtime())).ok()?))
}

/// The marker's token: a regular file (not a link) of 32 hex and a newline.
fn read_marker(folder: &Path) -> Result<String, String> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(folder.join(MARKER))
        .map_err(|e| format!("no Cheat Finder marker: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("marker: {e}"))?;
    if !meta.file_type().is_file() || meta.len() > 64 {
        return Err("the marker is not a Cheat Finder marker".into());
    }
    let mut text = String::new();
    file.take(64)
        .read_to_string(&mut text)
        .map_err(|e| format!("marker: {e}"))?;
    let token = text.strip_suffix('\n').unwrap_or(&text);
    if !is_token(token) {
        return Err("the marker is not a Cheat Finder marker".into());
    }
    Ok(token.to_string())
}

/// What the running processes say about a session folder.
enum InUse {
    No,
    By(u32),
    /// Live processes of this user could not be fully looked at. That they
    /// are not seen using the folder proves nothing, so it is kept.
    CannotTell(Vec<(u32, String)>),
}

/// Which processes are looked at: all of them, except in tests (where the
/// computer's own processes must not decide the result).
type Among<'a> = &'a dyn Fn(u32) -> bool;

fn every_process(_: u32) -> bool {
    true
}

/// Whether a process of this user may use `folder`: its working folder,
/// root, executable, an open file or a mapped file is inside it, or its
/// environment names a path inside it (a session's RetroArch has its HOME
/// and config there, even with nothing open, e.g. after the finder itself
/// was killed). Read from /proc; `Err` when /proc cannot be listed, so the
/// folder is kept. This process is left out: it holds the folder open to
/// lock it, and a session of its own would hold the lock.
///
/// Fail closed: a live process of this user that Linux does not let us look
/// at (ssh-agent, sshd and others forbid it) is [`InUse::CannotTell`]. When
/// it started is not used: an older process can open a newer folder.
/// Processes of other users that cannot be read are not ours to judge.
///
/// A process in another mount namespace (a container, a sandbox) is checked
/// by every path at which its own mounts show the folder; one whose mounts
/// do not show it cannot use it. Known limit: a folder reached through
/// another file system layered over this one (overlay, FUSE).
fn used_by(folder: &Path, among: Among) -> Result<InUse, String> {
    let cannot = |e: std::io::Error| format!("cannot check running processes (/proc: {e})");
    let me = std::process::id();
    let our_mounts = fs::read_link("/proc/self/ns/mnt").map_err(cannot)?;
    let place = Place::of(folder).map_err(cannot)?;
    let mut unclear = Vec::new();
    for entry in fs::read_dir("/proc").map_err(cannot)? {
        let entry = entry.map_err(cannot)?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid == me || !among(pid) {
            continue;
        }
        let base = entry.path();
        let who = match who(&base) {
            Ok(Some(who)) => who,
            Ok(None) => continue,
            Err(_) => {
                unclear.push((pid, "?".to_string()));
                continue;
            }
        };
        match uses(&base, folder, &place, &our_mounts) {
            Ok(true) => return Ok(InUse::By(pid)),
            Ok(false) => {}
            Err(_) if !who.ours => {}
            // It may just have ended; only then is it no user of the folder.
            Err(_) => {
                if !matches!(self::who(&base), Ok(None)) {
                    unclear.push((pid, who.name));
                }
            }
        }
    }
    Ok(if unclear.is_empty() {
        InUse::No
    } else {
        InUse::CannotTell(unclear)
    })
}

/// Where a folder is on its file system, to find it in another process's
/// mounts.
struct Place {
    device: String,
    on_device: PathBuf,
}

struct Mount {
    device: String,
    root: PathBuf,
    point: PathBuf,
}

fn mounts(base: &Path) -> std::io::Result<Vec<Mount>> {
    let bad = || std::io::Error::other("unreadable mountinfo line");
    read_whole(&base.join("mountinfo"), 16 << 20)?
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| {
            let field: Vec<&[u8]> = line.split(|b| *b == b' ').collect();
            let path = |i: usize| {
                field
                    .get(i)
                    .and_then(|f| crate::mountinfo_path_for_diagnostics(f))
                    .ok_or_else(bad)
            };
            Ok(Mount {
                device: field
                    .get(2)
                    .map(|f| String::from_utf8_lossy(f).into_owned())
                    .ok_or_else(bad)?,
                root: path(3)?,
                point: path(4)?,
            })
        })
        .collect()
}

impl Place {
    fn of(folder: &Path) -> std::io::Result<Self> {
        let mut best: Option<Mount> = None;
        for m in mounts(Path::new("/proc/self"))? {
            // Of mounts at one point the last one listed is on top.
            if folder.starts_with(&m.point)
                && best
                    .as_ref()
                    .is_none_or(|b| m.point.components().count() >= b.point.components().count())
            {
                best = Some(m);
            }
        }
        let m = best.ok_or_else(|| std::io::Error::other("the folder's mount was not found"))?;
        let dev = fs::symlink_metadata(folder)?.dev();
        if m.device != format!("{}:{}", libc::major(dev), libc::minor(dev)) {
            return Err(std::io::Error::other("the folder's mount is not certain"));
        }
        let rest = folder.strip_prefix(&m.point).unwrap_or(folder);
        Ok(Self {
            device: m.device,
            on_device: m.root.join(rest),
        })
    }

    /// Every path at which `mounts` show the folder or something in it.
    fn seen_at(&self, mounts: &[Mount]) -> Vec<PathBuf> {
        mounts
            .iter()
            .filter(|m| m.device == self.device)
            .filter_map(|m| match self.on_device.strip_prefix(&m.root) {
                Ok(rest) => Some(m.point.join(rest)),
                Err(_) if m.root.starts_with(&self.on_device) => Some(m.point.clone()),
                Err(_) => None,
            })
            .collect()
    }
}

struct Who {
    ours: bool,
    name: String,
}

/// Who a process is, or `None` if it has ended (gone, or a zombie with no
/// thread left). `Err`: cannot tell.
fn who(base: &Path) -> std::io::Result<Option<Who>> {
    let text = match fs::read(base.join("status")) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(e) if gone(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let field = |name: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
            .map(str::trim)
            .ok_or_else(|| std::io::Error::other(format!("no {name} in status")))
    };
    let ended = field("State")?.starts_with(['Z', 'X']);
    if ended && matches!(field("Threads")?, "0" | "1") {
        return Ok(None);
    }
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() }.to_string();
    Ok(Some(Who {
        ours: field("Uid")?.split_whitespace().any(|id| id == me),
        name: field("Name")?.chars().filter(|c| !c.is_control()).collect(),
    }))
}

fn gone(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH)
}

/// Whether the process uses `folder`. `Err`: not everything could be looked
/// at, and what could be does not use it.
fn uses(base: &Path, folder: &Path, place: &Place, our_mounts: &Path) -> std::io::Result<bool> {
    use std::os::unix::ffi::OsStrExt;
    let mut problem = None;
    let mut paths = vec![folder.to_path_buf()];
    match fs::read_link(base.join("ns/mnt")) {
        Ok(theirs) if theirs == our_mounts => {}
        Ok(_) => match mounts(base) {
            Ok(list) => {
                paths.extend(place.seen_at(&list));
                // Its mounts are listed below its root, open files are not.
                if !fs::read_link(base.join("root")).is_ok_and(|r| r == Path::new("/")) {
                    problem = Some(std::io::Error::other("its root is not its mounts' root"));
                }
            }
            Err(e) => problem = Some(e),
        },
        Err(e) => problem = Some(e),
    }
    let inside = |p: &Path| paths.iter().any(|f| p.starts_with(f));
    for link in ["cwd", "root", "exe"] {
        match fs::read_link(base.join(link)) {
            Ok(p) if inside(&p) => return Ok(true),
            Ok(_) => {}
            Err(e) => problem = Some(e),
        }
    }
    match fs::read_dir(base.join("fd")) {
        Ok(fds) => {
            for fd in fds {
                match fd.and_then(|fd| fs::read_link(fd.path())) {
                    Ok(p) if inside(&p) => return Ok(true),
                    Ok(_) => {}
                    // Closed since the list was read.
                    Err(e) if gone(&e) => {}
                    Err(e) => problem = Some(e),
                }
            }
        }
        Err(e) => problem = Some(e),
    }
    // Mapped files and the environment: any mention of the folder's path
    // (a prefix match is enough to keep it; it can only over-keep).
    for file in ["maps", "environ"] {
        let read = if file == "environ" {
            environment(base)
        } else {
            read_whole(&base.join(file), 16 << 20)
        };
        match read {
            Ok(bytes) => {
                if paths.iter().any(|f| {
                    let needle = f.as_os_str().as_bytes();
                    bytes.windows(needle.len()).any(|w| w == needle)
                }) {
                    return Ok(true);
                }
            }
            Err(e) => problem = Some(e),
        }
    }
    match problem {
        Some(e) => Err(e),
        None => Ok(false),
    }
}

/// A process's environment. While a program is being started Linux reads it
/// as empty, with its end still at address 0; that is an error here (look
/// again), because it may name the folder a moment later. An environment
/// that really is empty has an end.
fn environment(base: &Path) -> std::io::Result<Vec<u8>> {
    let read = || read_whole(&base.join("environ"), 16 << 20);
    let bytes = read()?;
    if !bytes.is_empty() {
        return Ok(bytes);
    }
    let stat = read_whole(&base.join("stat"), 1 << 16)?;
    // The fields after the name in brackets start at the third; the end of
    // the environment is the 51st (proc(5)).
    let end = String::from_utf8_lossy(&stat)
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(51 - 3).map(str::to_owned));
    match end.as_deref() {
        None | Some("0") => Err(std::io::Error::other("the program is only just starting")),
        // It may have been filled in since the first read.
        Some(_) => read(),
    }
}

/// [`used_by`], looked at up to three times 100 ms apart: a process must
/// still use the folder, or still not be possible to look at, at the last
/// look. A process just forked by this one briefly holds copies of our own
/// open descriptors (the folder lock, a marker being read) until it execs;
/// it is not a user of the folder. A real user (RetroArch, a shell in it) is
/// seen every time. `Err` (cannot look) keeps the folder.
fn still_used_by(folder: &Path, among: Among) -> Result<InUse, String> {
    let mut seen = InUse::No;
    for look in 0..3 {
        if look > 0 {
            std::thread::sleep(Duration::from_millis(100));
        }
        seen = used_by(folder, among)?;
        if matches!(seen, InUse::No) {
            break;
        }
    }
    Ok(seen)
}

/// The whole file; an error when it is longer than `limit`.
fn read_whole(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::other("too long to read whole"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests;
