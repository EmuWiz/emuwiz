use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    os::fd::AsRawFd,
    os::unix::ffi::OsStringExt,
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32},
    },
    time::Duration,
};
#[derive(Clone, Debug)]
struct Pending {
    path: PathBuf,
    stamp: Stamp,
    bytes: Option<Vec<u8>>,
}
#[derive(Default)]
struct ReadEvidence {
    full: Option<Vec<u8>>,
    probes: Vec<(usize, Vec<u8>)>,
}
/// A save with no origin record for this game was opened for reading.
/// Capture decides whether that is a save made before tracking or one
/// recorded for something else (see `capture`).
pub(super) const UNRECORDED_OPEN: &str =
    "A save with no tracking record for this game was opened for reading";
#[derive(Default)]
pub(super) struct Transcript {
    initialized: bool,
    mapped: bool,
    configured: bool,
    loads: usize,
    loaded: bool,
    active: bool,
    ended: bool,
    pub reason: Option<String>,
    open: BTreeMap<(u32, u64), Pending>,
    read_paths: BTreeSet<PathBuf>,
    /// Saves opened for reading that no origin of this game names. Noted,
    /// never evidence; observation continues so a later problem still shows.
    unrecorded: BTreeSet<PathBuf>,
    read_verified: BTreeSet<PathBuf>,
    reads: BTreeMap<PathBuf, ReadEvidence>,
    read_bytes: usize,
    pub artifacts: BTreeMap<PathBuf, Object>,
}
impl Transcript {
    /// Saves read that no origin of this game names.
    pub(super) fn unrecorded(&self) -> &BTreeSet<PathBuf> {
        &self.unrecorded
    }
    /// Everything about the session was observed and proved, except that it
    /// read saves no origin of this game names (Codex on #728: only then can
    /// the session be "made before tracking"; any other problem is a failure).
    pub(super) fn complete_but_unrecorded(&self) -> bool {
        self.lifecycle_complete()
            && self
                .read_paths
                .iter()
                .all(|p| self.read_verified.contains(p) || self.unrecorded.contains(p))
            && self.reason.is_none()
    }
    fn lifecycle_complete(&self) -> bool {
        self.initialized
            && self.mapped
            && self.configured
            && self.loads == 1
            && self.loaded
            && self.ended
            && !self.active
            && self.open.is_empty()
    }
    fn refuse(&mut self, why: impl Into<String>) {
        if self.reason.is_none() {
            self.reason = Some(why.into());
        }
    }
    pub fn complete(&self) -> bool {
        self.lifecycle_complete()
            && self.unrecorded.is_empty()
            && self.read_paths.is_subset(&self.read_verified)
            && self.reason.is_none()
    }
    fn file(
        &mut self,
        kind: u32,
        payload: &[u8],
        ctx: &Context,
        eligible: &BTreeMap<PathBuf, SramOrigin>,
    ) -> Result<(), String> {
        let mut r = Wire(payload);
        let fd = r.u32()?;
        let flags = r.u32()?;
        let token = r.u64()?;
        let stamp = r.stamp()?;
        let n = r.u32()? as usize;
        if fd < 3 || n > 4095 {
            return Err("Invalid observer descriptor/path".into());
        }
        let path = PathBuf::from(std::ffi::OsString::from_vec(r.bytes(n)?.to_vec()));
        let n = r.u32()? as usize;
        if n > MAX_RAM {
            return Err("Observer SRAM limit exceeded".into());
        }
        let bytes = r.bytes(n)?.to_vec();
        if !r.0.is_empty() {
            return Err("Trailing observer data".into());
        }
        if !path.starts_with(&ctx.scope.saves) || !path.is_absolute() {
            return Err("SRAM accessed outside the selected save scope".into());
        }
        let key = (fd, token);
        match kind {
            4 => {
                if self.open.keys().any(|(other, _)| *other == fd) {
                    return Err("Ambiguous descriptor reuse".into());
                }
                if flags & 1 != 0 {
                    self.read_paths.insert(path.clone());
                    match eligible.get(&path) {
                        None => {
                            self.unrecorded.insert(path.clone());
                        }
                        Some(e) if e.artifact.stamp != stamp => {
                            return Err(
                                "A recorded SRAM artifact was opened for reading after it changed"
                                    .into(),
                            );
                        }
                        Some(_) => {}
                    }
                }
                self.open.insert(
                    key,
                    Pending {
                        path,
                        stamp,
                        bytes: None,
                    },
                );
            }
            5 => {
                let p = self
                    .open
                    .get(&key)
                    .ok_or("Read without an observed descriptor open")?;
                if p.path != path || !p.stamp.object(&stamp) {
                    return Err("Read descriptor identity changed".into());
                }
                if self.unrecorded.contains(&path) {
                    // Never evidence: the session cannot record provenance.
                    return Ok(());
                }
                let e = eligible
                    .get(&path)
                    .ok_or("Unattested historical SRAM read")?;
                if e.artifact.stamp != stamp {
                    return Err("Historical SRAM changed while being read".into());
                }
                let offset = flags
                    .checked_sub(1)
                    .ok_or("Historical SRAM read offset unavailable")?
                    as usize;
                let end = offset
                    .checked_add(bytes.len())
                    .filter(|end| *end <= stamp.size as usize && *end <= MAX_RAM)
                    .ok_or("Historical SRAM read range exceeds sealed evidence")?;
                if bytes.is_empty() {
                    return Ok(());
                }
                self.read_bytes = self
                    .read_bytes
                    .checked_add(bytes.len())
                    .filter(|n| *n <= 4 * MAX_RAM)
                    .ok_or("Historical SRAM read evidence limit exceeded")?;
                let input = self.reads.entry(path.clone()).or_default();
                if offset == 0 && bytes.len() as u64 == stamp.size {
                    if sha(&bytes) != e.artifact.sha256
                        || input.probes.iter().any(|(offset, probe)| {
                            bytes[*offset..*offset + probe.len()] != probe[..]
                        })
                    {
                        return Err("Historical SRAM read did not match its sealed evidence or prior probes".into());
                    }
                    input.full = Some(bytes);
                    input.probes.clear();
                    self.read_verified.insert(path);
                } else if let Some(full) = &input.full {
                    if full[offset..end] != bytes[..] {
                        return Err(
                            "Historical SRAM probe disagrees with verified full read".into()
                        );
                    }
                } else {
                    input.probes.push((offset, bytes));
                }
            }
            8 => {
                if !self.active || self.loads != 1 {
                    return Err("SRAM write without one verified loaded cartridge".into());
                }
                let p = self
                    .open
                    .get_mut(&key)
                    .ok_or("Write without an observed descriptor open")?;
                if p.path != path || !p.stamp.object(&stamp) {
                    return Err("Write descriptor identity changed".into());
                }
                self.artifacts.remove(&path);
                p.bytes = if flags == 2 && !bytes.is_empty() {
                    Some(bytes)
                } else {
                    None
                };
            }
            10 => {
                let p = self
                    .open
                    .remove(&key)
                    .ok_or("Close without an observed descriptor lifetime")?;
                if p.path != path || !p.stamp.object(&stamp) {
                    return Err("Close descriptor identity changed".into());
                }
                if let Some(bytes) = p.bytes {
                    if stamp.links != 1
                        || stamp.size != bytes.len() as u64
                        || stamp.mode & libc::S_IFMT != libc::S_IFREG
                    {
                        return Err("Ambiguous SRAM artifact at close".into());
                    }
                    // A save no record names, read and then written again
                    // (RetroArch writes the save back when it closes): what
                    // was written is kept as observed, for the person to
                    // confirm. It is never an origin: the session stays
                    // incomplete because of the unrecorded read.
                    if self.read_paths.contains(&path)
                        && !self.read_verified.contains(&path)
                        && !self.unrecorded.contains(&path)
                    {
                        return Err("Unattested or changed historical SRAM was opened/read".into());
                    }
                    self.artifacts.insert(
                        path.clone(),
                        Object {
                            path,
                            stamp,
                            sha256: sha(&bytes),
                        },
                    );
                }
            }
            _ => return Err("Unknown file event".into()),
        }
        Ok(())
    }
}
struct Wire<'a>(&'a [u8]);
impl<'a> Wire<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        if n > self.0.len() {
            return Err("Truncated observer event".into());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }
    fn stamp(&mut self) -> Result<Stamp, String> {
        let mut v = [0; 10];
        for n in &mut v {
            *n = self.u64()?;
        }
        Ok(Stamp {
            device: v[0],
            inode: v[1],
            size: v[2],
            modified: v[3] as i64,
            modified_ns: v[4] as i64,
            changed: v[5] as i64,
            changed_ns: v[6] as i64,
            links: v[7],
            mode: v[8] as u32,
            uid: v[9] as u32,
        })
    }
}
/// How the process that sends observer messages relates to the process
/// EmuWiz started. Who sent a message is what the kernel says, never what the
/// message says about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Launcher {
    /// RetroArch itself was started (native): every message must come from
    /// exactly that process.
    Direct,
    /// A sandbox launcher was started (`flatpak run`), which starts RetroArch
    /// as a descendant in its own process namespace: messages must come from
    /// a descendant of the started process, and from the first such process
    /// for the whole session.
    Sandboxed,
}
/// Refused: a message the kernel says came from another process than the
/// launched RetroArch, whatever the message claims.
pub(super) const FOREIGN_SENDER: &str =
    "Unexpected observer process: a message did not come from the launched RetroArch";
