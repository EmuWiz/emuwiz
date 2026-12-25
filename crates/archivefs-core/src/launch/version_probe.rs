//! One shared, bounded way to ask a native emulator executable for its
//! version, and to keep the answer bound to the exact bytes that gave it.
//!
//! Generalised from OpenRCT2's explicit "Check" action so every adapter that
//! needs version evidence uses one policy instead of a copy each:
//!
//! - **Only on an explicit user action.** Nothing here may run while a page
//!   is drawn, a library is scanned or readiness is refreshed. Callers run it
//!   on a worker thread after the person pressed a button naming the file.
//! - **The pinned descriptor is executed, never the pathname.**
//!   [`PinnedExecutable`] opens the file once (`O_NOFOLLOW`), accepts only a
//!   native ELF regular executable of at most 128 MiB that is owned by root or
//!   the current user and is neither group/world writable nor setuid/setgid,
//!   and hashes it through that descriptor. The probe execs
//!   `/proc/self/fd/N` with `argv[0]` set to the real path.
//! - **Contained run.** Cleared environment (no `HOME`, `DISPLAY` or
//!   `XDG_*`), stdin closed, own process group, at most
//!   [`MAX_VERSION_BYTES`] kept per stream (read on helper threads), a
//!   [`VERSION_TIMEOUT`] limit, and the whole group killed on timeout and
//!   after exit. These limits stop a misbehaving program hanging the check or
//!   flooding memory; they are not a sandbox, and a descendant that leaves
//!   the group can outlive the check. Running a file is only acceptable for
//!   programs whose version option is known to be side-effect free; for one
//!   that is not (Mesen 2 extracts files into its profile and opens a window
//!   before it reads any argument) use a non-executing reader instead.
//! - **Self-reported.** A version printed by a program is what that program
//!   says about itself. It is evidence for choosing a launch contract, not
//!   proof of authenticity, and it is labelled that way ([`VersionEvidence`]).
//! - **Bound to the bytes.** The result carries the SHA-256 of the exact
//!   bytes that were checked and the file's identity. It is invalid once
//!   either changes; a launch must compare the hash again.

use std::fs;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::launch::process_spawn::CapturedFileIdentity;

/// Bytes kept per output stream of a version run.
pub const MAX_VERSION_BYTES: usize = 16 * 1024;
/// Wall-clock limit of a version run.
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(2);
/// Larger files (for example AppImages) are refused, not trusted by metadata.
pub const MAX_EXECUTABLE_BYTES: u64 = 128 * 1024 * 1024;

/// One verified executable file object, held open. See the module docs.
#[derive(Debug)]
pub struct PinnedExecutable {
    pub(crate) file: fs::File,
    pub(crate) path: PathBuf,
    pub(crate) identity: CapturedFileIdentity,
    pub(crate) sha256: [u8; 32],
}

