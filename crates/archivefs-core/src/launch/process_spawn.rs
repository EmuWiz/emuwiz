//! Generic, target-neutral process-lifecycle pieces shared by every real
//! launch executor in this crate (today: [`crate::launch::execution`] for
//! RetroArch, [`crate::launch::dolphin_execution`] for Dolphin).
//!
//! This module contains no emulator-specific policy at all: no argv
//! construction, no executable/profile selection, no identity or content
//! inspection. It provides these narrow, reusable pieces:
//!
//! - [`CapturedFileIdentity`] - a point-in-time `(device, inode, size,
//!   mtime)` snapshot a caller uses to detect a file swapped out from under
//!   a launch between preflight and spawn.
//! - [`spawn_watched_process`] - spawns exactly the argv a caller already
//!   built via [`std::process::Command::new`] + [`std::process::Command::args`]
//!   (never a shell), with stdin null, stdout null, stderr piped and
//!   drained on a background thread bounded at
//!   [`PROCESS_STDERR_CAPTURE_LIMIT`]. The default entry point has no environment override, no timeout,
//!   no automatic kill - the caller owns the returned [`WatchedProcess`] for
//!   as long as the user wants the launched program running.
//! - [`read_bounded_stderr`] - the bounded stderr drain
//!   [`spawn_watched_process`] itself uses, exposed separately so it stays
//!   independently testable.
//! - Explicit, scoped [`WatchedProcess::request_graceful_stop`], using
//!   launch-captured ownership rather than a numeric PID. It never forces
//!   termination and refuses unsupervised whole-process-tree requests.
//!
//! Linux also has a crate-private, opt-in preservation-workspace spawn seam:
//! per-child environment, inherited workspace lease, and lifecycle callbacks.
//! Existing callers do not use it and retain their original behavior.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// Caps how much of a launched process's stderr this module ever retains in
/// memory - a diagnostic aid for a failed/crashed launch, never a full log.
/// Matches the existing `64 KiB` bound this crate already uses for
/// subprocess output elsewhere (`dat::archive::external_process`,
/// `run_command_os_with_timeout`).
pub const PROCESS_STDERR_CAPTURE_LIMIT: usize = 64 * 1024;

/// How much of the *end* of a diagnostic capture is kept, in addition to
/// the first [`PROCESS_STDERR_CAPTURE_LIMIT`] bytes. See
/// [`OutputCapture::Diagnostic`].
pub const DIAGNOSTIC_TAIL_CAPTURE_LIMIT: usize = 64 * 1024;

/// Start of the one line a diagnostic capture inserts where it left output
/// out. The line is `[emuwiz: N bytes of output omitted here]`.
pub const OUTPUT_OMITTED_MARKER_PREFIX: &str = "[emuwiz: ";
/// End of that line.
pub const OUTPUT_OMITTED_MARKER_SUFFIX: &str = " bytes of output omitted here]";

/// What is kept of a launched process's output. Whatever the choice, the
/// output is always read to its end on a background thread, so a process
/// that prints without limit is never blocked and never grows this
/// process's memory past the stated bound. Nothing is written to disk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OutputCapture {
    /// Standard output is discarded. The first
    /// [`PROCESS_STDERR_CAPTURE_LIMIT`] bytes of standard error are kept.
    /// This is what every launch did before diagnostic capture existed.
    #[default]
    StderrStart,
    /// Standard output and standard error share one pipe, so what is kept
    /// is in the order the program wrote it to that pipe (a program that
    /// buffers its standard output writes those lines later than it
    /// produced them). The first
    /// [`PROCESS_STDERR_CAPTURE_LIMIT`] bytes and the last
    /// [`DIAGNOSTIC_TAIL_CAPTURE_LIMIT`] bytes are kept: the start says how
    /// the program came up, the end says how it went down. When output had
    /// to be left out in between, both kept parts are cut back to whole
    /// lines and a single marker line says how many bytes are missing.
    ///
    /// Best-effort: if the shared pipe cannot be created the launch goes
    /// ahead and its output is handled exactly as
    /// [`OutputCapture::StderrStart`].
    Diagnostic,
    /// A command connection (Play with cheats on RetroArch): standard input and standard output are each a pipe the
    /// caller takes once ([`WatchedProcess::take_command_channel`]), for
    /// RetroArch's stdin commands and their replies; standard error is kept
    /// as with [`OutputCapture::Diagnostic`] (start and end), and its lines
    /// about switched cheats are handed to the caller as they come. The child
    /// ignores `SIGPIPE`, so a caller that closes its ends early never stops it.
    CommandChannel,
}

/// The two pipe ends of an [`OutputCapture::CommandChannel`] launch.
#[derive(Debug)]
pub struct CommandChannel {
    pub stdin: std::process::ChildStdin,
    pub stdout: std::process::ChildStdout,
    /// Standard error's lines holding `: #` (RetroArch: `Cheat: #0 [on]: ..`).
    pub switches: Receiver<String>,
}

/// Passes standard error through unchanged, and sends a copy of each short
/// line that names a numbered entry. Never waits for the receiver.
struct SwitchLines<R> {
    inner: R,
    line: Vec<u8>,
    to: mpsc::SyncSender<String>,
}

impl<R: Read> Read for SwitchLines<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buffer)?;
        for &byte in &buffer[..read] {
            if byte != b'\n' {
                if self.line.len() < 512 {
                    self.line.push(byte);
                }
                continue;
            }
            if self.line.windows(3).any(|w| w == b": #") {
                let _ = self
                    .to
                    .try_send(String::from_utf8_lossy(&self.line).into_owned());
            }
            self.line.clear();
        }
        Ok(read)
    }
}

/// Opens `path` for reading without ever blocking or following a link, and
/// only if what was opened is a regular file.
///
/// A plain `File::open` on a FIFO blocks until a writer appears, which would
/// freeze whichever thread asked; on a link it silently reads the target.
/// `O_NONBLOCK` makes opening a FIFO return at once, `O_NOFOLLOW` refuses a
/// link as the final path component (a link in a parent directory is still
/// resolved), and the opened handle's own type is checked, so a path swapped
/// for a FIFO, device, directory or link between an earlier check and this
/// open is refused rather than waited on or followed. It does not help with a
/// regular file on a hung network or FUSE mount, which can still stall.
pub fn open_regular_file_nonblocking(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// A launch-specific, point-in-time filesystem identity for a content file -
/// captured once during preflight and re-checked immediately before spawn,
/// so a swap of the file at the same path between those two moments is
/// detected rather than silently launched. Mirrors the `(device, inode,
/// size, mtime)` shape this crate already uses for the same purpose
/// elsewhere (`shared_transaction`'s `same_file`, `SharedDirectoryIdentity`;
/// `dolphin_local`'s `DolphinDirectoryIdentity`) - device/inode are the
/// *only* platform-specific part (`0` on non-Unix, where they carry no
/// comparable meaning), size and modification time are always real.
///
/// `changed` is the Unix status-change time (ctime, seconds + nanoseconds).
/// Unlike mtime, an ordinary program cannot set it to a chosen value: the
/// kernel moves it to "now" on every write, truncate, chmod, owner or
/// timestamp change, and on adding, removing or renaming a name of the
/// file. So a same-size rewrite whose mtime was reset, or a replacement
/// handed the freed inode with an equal mtime, no longer compares equal.
///
/// It is a freshness signal, not a cryptographic identity: root, a clock
/// change or a rewrite inside one kernel timestamp tick can still collide.
/// It also moves on harmless metadata-only changes (chmod, a hard link made
/// or removed by a publish, repair or Undo, a rename away and back), so an
/// identity captured before one of those is refused as changed; the caller
/// re-checks the file and captures afresh. `None` on non-Unix (and in
/// persisted snapshots, which never stored it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapturedFileIdentity {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub changed: Option<SystemTime>,
}