/// Refused: a later message came from another process than the earlier ones.
pub(super) const CHANGED_SENDER: &str =
    "Unexpected observer process: the sending process changed during the session";
/// A connected socket pair for one observed launch. The first end (EmuWiz's)
/// is told by the kernel which process sent each message (`SO_PASSCRED`),
/// translated into EmuWiz's own process namespace; the second end is what
/// the launched process inherits. Set before the process starts, so no
/// message can arrive without its sender.
pub(super) fn observer_pair() -> std::io::Result<(UnixStream, UnixStream)> {
    let (parent, child) = UnixStream::pair()?;
    let on: libc::c_int = 1;
    // SAFETY: a valid socket descriptor and a correctly sized option value.
    if unsafe {
        libc::setsockopt(
            parent.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PASSCRED,
            (&on as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    } < 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok((parent, child))
}
/// Whether `pid` is a descendant of `ancestor`, following parents through
/// `/proc` for at most a few generations (a sandbox launcher starts its
/// program two or three levels down).
pub(super) fn descends_from(pid: u32, ancestor: u32) -> bool {
    let mut current = pid;
    for _ in 0..16 {
        let Ok(stat) = fs::read_to_string(format!("/proc/{current}/stat")) else {
            return false;
        };
        // The name in parentheses may hold anything; the parent is the second
        // field after its closing parenthesis.
        let Some(parent) = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|p| p.parse::<u32>().ok())
        else {
            return false;
        };
        if parent == ancestor {
            return true;
        }
        if parent <= 1 {
            return false;
        }
        current = parent;
    }
    false
}
/// Accepts the kernel-reported sender of one message, or says why not.
/// `claimed` is the process id the message reports for itself, which only a
/// direct launch can check (a sandboxed process sees its own namespace).
pub(super) fn accept_sender(
    launcher: Launcher,
    pinned: &mut Option<u32>,
    kernel: u32,
    started: u32,
    claimed: u32,
) -> Result<(), String> {
    if let Some(first) = *pinned {
        if kernel != first {
            return Err(CHANGED_SENDER.into());
        }
    } else {
        let accepted = match launcher {
            Launcher::Direct => kernel == started,
            Launcher::Sandboxed => kernel != started && descends_from(kernel, started),
        };
        if !accepted {
            return Err(FOREIGN_SENDER.into());
        }
        *pinned = Some(kernel);
    }
    if launcher == Launcher::Direct && claimed != kernel {
        return Err(FOREIGN_SENDER.into());
    }
    Ok(())
}
pub(super) fn mapping_matches(maps: &str, address: u64, expected: &Stamp) -> bool {
    maps.lines().any(|line| {
        let p: Vec<_> = line.split_whitespace().collect();
        if p.len() < 5 || !p[1].contains('x') {
            return false;
        }
        let Some((a, b)) = p[0].split_once('-') else {
            return false;
        };
        let Some((major, minor)) = p[3].split_once(':') else {
            return false;
        };
        let (Ok(a), Ok(b), Ok(major), Ok(minor), Ok(ino)) = (
            u64::from_str_radix(a, 16),
            u64::from_str_radix(b, 16),
            u64::from_str_radix(major, 16),
            u64::from_str_radix(minor, 16),
            p[4].parse::<u64>(),
        ) else {
            return false;
        };
        address >= a
            && address < b
            && ino == expected.inode
            && major == libc::major(expected.device) as u64
            && minor == libc::minor(expected.device) as u64
    })
}
pub(super) fn read(
    mut stream: UnixStream,
    ctx: Context,
    // The settings file RetroArch was started with, as proved at launch: the
    // real settings, or Play with cheats' attested composed settings.
    config_stamp: &Stamp,
    eligible: BTreeMap<PathBuf, SramOrigin>,
    pid: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    launcher: Launcher,
) -> Transcript {
    let mut t = Transcript::default();
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
    let result = (|| -> Result<(), String> {
        let mut total = 0;
        let mut pinned = None;
        loop {
            let mut head = [0; 16];
            // Every part of one message must come from one process.
            let mut from = None;
            read_exact(&stream, &mut head, &stop, &mut from)?;
            let mut r = Wire(&head);
            let kind = r.u32()?;
            let n = r.u32()? as usize;
            let sender = r.u32()?;
            let reserved = r.u32()?;
            // The one game load may be as large as a file EmuWiz will hash
            // (S6: Game Boy Advance games reach 32 MiB); it is counted apart
            // from everything else the observer sends.
            let limit = if kind == 3 && t.loads == 0 {
                MAX_FILE as usize
            } else {
                total += n + 16;
                8 * 1024 * 1024
            };
            if n > limit || total > 32 * 1024 * 1024 || reserved != 0 {
                return Err("Observer bounds/protocol exceeded".into());
            }
            while pid.load(Ordering::Acquire) == 0 && !stop.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(1));
            }
            // The kernel's word for who sent it, in this process's own
            // process namespace; `sender` is only what the message claims.
            let kernel = from.ok_or("Observer message carried no sender")?;
            accept_sender(
                launcher,
                &mut pinned,
                kernel,
                pid.load(Ordering::Acquire),
                sender,
            )?;
            let sender = kernel;
            let mut bytes = vec![0; n];
            read_exact(&stream, &mut bytes, &stop, &mut from)?;
            if from != Some(kernel) {
                return Err(CHANGED_SENDER.into());
            }
            match kind {
                1 if !t.initialized && n == 0 => t.initialized = true,
                2 if t.initialized && !t.mapped && n == 8 => {
                    let address = u64::from_le_bytes(bytes.as_slice().try_into().unwrap());
                    let actual =
                        fs::metadata(format!("/proc/{sender}/exe")).map_err(|e| e.to_string())?;
                    let maps = fs::read_to_string(format!("/proc/{sender}/maps"))
                        .map_err(|e| e.to_string())?;
                    t.mapped = Stamp::from_metadata(&actual).object(&ctx.executable.stamp)
                        && mapping_matches(&maps, address, &ctx.core.stamp);
                    stream
                        .write_all(&[u8::from(t.mapped)])
                        .map_err(|e| e.to_string())?;
                    if !t.mapped {
                        return Err("Loaded executable/core mapping differs from retained preflight objects".into());
                    }
                }
                11 if t.initialized && n == 80 => {
                    let opened = Wire(&bytes).stamp()?;
                    // RetroArch starts with exactly the settings proved at
                    // launch. It may then rewrite that same file itself (a
                    // first run fills it in as it starts) and read it again
                    // as it closes: still the selected file, and what it
                    // then says is judged against the launch settings when
                    // the session ends. Another file in its place is not.
                    let selected = if t.configured {
                        opened.object(config_stamp)
                    } else {
                        opened == *config_stamp
                    };
                    if !selected {
                        return Err(
                            "Opened native configuration differs from selected scope".into()
                        );
                    }
                    t.configured = true;
                }
                3 if t.mapped => {
                    t.loads += 1;
                    let valid = t.loads == 1 && sha(&bytes) == ctx.cartridge.sha256;
                    stream
                        .write_all(&[u8::from(valid)])
                        .map_err(|e| e.to_string())?;
                    if !valid {
                        return Err("Additional or different cartridge load".into());
                    }
                }
                6 if n == 4 && t.loads == 1 && !t.loaded => {
                    if bytes != 1u32.to_le_bytes() {
                        return Err("Cartridge load failed".into());
                    }
                    t.loaded = true;
                    t.active = true;
                }
                7 if n == 0 && t.active => {
                    t.active = false;
                }
                4 | 5 | 8 | 10 => t.file(kind, &bytes, &ctx, &eligible)?,
                9 if n == 4 => {
                    let flags = u32::from_le_bytes(bytes.as_slice().try_into().unwrap());
                    if flags != 0 {
                        let why = if flags & 2 != 0 {
                            "The native session spawned child processes; origin capture was refused"
                        } else if flags & 1 != 0 {
                            "A save state or subsystem was loaded; SRAM origin capture was refused"
                        } else {
                            "Unsupported or ambiguous native I/O/memory lifecycle; no SRAM provenance"
                        };
                        return Err(why.into());
                    }
                    // A save no record names is not a failed read: the
                    // session is "made before tracking" (see
                    // `complete_but_unrecorded`), and says so later.
                    if t.read_paths
                        .iter()
                        .any(|p| !t.read_verified.contains(p) && !t.unrecorded.contains(p))
                    {
                        return Err("Historical SRAM lacked a complete verified read; probes alone establish no origin".into());
                    }
                    t.ended = true;
                    break;
                }
                _ => return Err("Unexpected observer lifecycle event".into()),
            }
        }
        // Complete but for saves no origin names: no origin comes of it
        // (`complete` stays false), and the session may be "made before
        // tracking"; every other gap is a refusal.
        if !t.complete() && !t.complete_but_unrecorded() {
            return Err("Incomplete observed cartridge lifecycle".into());
        }
        Ok(())
    })();
    if let Err(e) = result {
        t.refuse(e);
    }
    t
}
/// Fills `b` from the stream. Each piece read carries the kernel's record
/// of the process that sent it (`SO_PASSCRED` on this end); all of them must
/// name one process, which `from` holds (or receives, when `None`).
/// Descriptors passed along with the data are closed and refused.
fn read_exact(
    s: &UnixStream,
    mut b: &mut [u8],
    stop: &AtomicBool,
    from: &mut Option<u32>,
) -> Result<(), String> {
    while !b.is_empty() {
        if stop.load(Ordering::Acquire) {
            return Err("Interrupted observer stream".into());
        }
        // Room for the credentials and one small descriptor message, so
        // passed descriptors are seen (and closed) rather than truncated.
        let mut control = [0u64; 16];
        let mut part = libc::iovec {
            iov_base: b.as_mut_ptr().cast(),
            iov_len: b.len(),
        };
        // SAFETY: an all-zero msghdr is valid; every pointer set below
        // outlives the call.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        message.msg_iov = &mut part;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = std::mem::size_of_val(&control) as _;
        // SAFETY: a valid descriptor and a message whose buffers are live.
        let n = unsafe { libc::recvmsg(s.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if matches!(
                e.kind(),
                std::io::ErrorKind::TimedOut
                    | std::io::ErrorKind::WouldBlock
                    | std::io::ErrorKind::Interrupted
            ) {
                continue;
            }
            return Err(e.to_string());
        }
        if n == 0 {
            return Err("Incomplete observer stream".into());
        }
        let mut sender = None;
        let mut passed = false;
        // SAFETY: the control buffer was filled by recvmsg and is walked
        // only with the CMSG macros, within `msg_controllen`.
        unsafe {
            let mut header = libc::CMSG_FIRSTHDR(&message);
            while !header.is_null() {
                let h = &*header;
                let data = libc::CMSG_DATA(header);
                let length = h.cmsg_len as usize;
                if h.cmsg_level == libc::SOL_SOCKET
                    && h.cmsg_type == libc::SCM_CREDENTIALS
                    && length >= libc::CMSG_LEN(std::mem::size_of::<libc::ucred>() as u32) as usize
                {
                    let credentials: libc::ucred = std::ptr::read_unaligned(data.cast());
                    sender = u32::try_from(credentials.pid).ok().filter(|p| *p > 0);
                } else if h.cmsg_level == libc::SOL_SOCKET && h.cmsg_type == libc::SCM_RIGHTS {
                    passed = true;
                    let header_length = libc::CMSG_LEN(0) as usize;
                    let count =
                        length.saturating_sub(header_length) / std::mem::size_of::<libc::c_int>();
                    for i in 0..count {
                        let fd: libc::c_int =
                            std::ptr::read_unaligned(data.cast::<libc::c_int>().add(i));
                        libc::close(fd);
                    }
                }
                header = libc::CMSG_NXTHDR(&message, header);
            }
        }
        if passed || message.msg_flags & libc::MSG_CTRUNC != 0 {
            return Err("Observer stream passed unexpected descriptors".into());
        }
        let sender = sender.ok_or("Observer message carried no sender")?;
        match from {
            Some(earlier) if *earlier != sender => return Err(CHANGED_SENDER.into()),
            Some(_) => {}
            None => *from = Some(sender),
        }
        b = &mut b[n as usize..];
    }
    Ok(())
}

/// Owner 2026-12-03: opening a save no record names is told apart from
/// opening a recorded save that changed, and only the first, for a path no
/// record claims for any game, is "made before tracking".
#[cfg(test)]
pub(super) fn check_unrecorded_reads(ctx: &Context, origin: &SramOrigin) {
    use super::capture::made_before_tracking;
    use std::os::unix::ffi::OsStrExt;
    // Descriptor 4, the read flag, token 1; the kind is passed to `file`.
    fn event(origin: &SramOrigin) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(4u32.to_le_bytes());
        out.extend(1u32.to_le_bytes());
        out.extend(1u64.to_le_bytes());
        let s = &origin.artifact.stamp;
        for n in [
            s.device,
            s.inode,
            s.size,
            s.modified as u64,
            s.modified_ns as u64,
            s.changed as u64,
            s.changed_ns as u64,
            s.links,
            s.mode as u64,
            s.uid as u64,
        ] {
            out.extend(n.to_le_bytes());
        }
        let path = origin.artifact.path.as_os_str().as_bytes();
        out.extend((path.len() as u32).to_le_bytes());
        out.extend(path);
        out.extend(0u32.to_le_bytes());
        out
    }
    // A session whose whole lifecycle was observed.
    let observed = || Transcript {
        initialized: true,
        mapped: true,
        configured: true,
        loads: 1,
        loaded: true,
        ended: true,
        ..Transcript::default()
    };
    let mut other = origin.clone();
    other.artifact.path = origin.artifact.path.with_file_name("other-game.srm");
    let none = BTreeMap::new();
    let unclaimed = BTreeSet::new();
    let claimed = BTreeSet::from([other.artifact.path.clone()]);
    // Only an unrecorded read (opened, read, closed): made before tracking,
    // unless any record, for any game, names the path. Never complete.
    let mut t = observed();
    t.file(4, &event(&other), ctx, &none).unwrap();
    t.file(10, &event(&other), ctx, &none).unwrap();
    assert!(!t.complete());
    assert!(t.reason.is_none());
    assert!(made_before_tracking(&t, &unclaimed));
    assert!(!made_before_tracking(&t, &claimed));
    // Real RetroArch (C2 acceptance 2026-12-04): the save no record names is
    // read at the start and written back at the end. Still made before
    // tracking, never complete, and what was written is kept as observed.
    let mut t = observed();
    t.file(4, &event(&other), ctx, &none).unwrap();
    t.file(10, &event(&other), ctx, &none).unwrap();
    let written = b"what the game wrote";
    let mut after = other.clone();
    after.artifact.stamp.size = written.len() as u64;
    after.artifact.stamp.links = 1;
    after.artifact.stamp.mode = libc::S_IFREG | 0o600;
    let with = |flags: u32, bytes: &[u8]| {
        let mut out = event(&after);
        out[4..8].copy_from_slice(&flags.to_le_bytes());
        let end = out.len() - 4;
        out.truncate(end);
        out.extend((bytes.len() as u32).to_le_bytes());
        out.extend(bytes);
        out
    };
    t.active = true;
    t.file(4, &with(0, b""), ctx, &none).unwrap();
    t.file(8, &with(2, written), ctx, &none).unwrap();
    t.file(10, &with(0, b""), ctx, &none).unwrap();
    t.active = false;
    assert!(t.reason.is_none() && !t.complete());
    assert!(made_before_tracking(&t, &unclaimed));
    assert_eq!(
        t.artifacts.get(&other.artifact.path).map(|o| &o.sha256),
        Some(&sha(written))
    );
    // Codex on #728: a later problem in the same session is still seen. An
    // unrecorded read, then a recorded save opened after it changed: Failed.
    let mut stale = origin.clone();
    stale.artifact.stamp.size += 1;
    let recorded = BTreeMap::from([(origin.artifact.path.clone(), stale)]);
    let mut t = observed();
    t.file(4, &event(&other), ctx, &recorded).unwrap();
    t.file(10, &event(&other), ctx, &recorded).unwrap();
    let refused = t.file(4, &event(origin), ctx, &recorded).unwrap_err();
    assert!(refused.contains("after it changed"), "{refused}");
    t.refuse(refused);
    assert!(!made_before_tracking(&t, &unclaimed));
    // An unrecorded read in a session not fully observed: Failed.
    let mut t = Transcript::default();
    t.file(4, &event(&other), ctx, &none).unwrap();
    t.file(10, &event(&other), ctx, &none).unwrap();
    assert!(!made_before_tracking(&t, &unclaimed));
    // An unrecorded read still open at the end: Failed.
    let mut t = observed();
    t.file(4, &event(&other), ctx, &none).unwrap();
    assert!(!made_before_tracking(&t, &unclaimed));
}