impl PinnedExecutable {
    /// Open without following a final symlink, accept only a native ELF
    /// regular executable, hash it through this descriptor and confirm the
    /// descriptor did not change while hashing.
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_inspecting(path, |_| {})
    }

    /// [`Self::open`], also handing every chunk of the hashed bytes, in
    /// order, to `inspect`. Lets a non-executing reader look at exactly the
    /// bytes that were hashed, in the same single pass.
    pub fn open_inspecting(path: &Path, mut inspect: impl FnMut(&[u8])) -> Result<Self, String> {
        use sha2::{Digest, Sha256};
        if !path.is_absolute() {
            return Err("the executable path must be absolute".into());
        }
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(|e| format!("the executable cannot be opened safely: {e}"))?;
        // A descriptor below 3 would be replaced by the child's stdio set-up.
        if file.as_raw_fd() < 3 {
            // SAFETY: plain fcntl on a descriptor we own; the new one is owned
            // by the File that replaces the old.
            let moved = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
            if moved < 0 {
                return Err("the executable descriptor could not be moved".into());
            }
            file = unsafe { fs::File::from_raw_fd(moved) };
        }
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            return Err("the executable is not a regular executable file".into());
        }
        check_file_mode(&file, &metadata)?;
        if metadata.len() < 4 || metadata.len() > MAX_EXECUTABLE_BYTES {
            return Err("the executable is empty or larger than the 128 MiB limit".into());
        }
        let identity = CapturedFileIdentity::capture(&metadata);
        let mut hash = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        let mut first = true;
        let mut remaining = metadata.len();
        while remaining > 0 {
            let count = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..count])
                .map_err(|e| format!("the executable could not be read: {e}"))?;
            if first && buffer[..4] != *b"\x7fELF" {
                return Err(
                    "not a native ELF program (scripts and wrappers cannot be pinned and are refused)"
                        .into(),
                );
            }
            first = false;
            hash.update(&buffer[..count]);
            inspect(&buffer[..count]);
            remaining -= count as u64;
        }
        let pinned = Self {
            file,
            path: path.to_path_buf(),
            identity,
            sha256: hash.finalize().into(),
        };
        pinned.confirm_unchanged()?;
        Ok(pinned)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn identity(&self) -> CapturedFileIdentity {
        self.identity
    }

    pub fn sha256(&self) -> [u8; 32] {
        self.sha256
    }

    /// Re-read the identity, owner and mode from the descriptor itself.
    ///
    /// When only ctime moved (removing or renaming the pinned file's last
    /// name, as a package update does, changes the pinned inode's ctime and
    /// nothing else), the bytes are hashed again through this descriptor and
    /// accepted only if the SHA-256 is still the checked one. Nothing else
    /// about changed metadata is accepted.
    pub fn confirm_unchanged(&self) -> Result<(), String> {
        let modified = || Err("the executable was modified while it was being verified".into());
        let now = self.file.metadata().map_err(|e| e.to_string())?;
        check_file_mode(&self.file, &now)?;
        let identity = CapturedFileIdentity::capture(&now);
        if identity == self.identity {
            return Ok(());
        }
        let only_ctime = |identity: CapturedFileIdentity| {
            CapturedFileIdentity {
                changed: self.identity.changed,
                ..identity
            } == self.identity
        };
        if !only_ctime(identity) || self.hash_through_descriptor()? != self.sha256 {
            return modified();
        }
        // Nothing, not even ctime, may move while the bytes were re-hashed.
        let after = self.file.metadata().map_err(|e| e.to_string())?;
        check_file_mode(&self.file, &after)?;
        if CapturedFileIdentity::capture(&after) != identity {
            return modified();
        }
        Ok(())
    }

    /// SHA-256 of the pinned bytes, read with `pread` so the descriptor's
    /// offset is left alone.
    fn hash_through_descriptor(&self) -> Result<[u8; 32], String> {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::FileExt;
        let mut hash = Sha256::new();
        let mut buffer = vec![0u8; 64 * 1024];
        let mut offset = 0u64;
        while offset < self.identity.size {
            let count = (self.identity.size - offset).min(buffer.len() as u64) as usize;
            self.file
                .read_exact_at(&mut buffer[..count], offset)
                .map_err(|e| format!("the executable could not be read: {e}"))?;
            hash.update(&buffer[..count]);
            offset += count as u64;
        }
        Ok(hash.finalize().into())
    }

    pub(crate) fn proc_path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
    }

    /// A command that executes this descriptor with `argv[0]` set to the
    /// real path. Run it only through [`run_version_command`].
    pub fn command(&self) -> Command {
        let mut command = Command::new(self.proc_path());
        command.arg0(&self.path);
        command
    }
}

/// Owner and mode rules for a pinned executable, read from its descriptor.
pub(crate) fn check_file_mode(file: &fs::File, metadata: &fs::Metadata) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    if metadata.mode() & 0o6000 != 0 {
        return Err("the executable is setuid or setgid".into());
    }
    let verdict = crate::only_owner_writes::judge_open_file(file, true);
    owner_and_mode_message(verdict)
}