/// The Unix status-change time (ctime) of `metadata`, to the nanosecond.
/// `None` on non-Unix or for a value `SystemTime` cannot hold.
pub(crate) fn status_change_time(metadata: &fs::Metadata) -> Option<SystemTime> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let seconds = u64::try_from(metadata.ctime()).ok()?;
        let nanos = u32::try_from(metadata.ctime_nsec()).ok()?;
        std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(seconds, nanos))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

impl CapturedFileIdentity {
    pub fn capture(metadata: &fs::Metadata) -> Self {
        #[cfg(unix)]
        let (device, inode) = {
            use std::os::unix::fs::MetadataExt;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(not(unix))]
        let (device, inode) = (0u64, 0u64);
        Self {
            device,
            inode,
            size: metadata.len(),
            modified: metadata.modified().ok(),
            changed: status_change_time(metadata),
        }
    }
}

/// `fs::symlink_metadata(path)` plus [`CapturedFileIdentity::capture`] in
/// one call, for callers that need both the identity and the raw metadata
/// (e.g. to also check symlink/regular-file state) without inspecting the
/// path twice.
pub fn capture_file_identity(path: &Path) -> std::io::Result<(fs::Metadata, CapturedFileIdentity)> {
    let metadata = fs::symlink_metadata(path)?;
    let identity = CapturedFileIdentity::capture(&metadata);
    Ok((metadata, identity))
}

/// The exact, already-verified argv a caller wants spawned - never
/// constructed here, only carried through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedProcessCommand {
    pub executable: PathBuf,
    pub arguments: Vec<std::ffi::OsString>,
    pub working_directory: Option<PathBuf>,
}

/// The exact structured command description shared by read-only preview and
/// the executor. It is deliberately an alias of the executor's existing
/// argv-shaped value: preview never stores one, and spawning still requires
/// a freshly rebuilt value after preflight.
pub type LaunchCommandSpec = PreparedProcessCommand;

/// What the background watcher thread reports once the process has exited.
#[derive(Debug)]
pub struct ProcessExitReport {
    /// `Err` only when `wait()` on the child itself failed (not when the
    /// process exited non-zero - that is a normal, successful `Ok(status)`
    /// with `status.success() == false`).
    pub status: std::io::Result<ExitStatus>,
    /// What was kept of the process's output, for diagnosing a failed or
    /// crashed launch (see [`OutputCapture`]): by default the first
    /// [`PROCESS_STDERR_CAPTURE_LIMIT`] bytes of standard error; for a
    /// diagnostic capture, standard output and standard error together, the
    /// first [`PROCESS_STDERR_CAPTURE_LIMIT`] and the last
    /// [`DIAGNOSTIC_TAIL_CAPTURE_LIMIT`] bytes. Never a full, unbounded log.
    /// Empty after [`WatchedProcess::discard_captured_output`].
    pub stderr: Vec<u8>,
}

/// Plain words when a process ended by crashing, `None` for any other end (a
/// normal close, a plain failing exit code, the player closing it, or EmuWiz
/// stopping it). A crash is a fault signal (abort, segmentation fault, bus
/// error, illegal instruction, arithmetic fault, bad system call), or the exit
/// code 128 + that signal a sandbox (`bwrap`, `flatpak run`) reports for a
/// program that died of it.
#[cfg(unix)]
pub fn crash_words(status: &std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    const FAULTS: [(i32, &str); 6] = [
        (libc::SIGABRT, "it aborted"),
        (libc::SIGSEGV, "it hit a memory fault"),
        (libc::SIGBUS, "it hit a memory fault"),
        (libc::SIGILL, "it hit an instruction it cannot run"),
        (libc::SIGFPE, "it hit an arithmetic fault"),
        (libc::SIGSYS, "it made a call the system refused"),
    ];
    let signal = status
        .signal()
        .or_else(|| status.code().and_then(|code| code.checked_sub(128)))?;
    let (_, what) = FAULTS.iter().find(|(number, _)| *number == signal)?;
    let dumped = if status.core_dumped() {
        ", and left a core file"
    } else {
        ""
    };
    Some(format!("{what} (signal {signal}){dumped}"))
}

/// Says why an emulator that closed almost at once did not get going, from how
/// long it ran, how it ended and the last thing it printed. `None` for an
/// ordinary close: after `ran` of 15 seconds with success, or of a minute with
/// anything (some emulators end a normal session with a failing status).
pub fn early_exit_explanation(
    emulator: &str,
    ran: std::time::Duration,
    report: &ProcessExitReport,
) -> Option<String> {
    // Asked to close (by the player, a launcher or the system): not a fault.
    #[cfg(unix)]
    if let Ok(status) = &report.status
        && matches!(
            std::os::unix::process::ExitStatusExt::signal(status),
            Some(libc::SIGTERM | libc::SIGINT)
        )
    {
        return None;
    }
    let failed = !matches!(&report.status, Ok(status) if status.success());
    if ran.as_secs() >= 60 || (!failed && ran.as_secs() >= 15) {
        return None;
    }
    let ending = match &report.status {
        Ok(status) => status.to_string(),
        Err(error) => format!("its end could not be read: {error}"),
    };
    let printed = String::from_utf8_lossy(&report.stderr);
    // Very long lines are command lines and settings dumps, not the reason.
    let lines: Vec<&str> = printed
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && line.len() <= 200)
        .collect();
    let tail = lines.len().saturating_sub(4);
    // The line that names the error usually comes before its details.
    let mut last: Vec<&str> = lines[..tail]
        .iter()
        .copied()
        .find(|line| line.to_ascii_lowercase().contains("error"))
        .into_iter()
        .collect();
    last.extend(&lines[tail..]);
    let said: String = last.join(" | ").chars().take(600).collect();
    let said = if said.is_empty() {
        "It printed nothing.".to_string()
    } else {
        format!("It last said: {said}")
    };
    Some(format!(
        "{emulator} closed {} second(s) after it started ({ending}). {said}",
        ran.as_secs()
    ))
}

#[cfg(all(test, unix))]
mod early_exit_tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::time::Duration;

    fn report(raw: i32, output: &str) -> ProcessExitReport {
        ProcessExitReport {
            status: Ok(ExitStatus::from_raw(raw)),
            stderr: output.as_bytes().to_vec(),
        }
    }

    #[test]
    fn a_quick_close_is_explained_and_an_ordinary_one_is_not() {
        let said = early_exit_explanation(
            "xemu",
            Duration::from_secs(2),
            &report(256, "starting\n\ncould not open disc\n"),
        )
        .unwrap();
        assert!(said.contains("xemu closed 2 second(s)"), "{said}");
        assert!(said.ends_with("starting | could not open disc"), "{said}");
        let quiet = early_exit_explanation("xemu", Duration::from_secs(1), &report(0, ""));
        assert!(quiet.unwrap().ends_with("It printed nothing."));
        let long = "x".repeat(300);
        let detailed = format!("X Error: BadValue\na\nb\nc\nd\n{long}\n");
        let said = early_exit_explanation("xemu", Duration::from_secs(1), &report(256, &detailed))
            .unwrap();
        assert!(
            said.ends_with("X Error: BadValue | a | b | c | d"),
            "{said}"
        );
        for (seconds, raw) in [(20, 0), (90, 256), (3600, 9), (35, 15), (2, 2)] {
            assert_eq!(
                early_exit_explanation("xemu", Duration::from_secs(seconds), &report(raw, "x")),
                None
            );
        }
    }
}