#[cfg(test)]
pub(super) fn check_probe_refusals(ctx: &Context, origin: &SramOrigin) {
    use std::os::unix::ffi::OsStrExt;
    fn event(origin: &SramOrigin, flags: u32, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend(4u32.to_le_bytes());
        out.extend(flags.to_le_bytes());
        out.extend(1u64.to_le_bytes());
        let s = &origin.artifact.stamp;
        for n in [
            s.device,
            s.inode,
            s.size,
            s.modified as u64,
            s.modified_ns as u64,
            s.changed as u64,
            s.changed_ns as u64,
            s.links,
            s.mode as u64,
            s.uid as u64,
        ] {
            out.extend(n.to_le_bytes());
        }
        let path = origin.artifact.path.as_os_str().as_bytes();
        out.extend((path.len() as u32).to_le_bytes());
        out.extend(path);
        out.extend((bytes.len() as u32).to_le_bytes());
        out.extend(bytes);
        out
    }
    let eligible = BTreeMap::from([(origin.artifact.path.clone(), origin.clone())]);
    let bytes = fs::read(&origin.artifact.path).unwrap();
    assert!(bytes.len() > 20);
    let open = || {
        let mut t = Transcript::default();
        t.file(4, &event(origin, 1, &[]), ctx, &eligible).unwrap();
        t
    };
    let mut t = open();
    t.file(5, &event(origin, 1, &bytes[..20]), ctx, &eligible)
        .unwrap();
    assert!(t.read_verified.is_empty());
    t.file(5, &event(origin, 1, &bytes), ctx, &eligible)
        .unwrap();
    t.file(
        5,
        &event(origin, bytes.len() as u32 + 1, &[]),
        ctx,
        &eligible,
    )
    .unwrap();
    assert!(t.read_paths.is_subset(&t.read_verified));
    let mut wrong = bytes[..20].to_vec();
    wrong[0] ^= 1;
    let mut t = open();
    t.file(5, &event(origin, 1, &wrong), ctx, &eligible)
        .unwrap();
    assert!(
        t.file(5, &event(origin, 1, &bytes), ctx, &eligible)
            .is_err()
    );
    let mut t = open();
    t.file(5, &event(origin, 1, &bytes), ctx, &eligible)
        .unwrap();
    assert!(
        t.file(5, &event(origin, 1, &wrong), ctx, &eligible)
            .is_err()
    );
    let mut wrong_full = bytes.clone();
    wrong_full[20] ^= 1;
    assert!(
        open()
            .file(5, &event(origin, 1, &wrong_full), ctx, &eligible)
            .is_err()
    );
    assert!(
        open()
            .file(
                5,
                &event(origin, bytes.len() as u32 + 1, &[0]),
                ctx,
                &eligible
            )
            .is_err()
    );
    assert!(
        open()
            .file(5, &event(origin, 0, &bytes), ctx, &eligible)
            .is_err()
    );
    let mut changed = origin.clone();
    changed.artifact.stamp.changed_ns += 1;
    assert!(
        open()
            .file(5, &event(&changed, 1, &bytes), ctx, &eligible)
            .is_err()
    );
    let mut t = open();
    t.file(
        5,
        &event(origin, bytes.len() as u32 + 1, &[]),
        ctx,
        &eligible,
    )
    .unwrap();
    assert!(t.read_verified.is_empty(), "EOF alone cannot attest a read");
}