/// The sentence for what the shared rule found about a pinned executable.
pub(crate) fn owner_and_mode_message(
    verdict: crate::only_owner_writes::Verdict,
) -> Result<(), String> {
    use crate::only_owner_writes::Verdict;
    match verdict {
        Verdict::OnlyYou => Ok(()),
        Verdict::OtherOwner => Err("the executable is owned by another user".into()),
        Verdict::OwnerNotShown => {
            Err("who owns the executable cannot be identified from in here".into())
        }
        Verdict::WorldWritable | Verdict::SharedGroup | Verdict::HasAccessList => {
            Err("the executable can be changed by other users".into())
        }
        Verdict::GroupNotShown | Verdict::AccessListNotShown => Err(
            "the executable's group may change it, and EmuWiz could not confirm that group is yours alone"
                .into(),
        ),
    }
}

#[cfg(test)]
/// [`check_file_mode`]'s rule on explicit facts, for tests and callers that
/// hold no descriptor: setuid/setgid first, then the shared rule.
pub(crate) fn check_owner_and_mode(
    facts: crate::only_owner_writes::Facts,
    acl: crate::only_owner_writes::Acl,
    who: crate::only_owner_writes::Who,
    accounts: &crate::only_owner_writes::Accounts,
) -> Result<(), String> {
    if facts.mode & 0o6000 != 0 {
        return Err("the executable is setuid or setgid".into());
    }
    owner_and_mode_message(crate::only_owner_writes::judge(
        facts,
        || acl,
        true,
        who,
        accounts,
    ))
}

/// Runs `command` with a cleared environment in its own process group and
/// returns what `parse` finds in its combined output. At most
/// [`MAX_VERSION_BYTES`] are kept per stream (read on helper threads, so a
/// flood cannot grow memory), the whole check is limited to
/// [`VERSION_TIMEOUT`], and on timeout the process group is killed. A
/// grandchild that holds the pipe cannot block the caller: the readers are
/// abandoned after a short grace period.
pub fn run_version_command(
    mut command: Command,
    parse: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    command
        .env_clear()
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().ok()?;
    let group = child.id() as libc::pid_t;
    let kill_group = |child: &mut std::process::Child| {
        // SAFETY: the leader is not yet reaped, so `group` is still ours.
        unsafe { libc::kill(-group, libc::SIGKILL) };
        let _ = child.wait();
    };
    /// Reads into a shared buffer chunk by chunk, so whatever arrived is
    /// still usable if EOF never does (a descendant holding the pipe).
    type Shared = std::sync::Arc<std::sync::Mutex<(Vec<u8>, bool)>>;
    fn capped(mut stream: impl Read + Send + 'static) -> Shared {
        let shared: Shared = Default::default();
        let writer = shared.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 1024];
            loop {
                let room = (MAX_VERSION_BYTES - writer.lock().unwrap().0.len()).min(chunk.len());
                if room == 0 {
                    break;
                }
                match stream.read(&mut chunk[..room]) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => writer.lock().unwrap().0.extend_from_slice(&chunk[..n]),
                }
            }
            writer.lock().unwrap().1 = true;
        });
        shared
    }
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        kill_group(&mut child);
        return None;
    };
    let (out, err) = (capped(out), capped(err));
    let started = Instant::now();
    loop {
        // Peek at the exit (WNOWAIT) so the leader stays an unreaped zombie
        // and its process group id cannot be recycled before we kill the
        // group, including any descendant still running.
        // SAFETY: waitid with a zeroed siginfo_t and our own child's pid.
        let exited = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(
                libc::P_PID,
                group as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            ) == 0
                && info.si_pid() != 0
        };
        if exited {
            break;
        }
        if started.elapsed() >= VERSION_TIMEOUT {
            kill_group(&mut child);
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Drain what is already buffered, then end the whole group and reap.
    let grace = Instant::now() + Duration::from_millis(300);
    while Instant::now() < grace && !(out.lock().unwrap().1 && err.lock().unwrap().1) {
        std::thread::sleep(Duration::from_millis(10));
    }
    kill_group(&mut child);
    let mut bytes = out.lock().unwrap().0.clone();
    bytes.extend_from_slice(&err.lock().unwrap().0);
    parse(&String::from_utf8_lossy(&bytes))
}

/// How a version was learned. Both are what the program says about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VersionSource {
    /// Printed by the program when run with its version option.
    SelfReportedOutput,
    /// Read, without running anything, from version metadata embedded in
    /// the program file by its build.
    SelfReportedEmbeddedMetadata,
}