/// A spawned, still-owned process. Never automatically killed, timed out, or
/// relaunched by this module - the caller owns it for as long as the user
/// wants it running. [`Self::poll`] is the narrow, non-blocking way to
/// notice it has exited, backed by a background thread that only ever
/// drains stderr and waits - it never sends a signal.
pub struct WatchedProcess {
    /// Diagnostic only. Changing this value cannot redirect a stop request.
    pub pid: u32,
    receiver: Receiver<ProcessExitReport>,
    exit_report: Option<ProcessExitReport>,
    stop_identity: OwnedChildIdentity,
    /// SIGTERMs sent so far: 0, 1 ([`Self::request_graceful_stop`]) or 2
    /// ([`Self::request_second_stop`]). Never more.
    stop_signals_sent: u8,
    /// [`OutputCapture::CommandChannel`] only, until taken.
    command_channel: Option<CommandChannel>,
}

/// The caller must explicitly choose the scope of a stop request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GracefulStopScope {
    /// Only the child captured at launch. No claim about descendants.
    LaunchedChild,
    /// Refused: this launcher does not own a supervised process tree.
    ProcessTree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GracefulStopRefusal {
    /// Neither a shared process group nor a `/proc` ancestry snapshot is
    /// sufficient authority to signal descendants, including orphans.
    ProcessTreeNotSupervised,
    UnsupportedPlatform,
    OwnershipUnavailable {
        operation: &'static str,
        raw_os_error: Option<i32>,
    },
    ExitObservationFailed {
        raw_os_error: Option<i32>,
    },
    SignalFailed {
        raw_os_error: Option<i32>,
    },
    InvalidGracePeriod,
    /// The owned child is not proven to be the emulator itself. It may be a
    /// launcher whose exit says nothing about the emulator, so nothing is sent.
    TargetNotEmulator,
    /// A second stop is only ever the follow-up to a graceful stop already
    /// sent to this child, never a first signal.
    NoEarlierStopRequest,
}

/// Describes the launched child only, never an entire emulator tree. Child
/// exit can precede the stderr drain, exit report and workspace callback;
/// callers must continue polling for those existing lifecycle operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GracefulStopOutcome {
    AlreadyExited,
    ExitedAfterRequest,
    /// The observation period ended without observing child exit. No
    /// second signal or escalation was sent. Subsequent calls only observe.
    StillRunning {
        request_already_pending: bool,
    },
    Refused(GracefulStopRefusal),
}

/// One file on disk, by identity rather than by path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutableFile {
    device: u64,
    inode: u64,
}

impl ExecutableFile {
    pub fn of(path: &Path) -> std::io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(path)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

/// What the kernel says the owned child is executing, compared to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnedExecutable {
    Matches,
    Differs,
    Exited,
    Unavailable,
}

enum OwnedChildIdentity {
    #[cfg(target_os = "linux")]
    ProcessFd(std::os::fd::OwnedFd),
    Unavailable {
        operation: &'static str,
        raw_os_error: Option<i32>,
    },
    #[cfg(not(target_os = "linux"))]
    UnsupportedPlatform,
}

impl WatchedProcess {
    /// The command connection of an [`OutputCapture::CommandChannel`]
    /// launch, once; `None` for every other launch or when already taken.
    pub fn take_command_channel(&mut self) -> Option<CommandChannel> {
        self.command_channel.take()
    }

    /// Non-blocking: returns the exit report once the background watcher
    /// thread has observed the process exit, `None` while it is still
    /// running. Safe to call every GUI frame.
    pub fn poll(&mut self) -> Option<&ProcessExitReport> {
        if self.exit_report.is_none() {
            match self.receiver.try_recv() {
                Ok(report) => self.exit_report = Some(report),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {}
            }
        }
        self.exit_report.as_ref()
    }

    pub fn is_running(&self) -> bool {
        self.exit_report.is_none()
    }

    /// The already-observed terminal result, without polling or consuming it.
    pub fn exit_report(&self) -> Option<&ProcessExitReport> {
        self.exit_report.as_ref()
    }

    /// Let go of what the process printed, keeping how it ended. For a
    /// launch that ended well: once that has been seen, nothing it printed
    /// is held any longer. Does nothing while the process is still running.
    pub fn discard_captured_output(&mut self) {
        if let Some(report) = &mut self.exit_report {
            report.stderr = Vec::new();
        }
    }

    /// Whether the owned child is executing `expected` right now, even if that
    /// file has since been replaced or deleted at its path. The process
    /// comes from the pidfd, never from `pid`, and a child that has not exited
    /// by the final check cannot have had its number reused. Scripts run their
    /// interpreter and launchers exec something else, so neither matches.
    pub fn owned_executable(&self, expected: ExecutableFile) -> OwnedExecutable {
        match &self.stop_identity {
            #[cfg(target_os = "linux")]
            OwnedChildIdentity::ProcessFd(fd) => {
                use std::os::fd::AsRawFd;
                let fd = fd.as_raw_fd();
                let observe = || -> std::io::Result<Option<bool>> {
                    if pidfd_has_exited(fd)? {
                        return Ok(None);
                    }
                    let exe = PathBuf::from(format!("/proc/{}/exe", pidfd_pid(fd)?));
                    Ok(Some(ExecutableFile::of(&exe)? == expected))
                };
                let observed = observe();
                match (pidfd_has_exited(fd), observed) {
                    (Ok(true), _) | (_, Ok(None)) => OwnedExecutable::Exited,
                    (Ok(false), Ok(Some(true))) => OwnedExecutable::Matches,
                    (Ok(false), Ok(Some(false))) => OwnedExecutable::Differs,
                    _ => OwnedExecutable::Unavailable,
                }
            }
            _ => OwnedExecutable::Unavailable,
        }
    }

    /// Explicitly requests one SIGTERM to the owned launched child, then
    /// observes it for at most `grace_period`. Repeated requests never send
    /// a second SIGTERM (which can itself force some emulators to stop).
    /// No SIGKILL, timeout-triggered signal, drop-triggered signal, numeric
    /// PID lookup, process-group signal or descendant walk is performed.
    ///
    /// Linux ownership is a pidfd opened by the child itself before exec
    /// and transferred to this handle. It survives child exit and numeric
    /// PID reuse without ever referring to the replacement process. Other
    /// platforms, missing ownership and whole-tree requests fail closed.
    pub fn request_graceful_stop(
        &mut self,
        scope: GracefulStopScope,
        grace_period: Duration,
    ) -> GracefulStopOutcome {
        self.signal_owned_child(scope, grace_period, 0)
    }

    /// The one follow-up to [`Self::request_graceful_stop`]: exactly one more
    /// SIGTERM to the same owned child, only after the first was sent and the
    /// child has not exited, and only when the player explicitly asks.
    /// Some emulators (RetroArch) treat a second termination request while
    /// already closing as "exit now"; that is the only way out once their own
    /// shutdown has stalled, at the cost of whatever they would still have
    /// written. Repeats only observe. Still no SIGKILL, timer, PID lookup,
    /// process-group signal or descendant walk.
    pub fn request_second_stop(&mut self, grace_period: Duration) -> GracefulStopOutcome {
        if self.stop_signals_sent == 0 {
            return GracefulStopOutcome::Refused(GracefulStopRefusal::NoEarlierStopRequest);
        }
        self.signal_owned_child(GracefulStopScope::LaunchedChild, grace_period, 1)
    }

    /// Sends a SIGTERM only when exactly `already_sent` have been sent, then
    /// observes for at most `grace_period`.
    fn signal_owned_child(
        &mut self,
        scope: GracefulStopScope,
        grace_period: Duration,
        already_sent: u8,
    ) -> GracefulStopOutcome {
        if scope == GracefulStopScope::ProcessTree {
            return GracefulStopOutcome::Refused(GracefulStopRefusal::ProcessTreeNotSupervised);
        }
        let Some(deadline) = Instant::now().checked_add(grace_period) else {
            return GracefulStopOutcome::Refused(GracefulStopRefusal::InvalidGracePeriod);
        };
        match &self.stop_identity {
            OwnedChildIdentity::Unavailable {
                operation,
                raw_os_error,
            } => GracefulStopOutcome::Refused(GracefulStopRefusal::OwnershipUnavailable {
                operation,
                raw_os_error: *raw_os_error,
            }),
            #[cfg(not(target_os = "linux"))]
            OwnedChildIdentity::UnsupportedPlatform => {
                let _ = deadline;
                GracefulStopOutcome::Refused(GracefulStopRefusal::UnsupportedPlatform)
            }
            #[cfg(target_os = "linux")]
            OwnedChildIdentity::ProcessFd(fd) => {
                use std::os::fd::AsRawFd;
                let fd = fd.as_raw_fd();
                match pidfd_has_exited(fd) {
                    Ok(true) => return GracefulStopOutcome::AlreadyExited,
                    Ok(false) => {}
                    Err(error) => {
                        return GracefulStopOutcome::Refused(
                            GracefulStopRefusal::ExitObservationFailed {
                                raw_os_error: error.raw_os_error(),
                            },
                        );
                    }
                }
                let request_already_pending = self.stop_signals_sent > already_sent;
                if !request_already_pending {
                    // SAFETY: fd is a live OwnedFd acquired from this exact
                    // child before exec. A null siginfo and zero flags target
                    // only that process; PID/group numbers are never used.
                    let result = unsafe {
                        libc::syscall(
                            libc::SYS_pidfd_send_signal,
                            fd,
                            libc::SIGTERM,
                            std::ptr::null::<libc::siginfo_t>(),
                            0u32,
                        )
                    };
                    if result < 0 {
                        let error = std::io::Error::last_os_error();
                        if error.raw_os_error() == Some(libc::ESRCH) {
                            return GracefulStopOutcome::AlreadyExited;
                        }
                        return GracefulStopOutcome::Refused(GracefulStopRefusal::SignalFailed {
                            raw_os_error: error.raw_os_error(),
                        });
                    }
                    self.stop_signals_sent = already_sent + 1;
                }
                loop {
                    match pidfd_has_exited(fd) {
                        Ok(true) => return GracefulStopOutcome::ExitedAfterRequest,
                        Ok(false) => {}
                        Err(error) => {
                            return GracefulStopOutcome::Refused(
                                GracefulStopRefusal::ExitObservationFailed {
                                    raw_os_error: error.raw_os_error(),
                                },
                            );
                        }
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return GracefulStopOutcome::StillRunning {
                            request_already_pending,
                        };
                    }
                    thread::sleep(remaining.min(Duration::from_millis(10)));
                }
            }
        }
    }
}

/// The live process number behind a pidfd, as the kernel reports it.
#[cfg(target_os = "linux")]
fn pidfd_pid(fd: i32) -> std::io::Result<u32> {
    std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}"))?
        .lines()
        .find_map(|line| line.strip_prefix("Pid:"))
        .and_then(|pid| pid.trim().parse().ok())
        .ok_or_else(|| std::io::Error::other("pidfd has no live process number"))
}

#[cfg(target_os = "linux")]
fn pidfd_has_exited(fd: i32) -> std::io::Result<bool> {
    let mut observation = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: one initialized pollfd, valid for this non-blocking call.
        if unsafe { libc::poll(&mut observation, 1, 0) } < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if observation.revents & (libc::POLLNVAL | libc::POLLERR) != 0 {
            return Err(std::io::Error::from_raw_os_error(libc::EBADF));
        }
        return Ok(observation.revents & (libc::POLLIN | libc::POLLHUP) != 0);
    }
}

/// Spawns exactly the process `command` describes - never a shell, never one
/// concatenated command string.
///
/// - `Command::new(&command.executable)` + `.args(&command.arguments)` -
///   every argument (including any content path) is passed as its own
///   `OsString`, so spaces, quotes, and shell metacharacters in a path are
///   inert data, never re-parsed as syntax.
/// - `stdin` is `Stdio::null()`.
/// - `stdout` is `Stdio::null()` - the launched program is a graphical
///   process; it does not need its own stdout consumed by this process, and
///   inheriting it would tie this process's terminal to the child's for no
///   benefit.
/// - `stderr` is `Stdio::piped()` and drained on a background thread,
///   bounded at [`PROCESS_STDERR_CAPTURE_LIMIT`], purely as a diagnostic aid
///   if the launch fails or crashes.
/// - No environment variables are injected or overridden - the spawned
///   process inherits this process's environment exactly.
/// - The working directory is exactly `command.working_directory` (`None`
///   inherits this process's own working directory).
/// - No timeout, no automatic kill: see [`WatchedProcess`]'s own doc
///   comment.
pub fn spawn_watched_process(command: &PreparedProcessCommand) -> std::io::Result<WatchedProcess> {
    spawn_watched_process_inner(
        command,
        &[],
        &[],
        None,
        None,
        false,
        None,
        OutputCapture::StderrStart,
    )
}

/// [`spawn_watched_process`] with a chosen [`OutputCapture`]. Everything
/// else about the launch is identical.
pub(crate) fn spawn_watched_process_captured(
    command: &PreparedProcessCommand,
    capture: OutputCapture,
) -> std::io::Result<WatchedProcess> {
    spawn_watched_process_inner(command, &[], &[], None, None, false, None, capture)
}

/// Like [`spawn_watched_process`] but the child starts with an EMPTY
/// environment (a sandbox launcher such as `bwrap` keeps its own environment
/// readable at `/proc/1/environ` inside the sandbox, so it must not inherit
/// this process's), and every descriptor above stderr that this
/// process holds is closed on exec, so a descriptor that was accidentally left
/// inheritable (a database, a log, a socket) can never reach the child. Used
/// for untrusted-content launches that run inside an OS sandbox. If the
/// kernel cannot do this the spawn fails; it never falls back.
pub(crate) fn spawn_watched_process_closing_fds(
    command: &PreparedProcessCommand,
) -> std::io::Result<WatchedProcess> {
    spawn_watched_process_closing_fds_until_exit(command, |_| {})
}

/// [`spawn_watched_process_closing_fds`] with a callback the watcher runs when
/// the child has ended. What the callback owns (a lease) lives exactly as long
/// as the child; it is dropped at once when the child cannot start.
pub(crate) fn spawn_watched_process_closing_fds_until_exit(
    command: &PreparedProcessCommand,
    on_exit: impl FnOnce(&ProcessExitReport) + Send + 'static,
) -> std::io::Result<WatchedProcess> {
    spawn_watched_process_inner(
        command,
        &[],
        &[],
        None,
        Some(Box::new(on_exit)),
        true,
        None,
        OutputCapture::StderrStart,
    )
}

/// Like [`spawn_watched_process`] but sets `environment` on the child only
/// (the parent environment is untouched). For launches that must redirect an
/// emulator's profile directory, such as a per-launch cheat runtime.
pub(crate) fn spawn_watched_process_with_environment(
    command: &PreparedProcessCommand,
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
) -> std::io::Result<WatchedProcess> {
    spawn_watched_process_inner(
        command,
        environment,
        &[],
        None,
        None,
        false,
        None,
        OutputCapture::StderrStart,
    )
}

/// Opt-in preservation workspace seam. Legacy callers retain their exact
/// command/env/cwd behavior. The lifecycle callback is owned by the watcher,
/// not the GUI's selected game, so switching selection cannot delete a live
/// launch's media. The child inherits the workspace lease across exec.
#[cfg(target_os = "linux")]
pub(crate) fn spawn_watched_process_isolated(
    command: &PreparedProcessCommand,
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
    lease: &std::fs::File,
    on_start: impl FnOnce(u32) + 'static,
    on_exit: impl FnOnce(&ProcessExitReport) + Send + 'static,
) -> std::io::Result<WatchedProcess> {
    use std::os::fd::AsRawFd;
    spawn_watched_process_inner(
        command,
        environment,
        &[lease.as_raw_fd()],
        Some(Box::new(on_start)),
        Some(Box::new(on_exit)),
        false,
        None,
        OutputCapture::StderrStart,
    )
}