impl VersionSource {
    /// Plain wording for the person: never claims authenticity.
    pub fn label(self) -> &'static str {
        match self {
            Self::SelfReportedOutput => {
                "reported by the program itself (not proof that the file is genuine)"
            }
            Self::SelfReportedEmbeddedMetadata => {
                "read from the program file's own build metadata without running it (not proof that the file is genuine)"
            }
        }
    }
}

/// Cheap, persistable metadata identity of an executable file: device,
/// inode, size and modification time. A changed stamp means the evidence is
/// stale without reading the file; an equal stamp is not enough to launch
/// (a launch compares the SHA-256 again).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutableStamp {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub modified_seconds: i64,
    pub modified_nanos: u32,
}

impl ExecutableStamp {
    pub fn from_identity(identity: &CapturedFileIdentity) -> Option<Self> {
        let modified = identity.modified?;
        let (seconds, nanos) = match modified.duration_since(std::time::UNIX_EPOCH) {
            Ok(after) => (i64::try_from(after.as_secs()).ok()?, after.subsec_nanos()),
            Err(_) => return None,
        };
        Some(Self {
            device: identity.device,
            inode: identity.inode,
            size: identity.size,
            modified_seconds: seconds,
            modified_nanos: nanos,
        })
    }

    /// The stamp of the regular, non-symlink file at `path`, if any.
    pub fn of_path(path: &Path) -> Option<Self> {
        let metadata = fs::symlink_metadata(path).ok()?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return None;
        }
        Self::from_identity(&CapturedFileIdentity::capture(&metadata))
    }
}

/// A version bound to the exact executable bytes that produced it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionEvidence {
    pub executable: PathBuf,
    pub version: String,
    /// Lower-case hex SHA-256 of the checked bytes.
    pub sha256: String,
    pub stamp: ExecutableStamp,
    pub source: VersionSource,
}

impl VersionEvidence {
    pub fn for_pinned(
        pinned: &PinnedExecutable,
        version: String,
        source: VersionSource,
    ) -> Option<Self> {
        Some(Self {
            executable: pinned.path.clone(),
            version,
            sha256: hex(&pinned.sha256),
            stamp: ExecutableStamp::from_identity(&pinned.identity)?,
            source,
        })
    }

    /// Cheap staleness check (one `lstat`, nothing is read or run): the file
    /// at `path` is the checked one by path and metadata. Safe to call from
    /// a readiness refresh; never sufficient on its own for a launch.
    pub fn stamp_matches(&self, path: &Path) -> bool {
        self.executable == path && ExecutableStamp::of_path(path) == Some(self.stamp)
    }

    /// Strong check for click time: the bytes now at the path hash to the
    /// checked SHA-256 (and the stamp still matches).
    pub fn bytes_match(&self, path: &Path) -> bool {
        self.stamp_matches(path)
            && hash_regular_file(path).is_ok_and(|sha| hex(&sha) == self.sha256)
    }

    /// The leading numeric component (`5` for `5.0.0`).
    pub fn major(&self) -> Option<u64> {
        self.version.split(['.', '-', '+']).next()?.parse().ok()
    }
}

/// The explicit-action probe: run the pinned file with `args`, parse its
/// output, and bind the answer to the pinned bytes. Refuses when the file
/// changed while it ran. Never call it outside an explicit user action.
pub fn probe_pinned_version(
    pinned: &PinnedExecutable,
    args: &[&str],
    parse: impl FnOnce(&str) -> Option<String>,
) -> Result<VersionEvidence, String> {
    let mut command = pinned.command();
    command.args(args);
    let version = run_version_command(command, parse)
        .ok_or("the program did not report a recognisable version")?;
    pinned.confirm_unchanged()?;
    VersionEvidence::for_pinned(pinned, version, VersionSource::SelfReportedOutput)
        .ok_or_else(|| "the program file has no usable modification time".into())
}

/// SHA-256 of a regular file opened without following a final symlink.
pub fn hash_regular_file(path: &Path) -> std::io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash.finalize().into())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests;