/// Pin a validated native ELF descriptor while retaining the original argv[0]
/// for emulator resource discovery. The caller holds the descriptor through exec.
#[cfg(target_os = "linux")]
pub(crate) fn spawn_watched_process_private_pinned(
    command: &PreparedProcessCommand,
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
    executable: &std::fs::File,
    on_exit: impl FnOnce(&ProcessExitReport) + Send + 'static,
) -> std::io::Result<WatchedProcess> {
    use std::os::fd::AsRawFd;
    spawn_watched_process_inner(
        command,
        environment,
        &[],
        None,
        Some(Box::new(on_exit)),
        true,
        Some(executable.as_raw_fd()),
        OutputCapture::StderrStart,
    )
}

type ExitCallback = Box<dyn FnOnce(&ProcessExitReport) + Send>;

/// Opt-in descriptor-bound assets. The caller retains the files through spawn
/// and the callback retains their workspace until the watched child exits.
/// Descriptor inheritance changes only in the child; unrelated launches keep
/// their existing environment, stdio and descriptor behavior.
#[cfg(target_os = "linux")]
pub(crate) fn spawn_watched_process_with_assets(
    command: &PreparedProcessCommand,
    files: &[&std::fs::File],
    on_exit: impl FnOnce(&ProcessExitReport) + Send + 'static,
) -> std::io::Result<WatchedProcess> {
    use std::os::fd::AsRawFd;
    let fds: Vec<_> = files.iter().map(|file| file.as_raw_fd()).collect();
    if fds.iter().any(|fd| *fd < 3) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "launch assets must be above stdin/stdout/stderr",
        ));
    }
    spawn_watched_process_inner(
        command,
        &[],
        &fds,
        None,
        Some(Box::new(on_exit)),
        false,
        None,
        OutputCapture::StderrStart,
    )
}

/// Native SRAM observation owns only child environment, selected descriptors
/// and completion callbacks; the canonical watcher still owns process lifetime.
#[cfg(target_os = "linux")]
pub(crate) fn spawn_watched_process_observed(
    command: &PreparedProcessCommand,
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
    files: &[&std::fs::File],
    on_start: impl FnOnce(u32) + 'static,
    on_exit: impl FnOnce(&ProcessExitReport) + Send + 'static,
    capture: OutputCapture,
) -> std::io::Result<WatchedProcess> {
    use std::os::fd::AsRawFd;
    let fds: Vec<_> = files.iter().map(|file| file.as_raw_fd()).collect();
    if fds.iter().any(|fd| *fd < 3) {
        return Err(std::io::Error::other("Invalid observation descriptor"));
    }
    spawn_watched_process_inner(
        command,
        environment,
        &fds,
        Some(Box::new(on_start)),
        Some(Box::new(on_exit)),
        false,
        None,
        capture,
    )
}

/// The caller's environment with a separate copy's own-folder values LAST, so
/// they win (the child's `envs` keeps the last value of a name): a caller that
/// passes `HOME` or an XDG folder itself cannot undo the separation.
fn with_own_folder(
    caller: &[(std::ffi::OsString, std::ffi::OsString)],
    own_folder: Vec<(std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
    caller.iter().cloned().chain(own_folder).collect()
}

#[cfg(test)]
mod own_folder_tests {
    use super::with_own_folder;
    use std::ffi::OsString;

    #[test]
    fn a_caller_that_passes_home_cannot_undo_the_separation() {
        let pair = |k: &str, v: &str| (OsString::from(k), OsString::from(v));
        let merged = with_own_folder(
            &[pair("HOME", "/ordinary"), pair("OTHER", "x")],
            vec![pair("HOME", "/own")],
        );
        let last = |k: &str| {
            merged
                .iter()
                .rev()
                .find(|(key, _)| key == k)
                .unwrap()
                .1
                .clone()
        };
        assert_eq!(last("HOME"), OsString::from("/own"));
        assert_eq!(last("OTHER"), OsString::from("x"));
        // Nothing to add: the caller's environment is unchanged.
        assert_eq!(with_own_folder(&merged, Vec::new()), merged);
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_watched_process_inner(
    command: &PreparedProcessCommand,
    environment: &[(std::ffi::OsString, std::ffi::OsString)],
    inherited_files: &[i32],
    on_start: Option<Box<dyn FnOnce(u32)>>,
    on_exit: Option<ExitCallback>,
    close_inherited_fds: bool,
    pinned_executable: Option<i32>,
    capture: OutputCapture,
) -> std::io::Result<WatchedProcess> {
    // The executable must already be an absolute path. A bare name or a
    // relative path would make `execvp` repeat a `PATH`/working-directory
    // search under rules nobody here checked, so the file that was inspected
    // need not be the file that starts (Night Watch S05-01). A pinned
    // executable is addressed through `/proc/self/fd` and only keeps the
    // original path as `argv[0]`, so it is exempt.
    if pinned_executable.is_none() && !command.executable.is_absolute() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!(
                "refusing to start a non-absolute executable path: {}",
                command.executable.display()
            ),
        ));
    }
    // R4, the one common start: a copy installed beside with its OWN settings
    // and saves starts in its own folder (HOME and the XDG folders), whoever
    // starts it (Play, "open the emulator once", any setup); if that folder
    // is missing or unsafe, nothing starts. Any other program is unchanged.
    let own_folder = if pinned_executable.is_none() {
        crate::managed_emulator_install::beside::separate_start_environment(&command.executable)
            .map_err(std::io::Error::other)?
    } else {
        Vec::new()
    };
    let environment = with_own_folder(environment, own_folder);
    let environment = environment.as_slice();
    // The read end of the shared output pipe of a diagnostic capture. Set
    // (and reset) by each spawn attempt below, so a retried spawn can never
    // read an earlier attempt's pipe.
    let mut shared_output: Option<std::io::PipeReader> = None;
    // Whoever set a gate gets to finish its work before the process exists
    // (Blue reads the game's saves here, while nothing can have changed them).
    let gate_token = super::process_log::before_start(&command.executable, &command.arguments);
    // Each test-only ETXTBSY retry needs a fresh command and ownership
    // channel, so a failed exec's descriptor can never name a later child.
    let (mut child, stop_identity) = spawn_child(|| {
        #[cfg(target_os = "linux")]
        let mut process = if let Some(fd) = pinned_executable {
            use std::os::unix::process::CommandExt;
            let mut process = Command::new(format!("/proc/self/fd/{fd}"));
            process.arg0(&command.executable);
            process
        } else {
            Command::new(&command.executable)
        };
        #[cfg(not(target_os = "linux"))]
        let mut process = {
            let _ = pinned_executable;
            Command::new(&command.executable)
        };
        process.args(&command.arguments);
        if close_inherited_fds {
            process.env_clear();
        }
        process.envs(environment.iter().map(|(key, value)| (key, value)));
        let channel = capture == OutputCapture::CommandChannel;
        process.stdin(if channel {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        shared_output = None;
        match (capture == OutputCapture::Diagnostic)
            .then(shared_output_pipe)
            .flatten()
        {
            Some((reader, for_stdout, for_stderr)) => {
                // The command owns both write ends and drops them when it
                // goes out of scope at the end of this attempt, so the
                // reader sees end-of-file once the child (and anything it
                // handed its output to) has finished.
                process.stdout(for_stdout);
                process.stderr(for_stderr);
                survive_a_lost_reader(&mut process);
                shared_output = Some(reader);
            }
            None if channel => {
                process.stdout(Stdio::piped());
                process.stderr(Stdio::piped());
                survive_a_lost_reader(&mut process);
            }
            None => {
                process.stdout(Stdio::null());
                process.stderr(Stdio::piped());
            }
        }
        if let Some(working_directory) = &command.working_directory {
            process.current_dir(working_directory);
        }
        #[cfg(target_os = "linux")]
        if !inherited_files.is_empty() {
            use std::os::unix::process::CommandExt;
            let fds = inherited_files.to_vec();
            // SAFETY: only async-signal-safe fcntl is called after fork. The
            // caller keeps this fd alive through spawn; CLOEXEC changes only in
            // the child, never in another thread/the parent environment.
            unsafe {
                process.pre_exec(move || {
                    for fd in &fds {
                        if libc::fcntl(*fd, libc::F_SETFD, 0) < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = inherited_files;
        #[cfg(target_os = "linux")]
        if close_inherited_fds {
            use std::os::unix::process::CommandExt;
            // SAFETY: close_range is one async-signal-safe syscall. It only
            // marks descriptors 3.. close-on-exec in the child after fork.
            // It runs before the ownership hook registered below, whose own
            // socket is sent to the parent before exec and needs no
            // inheritance.
            unsafe {
                process.pre_exec(|| {
                    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 4;
                    if libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, CLOSE_RANGE_CLOEXEC)
                        != 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        spawn_with_owned_identity(&mut process)
    })?;
    let pid = child.id();
    // Noted for every route, so a caller that only knows "a launch is in
    // progress" can learn the real process and how it ended.
    let log_sequence =
        super::process_log::record_start(pid, &command.executable, &command.arguments, gate_token);
    if let Some(on_start) = on_start {
        on_start(pid);
    }
    let stderr = child.stderr.take();
    let mut switch_lines = None;
    let command_channel = match (child.stdin.take(), child.stdout.take()) {
        (Some(stdin), Some(stdout)) => {
            let (to, switches) = mpsc::sync_channel(256);
            switch_lines = Some(to);
            Some(CommandChannel {
                stdin,
                stdout,
                switches,
            })
        }
        _ => None,
    };

    let (sender, receiver) = mpsc::channel();
    let spawned_arguments = command.arguments.clone();
    thread::spawn(move || {
        let stderr_bytes = match shared_output {
            Some(output) => read_start_and_end(
                // Notices page turns of a Sega Pico book; the output is
                // captured unchanged.
                crate::pico_storyware::live::follow(output, &spawned_arguments),
                PROCESS_STDERR_CAPTURE_LIMIT,
                DIAGNOSTIC_TAIL_CAPTURE_LIMIT,
            ),
            None => match (stderr, switch_lines) {
                (Some(inner), Some(to)) => read_start_and_end(
                    SwitchLines {
                        inner,
                        line: Vec::new(),
                        to,
                    },
                    PROCESS_STDERR_CAPTURE_LIMIT,
                    DIAGNOSTIC_TAIL_CAPTURE_LIMIT,
                ),
                (stderr, _) => stderr.map(read_bounded_stderr).unwrap_or_default(),
            },
        };
        let cut = stderr_bytes.len() >= PROCESS_STDERR_CAPTURE_LIMIT;
        let stderr_bytes =
            super::amiberry_kickstarts::without_paths(stderr_bytes, &spawned_arguments, cut);
        let status = child.wait();
        super::process_log::record_exit(log_sequence, &status);
        let report = ProcessExitReport {
            status,
            stderr: stderr_bytes,
        };
        if let Some(on_exit) = on_exit {
            on_exit(&report);
        }
        let _ = sender.send(report);
    });

    Ok(WatchedProcess {
        pid,
        receiver,
        exit_report: None,
        stop_identity,
        stop_signals_sent: 0,
        command_channel,
    })
}

#[cfg(not(target_os = "linux"))]
fn spawn_with_owned_identity(
    command: &mut Command,
) -> std::io::Result<(Child, OwnedChildIdentity)> {
    Ok((command.spawn()?, OwnedChildIdentity::UnsupportedPlatform))
}

/// Capture ownership before exec, without looking up a child by PID in the
/// parent. In particular, this remains safe if SIGCHLD is ignored or another
/// library reaps a child prematurely. SCM_RIGHTS transfers the child's own
/// pidfd through a private, CLOEXEC socket pair; no emulator inherits it.
/// Capture failure disables stopping, not an otherwise valid launch.
#[cfg(target_os = "linux")]
fn spawn_with_owned_identity(
    command: &mut Command,
) -> std::io::Result<(Child, OwnedChildIdentity)> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::net::UnixDatagram;
    use std::os::unix::process::CommandExt;

    // Command installs stdin/stdout/stderr before pre_exec. If the parent's
    // stdio is closed, socketpair can otherwise allocate 0, 1 or 2 and those
    // sockets would be replaced by that setup. Keep both strictly above 2.
    let above_stdio = |socket: OwnedFd| -> std::io::Result<OwnedFd> {
        if socket.as_raw_fd() >= 3 {
            return Ok(socket);
        }
        // SAFETY: socket remains owned through the duplication. The new fd
        // is uniquely owned and CLOEXEC, like the original private socket.
        let fd = unsafe { libc::fcntl(socket.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    };
    let channels = UnixDatagram::pair()
        .and_then(|(parent, child)| Ok((above_stdio(parent.into())?, above_stdio(child.into())?)));
    let (parent, child_channel) = match channels {
        Ok(pair) => pair,
        Err(error) => {
            return Ok((
                command.spawn()?,
                OwnedChildIdentity::Unavailable {
                    operation: "ownership socket pair above stdio",
                    raw_os_error: error.raw_os_error(),
                },
            ));
        }
    };
    let parent_fd = parent.as_raw_fd();
    let child_fd = child_channel.as_raw_fd();
    // SAFETY: all post-fork operations below are direct syscalls, use only
    // initialized stack storage, and allocate or lock nothing. The socket
    // pair stays alive in the parent through spawn. No parent fd flags or
    // signal dispositions are changed. Existing lease pre_exec runs first.
    unsafe {
        command.pre_exec(move || {
            // pre_exec selects std's fork path. When the parent's stdio is
            // closed, a null/pipe source can already be fd 0, 1 or 2: dup2
            // of a descriptor onto itself does not clear CLOEXEC. Preserve
            // the explicitly configured stdio through exec in that case.
            for stdio in 0..=2 {
                let flags = libc::fcntl(stdio, libc::F_GETFD);
                if flags < 0 || libc::fcntl(stdio, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            libc::close(parent_fd);
            let pidfd = libc::syscall(libc::SYS_pidfd_open, libc::getpid(), 0u32) as i32;
            let mut error = if pidfd < 0 {
                *libc::__errno_location()
            } else {
                0
            };
            let mut data = libc::iovec {
                iov_base: std::ptr::addr_of_mut!(error).cast(),
                iov_len: std::mem::size_of::<i32>(),
            };
            // usize storage supplies cmsghdr alignment on 32/64-bit Linux.
            let mut control = [0usize; 4];
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &mut data;
            message.msg_iovlen = 1;
            if pidfd >= 0 {
                message.msg_control = control.as_mut_ptr().cast();
                message.msg_controllen =
                    libc::CMSG_SPACE(std::mem::size_of::<i32>() as u32) as usize;
                let header = libc::CMSG_FIRSTHDR(&message);
                (*header).cmsg_level = libc::SOL_SOCKET;
                (*header).cmsg_type = libc::SCM_RIGHTS;
                (*header).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<i32>() as u32) as usize;
                libc::CMSG_DATA(header).cast::<i32>().write(pidfd);
            }
            while libc::sendmsg(child_fd, &message, libc::MSG_NOSIGNAL) < 0 {
                if *libc::__errno_location() != libc::EINTR {
                    break;
                }
            }
            if pidfd >= 0 {
                libc::close(pidfd);
            }
            libc::close(child_fd);
            Ok(())
        });
    }
    let child = command.spawn()?;
    drop(child_channel);
    let mut error = 0i32;
    let mut data = libc::iovec {
        iov_base: std::ptr::addr_of_mut!(error).cast(),
        iov_len: std::mem::size_of::<i32>(),
    };
    let mut control = [0usize; 4];
    // SAFETY: msghdr's zero representation is valid; pointers below refer
    // to live, correctly aligned stack buffers throughout recvmsg/parsing.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut data;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = std::mem::size_of_val(&control);
    let received = unsafe {
        libc::recvmsg(
            parent.as_raw_fd(),
            &mut message,
            libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
        )
    };
    let identity = if received < 0 {
        OwnedChildIdentity::Unavailable {
            operation: "ownership descriptor transfer",
            raw_os_error: std::io::Error::last_os_error().raw_os_error(),
        }
    } else {
        // Only our pre_exec sends to this socket, and sends exactly one fd.
        // Own any received fd immediately, including malformed/truncated
        // messages, so every refusal closes it instead of leaking it.
        let header = unsafe { libc::CMSG_FIRSTHDR(&message) };
        let descriptor = if !header.is_null()
            && unsafe {
                (*header).cmsg_level == libc::SOL_SOCKET
                    && (*header).cmsg_type == libc::SCM_RIGHTS
                    && (*header).cmsg_len
                        == libc::CMSG_LEN(std::mem::size_of::<i32>() as u32) as usize
            } {
            Some(unsafe { OwnedFd::from_raw_fd(libc::CMSG_DATA(header).cast::<i32>().read()) })
        } else {
            None
        };
        if received != std::mem::size_of::<i32>() as isize
            || message.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) != 0
        {
            OwnedChildIdentity::Unavailable {
                operation: "ownership transfer protocol",
                raw_os_error: Some(libc::EPROTO),
            }
        } else if error != 0 {
            OwnedChildIdentity::Unavailable {
                operation: "child pidfd_open",
                raw_os_error: Some(error),
            }
        } else if let Some(descriptor) = descriptor {
            // recvmsg can also allocate 0/1/2 when parent stdio is closed.
            // Keep the ownership capability private even if the caller
            // subsequently reopens or restores its standard descriptors.
            match above_stdio(descriptor) {
                Ok(descriptor) => OwnedChildIdentity::ProcessFd(descriptor),
                Err(error) => OwnedChildIdentity::Unavailable {
                    operation: "ownership descriptor above stdio",
                    raw_os_error: error.raw_os_error(),
                },
            }
        } else {
            OwnedChildIdentity::Unavailable {
                operation: "missing ownership descriptor",
                raw_os_error: Some(libc::EPROTO),
            }
        }
    };
    Ok((child, identity))
}

/// Production spawn: exactly one `Command::spawn`, no retry, no other
/// behaviour. This is the only spawn path any shipped binary ever compiles.
#[cfg(not(test))]
#[inline]
fn spawn_child(
    mut spawn: impl FnMut() -> std::io::Result<(Child, OwnedChildIdentity)>,
) -> std::io::Result<(Child, OwnedChildIdentity)> {
    spawn()
}

/// Test-build-only spawn: identical to the production path except it retries
/// a handful of times, with a short back-off, on Linux `ETXTBSY` ("Text
/// file busy").
///
/// This exists purely for this crate's own `launch::*_execution` unit
/// tests. Each of those writes a tiny fake executable script into a
/// temporary fixture directory and then immediately spawns it; under the
/// full `cargo test` suite at high parallelism, another test thread's
/// `fork`/`posix_spawn` can transiently hold a dup'd write descriptor to a
/// *sibling* freshly-written script at the instant this thread `execve`s
/// its own, which the kernel reports as `ETXTBSY`. It is always transient -
/// the descriptor is `O_CLOEXEC` and closes as soon as that other child
/// finishes its own `execve` - so a bounded retry clears it. `#[cfg(test)]`
/// keeps this entirely out of every non-test build: production launch
/// behaviour is byte-for-byte the `#[cfg(not(test))]` function above.
#[cfg(test)]
fn spawn_child(
    mut spawn: impl FnMut() -> std::io::Result<(Child, OwnedChildIdentity)>,
) -> std::io::Result<(Child, OwnedChildIdentity)> {
    const MAX_ATTEMPTS: u32 = 10;
    let mut attempt = 0;
    loop {
        match spawn() {
            Err(error)
                if attempt + 1 < MAX_ATTEMPTS && error.raw_os_error() == Some(libc::ETXTBSY) =>
            {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(5 * u64::from(attempt)));
            }
            result => return result,
        }
    }
}

/// Makes the child ignore SIGPIPE, so that losing the reader of its
/// output cannot kill it.
///
/// A diagnostic capture gives the emulator one pipe for everything it
/// prints, and the only reader is this process. If EmuWiz exits, crashes
/// or is killed while the game is still running, the emulator's next write
/// to that pipe would raise SIGPIPE, whose default action is to kill it.
/// RetroArch with `--verbose` prints a line as it quits, before it writes
/// the game's battery save: it was killed there and the save was never
/// written (measured with RetroArch 1.21.0; without `--verbose` it prints
/// nothing at that point, which is why this was not seen before). With the
/// signal ignored the write just fails and the emulator carries on, exits
/// normally and saves.
///
/// This changes one thing in the launched process and nothing else: its
/// own answer to that one signal, for that run. No emulator setting is
/// touched. Anything the emulator itself starts inherits it. `std` puts
/// SIGPIPE back to its default in a child before these hooks run, and an
/// ignored signal stays ignored across `exec`, so the hook is what the
/// emulator starts with. It cannot fail the launch: if the call were
/// refused the launch goes ahead as it would have without it.
#[cfg(unix)]
fn survive_a_lost_reader(process: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: `signal` is async-signal-safe and is the only call made
    // between fork and exec here. It changes the child's own disposition
    // for one signal and touches nothing shared with the parent.
    unsafe {
        process.pre_exec(|| {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn survive_a_lost_reader(_process: &mut Command) {}

/// One pipe whose write end is duplicated for a child's standard output
/// and standard error. `None` when the operating system refuses; the caller
/// then falls back to the plain capture rather than fail a launch over a
/// diagnostic.
fn shared_output_pipe() -> Option<(
    std::io::PipeReader,
    std::io::PipeWriter,
    std::io::PipeWriter,
)> {
    let (reader, writer) = std::io::pipe().ok()?;
    let second = writer.try_clone().ok()?;
    Some((reader, writer, second))
}

/// Read `output` to its end, keeping at most `start_limit` bytes from the
/// start and `end_limit` bytes from the end. Memory use is bounded by those
/// two limits plus one small read buffer, however much is written.
///
/// When everything fits, the result is the output unchanged. When bytes had
/// to be left out, the kept start is cut back to its last complete line, the
/// kept end starts at its first complete line, and one marker line between
/// them states how many bytes are missing, so a reader of the result never
/// sees half a line presented as a line.
pub fn read_start_and_end(mut output: impl Read, start_limit: usize, end_limit: usize) -> Vec<u8> {
    let mut start: Vec<u8> = Vec::new();
    let mut end: std::collections::VecDeque<u8> = std::collections::VecDeque::new();
    let mut omitted: u64 = 0;
    let mut chunk = [0u8; 8192];
    loop {
        let read = match output.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let mut bytes = &chunk[..read];
        if start.len() < start_limit {
            let take = (start_limit - start.len()).min(bytes.len());
            start.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
        }
        if bytes.is_empty() {
            continue;
        }
        if end_limit == 0 {
            omitted += bytes.len() as u64;
            continue;
        }
        if bytes.len() >= end_limit {
            omitted += (end.len() + bytes.len() - end_limit) as u64;
            end.clear();
            end.extend(&bytes[bytes.len() - end_limit..]);
        } else {
            let overflow = (end.len() + bytes.len()).saturating_sub(end_limit);
            omitted += overflow as u64;
            end.drain(..overflow);
            end.extend(bytes);
        }
    }
    if omitted == 0 {
        // Nothing was left out: start and end are contiguous.
        start.extend(end);
        return start;
    }
    let start_keep = start
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |index| index + 1);
    omitted += (start.len() - start_keep) as u64;
    start.truncate(start_keep);
    let end: Vec<u8> = end.into();
    let end_skip = end
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(end.len(), |index| index + 1);
    omitted += end_skip as u64;
    start.extend_from_slice(
        format!("{OUTPUT_OMITTED_MARKER_PREFIX}{omitted}{OUTPUT_OMITTED_MARKER_SUFFIX}\n")
            .as_bytes(),
    );
    start.extend_from_slice(&end[end_skip..]);
    start
}

pub fn read_bounded_stderr(mut stderr: impl Read) -> Vec<u8> {
    let mut buffer = vec![0u8; PROCESS_STDERR_CAPTURE_LIMIT];
    let mut filled = 0usize;
    while filled < buffer.len() {
        match stderr.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(_) => break,
        }
    }
    buffer.truncate(filled);
    // Drain and discard anything past the cap, so a chatty process still
    // exits cleanly (an unread, full pipe can otherwise block the child on
    // write) without this module ever retaining more than the bound.
    let mut discard = [0u8; 4096];
    while matches!(stderr.read(&mut discard), Ok(read) if read > 0) {}
    buffer
}

#[cfg(test)]
mod open_regular_tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::mpsc;
    use std::time::Duration;

    fn mkfifo(path: &Path) {
        let status = Command::new("mkfifo").arg(path).status().unwrap();
        assert!(status.success(), "mkfifo is needed for this fixture");
    }

    /// Runs `work` on a thread and fails (instead of hanging the suite) if it
    /// does not finish promptly.
    fn within<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(work());
        });
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("the open blocked")
    }

    #[test]
    fn a_plain_open_of_a_fifo_blocks_which_is_why_the_helper_exists() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        mkfifo(&fifo);
        let (sender, receiver) = mpsc::channel();
        let path = fifo.clone();
        let blocked = thread::spawn(move || {
            let _ = fs::File::open(&path);
            let _ = sender.send(());
        });
        assert!(
            receiver.recv_timeout(Duration::from_millis(400)).is_err(),
            "File::open on a FIFO with no writer should be waiting"
        );
        // Release it: opening the write end completes the blocked read open.
        let _writer = fs::OpenOptions::new().write(true).open(&fifo).unwrap();
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("released");
        blocked.join().unwrap();
    }

    #[test]
    fn a_fifo_is_refused_at_once_and_never_waited_on() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        mkfifo(&fifo);
        let error = within(move || open_regular_file_nonblocking(&fifo).unwrap_err());
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn links_directories_and_devices_are_refused_and_nothing_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.bin");
        fs::write(&real, b"payload").unwrap();
        let link = dir.path().join("link.bin");
        symlink(&real, &link).unwrap();
        assert!(open_regular_file_nonblocking(&link).is_err());
        assert!(open_regular_file_nonblocking(dir.path()).is_err());
        assert!(open_regular_file_nonblocking(Path::new("/dev/null")).is_err());
        assert!(open_regular_file_nonblocking(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn a_regular_file_opens_and_reads_normally() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.bin");
        fs::write(&real, b"payload").unwrap();
        let mut text = String::new();
        open_regular_file_nonblocking(&real)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "payload");
    }
}

#[cfg(all(test, unix))]
mod captured_identity_ctime_tests {
    use super::*;
    use std::io::Write as _;

    fn capture(path: &Path) -> CapturedFileIdentity {
        CapturedFileIdentity::capture(&fs::symlink_metadata(path).unwrap())
    }

    /// An ordinary unchanged game or emulator keeps its identity: opening,
    /// reading and re-stating it never moves ctime, so Play is not refused.
    #[test]
    fn an_unchanged_file_keeps_its_identity_when_read_and_reopened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.bin");
        fs::write(&path, b"cartridge bytes").unwrap();
        let checked = capture(&path);
        assert!(checked.changed.is_some());
        let mut bytes = Vec::new();
        fs::File::open(&path)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        drop(fs::File::open(&path).unwrap());
        assert_eq!(capture(&path), checked);
    }

    /// A same-size replacement with the original mtime, renamed over the
    /// checked file, is a different identity (by inode here: the
    /// replacement was created while the original still held its inode;
    /// the ctime-only case is pinned by the forged-metadata tests in
    /// `azahar_homebrew` and `game_identity`).
    #[test]
    fn a_same_size_replacement_with_the_old_mtime_is_a_different_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("emulator");
        fs::write(&path, b"original!").unwrap();
        let checked = capture(&path);
        let staged = dir.path().join("emulator.new");
        let mut file = fs::File::create(&staged).unwrap();
        file.write_all(b"replaced!").unwrap();
        file.set_modified(checked.modified.unwrap()).unwrap();
        drop(file);
        fs::rename(&staged, &path).unwrap();
        let now = capture(&path);
        assert_eq!((now.size, now.modified), (checked.size, checked.modified));
        assert_ne!(now.inode, checked.inode);
        assert_ne!(now, checked);
    }
}

#[cfg(test)]
#[path = "process_spawn/capture_tests.rs"]
mod capture_tests;

#[cfg(all(test, target_os = "linux"))]
#[path = "process_spawn/second_stop_tests.rs"]
mod second_stop_tests;

#[cfg(all(test, unix))]
mod crash_words_tests {
    use super::crash_words;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    #[test]
    fn a_fault_signal_or_the_sandbox_code_for_one_is_a_crash() {
        // Raw wait statuses: a signal is the low bits, an exit code the high byte.
        let aborted = ExitStatus::from_raw(libc::SIGABRT);
        assert!(crash_words(&aborted).unwrap().contains("aborted"));
        let dumped = ExitStatus::from_raw(libc::SIGSEGV | 0x80);
        let words = crash_words(&dumped).unwrap();
        assert!(
            words.contains("memory fault") && words.contains("core file"),
            "{words}"
        );
        // Flatpak / bwrap report 128 + the signal as an ordinary exit code.
        assert!(crash_words(&ExitStatus::from_raw(134 << 8)).is_some());
        assert!(crash_words(&ExitStatus::from_raw(139 << 8)).is_some());
    }

    #[test]
    fn a_normal_close_a_plain_failing_code_or_a_stop_is_not_a_crash() {
        assert_eq!(crash_words(&ExitStatus::from_raw(0)), None);
        // Some emulators end a normal session with a failing status.
        assert_eq!(crash_words(&ExitStatus::from_raw(1 << 8)), None);
        assert_eq!(crash_words(&ExitStatus::from_raw(2 << 8)), None);
        // Closed by the player, the system or EmuWiz.
        assert_eq!(crash_words(&ExitStatus::from_raw(libc::SIGTERM)), None);
        assert_eq!(crash_words(&ExitStatus::from_raw(libc::SIGINT)), None);
        assert_eq!(crash_words(&ExitStatus::from_raw(libc::SIGKILL)), None);
        assert_eq!(crash_words(&ExitStatus::from_raw(libc::SIGHUP)), None);
    }
}
