//! A Cheat Finder session with a standalone emulator (not RetroArch).
//!
//! One session type for every standalone emulator: PCSX2 over PINE, xemu
//! over QMP, and whatever comes next. The emulator-specific part is a
//! [`StandaloneEmulator`]: it writes the emulator's own settings into the
//! session's scratch folder, names its sockets there, and connects a
//! [`MemoryBackend`] that has verified the running game. This type owns the
//! rest and is the same for all of them:
//!
//! - the scratch folder (created here, discarded at close);
//! - the child: its own process group, a fixed environment with nothing
//!   inherited except the display and sound session, output to a log in
//!   scratch, stopped with the parent;
//! - close: ask politely through the emulator's own interface, wait, then
//!   stop **only this session's own child**, then discard scratch.
//!
//! Every socket an emulator names must be inside the scratch folder, or
//! the session does not start: nothing listens on the network or in a
//! folder another program could reach first.

use std::ffi::OsString;
use std::fs::File;
use std::os::unix::process::CommandExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use archivefs_memscan::MemoryBackend;

use super::scratch_cleanup::{Discard, ScratchFolder};

pub mod flatpak;
pub mod run;

/// The emulator's output, inside scratch.
pub const LOG_NAME: &str = "emulator.log";
/// How long an emulator may take to start a game and answer.
pub const CONNECT_WAIT: Duration = Duration::from_secs(60);
/// How long a polite quit may take before the child is told to stop.
pub const QUIT_WAIT: Duration = Duration::from_secs(5);
/// How long a told-to-stop child may take before it is killed.
pub const TERM_WAIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(50);

/// Set by Stop, closing the app and Ctrl+C while a start is going on: the
/// start then ends at once and clears its folder. One session starts at a time.
static START_CANCEL: AtomicBool = AtomicBool::new(false);
static START_STATUS: Mutex<Option<StartStatus>> = Mutex::new(None);

/// What a start that has not finished is waiting for, and for how long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartStatus {
    pub text: String,
    pub waited: Duration,
}

/// Asks the start that is going on to end now. Safe in a signal handler.
pub fn cancel_start() {
    START_CANCEL.store(true, Ordering::SeqCst);
}

/// Says what a start is busy with before it waits for the emulator (`None`
/// clears it).
pub fn note_start(text: Option<&str>) {
    set_start_status(
        &START_STATUS,
        text.map(|text| StartStatus {
            text: text.to_string(),
            waited: Duration::ZERO,
        }),
    );
}

/// Forgets an earlier Stop. Called just before a new session's lane is made.
pub fn clear_cancel() {
    START_CANCEL.store(false, Ordering::SeqCst);
}

/// The start's latest "not yet", for the page and the command line.
pub fn start_status() -> Option<StartStatus> {
    START_STATUS.lock().ok().and_then(|s| s.clone())
}

fn set_start_status(slot: &Mutex<Option<StartStatus>>, status: Option<StartStatus>) {
    if let Ok(mut slot) = slot.lock() {
        *slot = status;
    }
}

/// Where a start listens for Stop and says what it waits for. The program's
/// own start uses the two statics above; tests use their own.
pub(crate) struct StartControl<'a> {
    pub cancel: &'a AtomicBool,
    pub status: &'a Mutex<Option<StartStatus>>,
}

/// How to start the emulator. Built by [`StandaloneEmulator::prepare`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: PathBuf,
    pub arguments: Vec<OsString>,
    /// Set on top of [`Environment`]; may replace any of its values.
    pub environment: Vec<(OsString, OsString)>,
    /// Every socket the emulator will open. Each must be inside scratch.
    pub sockets: Vec<PathBuf>,
    /// A proof to run before the emulator starts, when the launch needs
    /// one (every Flatpak launch does: [`flatpak::FlatpakApp::plan`]).
    pub preflight: Option<Preflight>,
}

/// A check run with the launch's own program and environment before the
/// emulator is started. The session starts nothing unless it exits
/// successfully having printed exactly `expect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preflight {
    pub arguments: Vec<OsString>,
    pub expect: String,
}

/// How long a preflight may take.
pub const PREFLIGHT_WAIT: Duration = Duration::from_secs(60);

/// Runs `preflight` to its end, or stops it after [`PREFLIGHT_WAIT`].
pub(crate) fn proven(
    program: &Path,
    preflight: &Preflight,
    environment: &[(OsString, OsString)],
    root: &Path,
) -> Result<(), String> {
    use std::io::Read as _;
    let refused = |why: &str| {
        Err(format!(
            "the emulator was not started: its own profile could not be proven to be the \
             session's ({why})"
        ))
    };
    let mut command = Command::new(program);
    command
        .args(&preflight.arguments)
        .env_clear()
        .envs(environment.iter().cloned())
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    // SAFETY: prctl is async-signal-safe; the hook touches nothing else.
    unsafe {
        command.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let Ok(mut child) = command.spawn() else {
        return refused("the check could not be started");
    };
    if !wait_for(&mut child, PREFLIGHT_WAIT) {
        stop(&mut child, TERM_WAIT);
        return refused("the check did not finish");
    }
    let mut said = String::new();
    if let Some(out) = child.stdout.as_mut() {
        // The expected answer is short; anything longer is not it.
        let _ = out.take(4096).read_to_string(&mut said);
    }
    match child.wait() {
        Ok(status) if status.success() && said == preflight.expect => Ok(()),
        _ => refused(match said.trim() {
            "not-scratch" => "its data folder is not the session's",
            "writable" => "a protected folder or save could be written",
            "input" => "an input device is visible",
            _ => "the check failed",
        }),
    }
}

/// Which saves a session starts with (owner 2026-12-04: the player's own
/// progress is the default; blank saves are only ever a choice).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveChoice {
    /// Disposable copies of the player's relevant memory cards and save
    /// states, made with [`bring_copy`]. The originals are only read.
    PlayersCopies,
    /// A fresh game: nothing of the player's is read at all.
    Fresh,
}

/// Largest save file copied into a session (a PlayStation 2 card is 8 to
/// 64 MiB; a save state a few tens).
pub const MAX_SAVE_COPY: u64 = 1024 * 1024 * 1024;

/// Copies the player's file `source` into the session folder as
/// `into/<name>`, and returns the copy's path. The one way a session
/// brings saves in, for every emulator.
///
/// The original is opened read-only without following a link and must be
/// a plain file that does not change while it is read. The copy is a new
/// file (never replaces one), readable and writable by the owner only.
pub fn bring_copy(source: &Path, into: &Path, name: &str) -> Result<PathBuf, String> {
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    if name.is_empty()
        || name.starts_with('.')
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        return Err(format!("{name:?} is not a plain file name"));
    }
    // The file's own name stays out of the words: it may name a licence.
    let told = |e: std::io::Error| format!("a file could not be copied ({})", e.kind());
    let mut original = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(source)
        .map_err(told)?;
    let before = original.metadata().map_err(told)?;
    if !before.is_file() {
        return Err("a file to copy is not a plain file".to_string());
    }
    if before.len() > MAX_SAVE_COPY {
        return Err("a file to copy is larger than a session copies".to_string());
    }
    let destination = into.join(name);
    let mut copy = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&destination)
        .map_err(|e| format!("a copied file could not be written ({})", e.kind()))?;
    let copied = std::io::copy(&mut (&mut original).take(MAX_SAVE_COPY + 1), &mut copy)
        .and_then(|n| copy.flush().map(|()| n));
    let after = original.metadata();
    let same = matches!(&after, Ok(after) if after.len() == before.len()
        && after.mtime() == before.mtime()
        && after.mtime_nsec() == before.mtime_nsec()
        && after.ino() == before.ino());
    match copied {
        Ok(n) if n == before.len() && same => Ok(destination),
        other => {
            // Our own new file, in our own folder: an incomplete copy must
            // never be played from.
            drop(copy);
            let _ = std::fs::remove_file(&destination);
            Err(match other {
                Err(e) => told(e),
                Ok(_) => "a file changed while it was copied".to_string(),
            })
        }
    }
}

/// One save the session played on, and where the player's own is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    /// The copy in the session folder, as the game left it.
    pub session_file: PathBuf,
    /// The player's original. Never written by the session itself.
    pub original: PathBuf,
    /// For people, e.g. "Memory card 1".
    pub label: String,
    /// The emulator shut down in an orderly way before this was read: it
    /// left by itself (or when asked politely) and reported success.
    /// `false` when the session had to stop it, or it crashed: a save it was
    /// still writing may then be cut short and still look whole, so nothing
    /// is merged without the player.
    /// Set at close; an emulator's own list says `false`.
    pub left_by_itself: bool,
}

/// Puts one kept save back for the player. This is always an existing
/// verified save mechanism (backup first, checked, with Undo), handed in
/// by the caller: a session has no way of its own to write a player's
/// save.
pub type Keeper<'a> = &'a mut dyn FnMut(&Progress) -> Result<(), String>;

/// The emulator-specific part of a session.
pub trait StandaloneEmulator {
    type Backend: MemoryBackend;

    /// Writes the emulator's own settings into `scratch` and names its
    /// sockets there. Anything that protects the player's own data from
    /// the session (a scratch copy, a read-only option) belongs here.
    ///
    /// With [`SaveChoice::PlayersCopies`] it brings the player's relevant
    /// saves in with [`bring_copy`]; with [`SaveChoice::Fresh`] it reads
    /// none of them.
    fn prepare(
        &mut self,
        scratch: &Path,
        content: &Path,
        saves: SaveChoice,
    ) -> Result<LaunchPlan, String>;

    /// Called after the process has started, again and again until it
    /// succeeds or `deadline` passes. Must verify the running game before
    /// returning a backend. An `Err` means "not ready yet".
    fn connect(&mut self, scratch: &Path, deadline: Instant) -> Result<Self::Backend, String>;

    /// After a failed `connect`: the emulator can never become ready, so the
    /// start ends now, with this reason, instead of at the deadline.
    fn gave_up(&self) -> Option<String> {
        None
    }

    /// Lines the player must see with a started session (the page shows
    /// them; the command line prints them).
    fn start_notes(&self) -> Vec<String> {
        Vec::new()
    }

    /// A line added to every failed start: what the player can put right.
    fn failure_note(&self) -> Option<String> {
        None
    }

    /// The saves this session played on, each with the player's original
    /// it was copied from: what "keep the progress made in this session"
    /// would put back. Empty when the session has nothing to keep (a fresh
    /// game with no home for its saves, or an emulator that cannot say).
    fn progress(&mut self, _scratch: &Path) -> Vec<Progress> {
        Vec::new()
    }

    /// Called once the emulator has stopped, before the session folder goes.
    /// `ended`: the program really ended by itself after it was asked to
    /// (whatever its exit code), and was not stopped by EmuWiz. Whatever the
    /// emulator wants to take out of the session (a cache) it takes here.
    /// Nothing here can fail the close; what could not be done is returned
    /// as words, for the closing message.
    fn after_exit(&mut self, _scratch: &Path, _ended: bool) -> Vec<String> {
        Vec::new()
    }

    /// A polite quit through the emulator's own interface.
    fn ask_to_quit(&mut self, _backend: &mut Self::Backend) -> Result<(), String> {
        Ok(())
    }

    /// The emulator's own program name (as the kernel shows it), when the
    /// emulator shuts down in an orderly way on a termination request and
    /// runs below the process the session started (inside a sandbox, where a
    /// request to the sandbox itself would just kill it). The session then
    /// sends that one request to that process, which must be its own
    /// descendant, and waits.
    fn quits_when_asked_to_terminate(&self) -> Option<&'static str> {
        None
    }
}

/// The process ids below `root` whose program name is `name`. Read from
/// `/proc` now; a process that cannot be read is not one of them.
fn descendants_named(root: u32, name: &str) -> Vec<u32> {
    let parent_and_name = |pid: u32| -> Option<(u32, String)> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // "pid (comm) state ppid ...": comm may hold spaces and brackets.
        let (head, tail) = (stat.find('(')?, stat.rfind(')')?);
        let comm = stat.get(head + 1..tail)?.to_string();
        let ppid = stat
            .get(tail + 1..)?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()?;
        Some((ppid, comm))
    };
    let below = |mut pid: u32| {
        // A parent chain is short; the bound only stops a loop.
        for _ in 0..64 {
            match parent_and_name(pid) {
                Some((parent, _)) if parent == root => return true,
                Some((parent, _)) if parent > 1 => pid = parent,
                _ => return false,
            }
        }
        false
    };
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| parent_and_name(*pid).is_some_and(|(_, comm)| comm == name) && below(*pid))
        .collect()
}

/// Asks the emulator process `name` below this session's own child to
/// terminate (one request, which such an emulator answers with an orderly
/// shutdown). `Err` when no such process was found.
fn ask_descendant_to_terminate(child: &Child, name: &str) -> Result<(), String> {
    let found = descendants_named(child.id(), name);
    if found.is_empty() {
        return Err(format!("no {name} process was found in this session"));
    }
    for pid in found {
        // Looked at again right before: still that program, still ours.
        if descendants_named(child.id(), name).contains(&pid) {
            // SAFETY: a signal to a process id; no memory is involved.
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
    }
    Ok(())
}

/// Waits up to `wait` for the child to leave; says whether it left by itself
/// **and** reported success. A crash, a kill or an unreadable status is not
/// a clean exit.
/// Waits up to `wait` for the child to end; its exit status when it did.
fn left_in_time(child: &mut Child, wait: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Err(_) => return None,
            Ok(None) if Instant::now() >= deadline => return None,
            Ok(None) => std::thread::sleep(POLL),
        }
    }
}

#[allow(dead_code)]
fn left_cleanly(child: &mut Child, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Err(_) => return false,
            Ok(None) if Instant::now() >= deadline => return false,
            Ok(None) => std::thread::sleep(POLL),
        }
    }
}

/// The only environment the child gets besides the plan's own. Nothing
/// else is inherited. `HOME` and the XDG data folders are always scratch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Environment {
    pub display: Option<OsString>,
    /// Passed through only as an absolute path.
    pub xauthority: Option<OsString>,
    pub wayland_display: Option<OsString>,
    pub xdg_runtime_dir: Option<OsString>,
    pub pulse_server: Option<OsString>,
    pub lang: Option<OsString>,
    pub path: OsString,
}

impl Environment {
    /// The display and sound session of this process, and nothing else.
    pub fn from_process() -> Self {
        let get = std::env::var_os;
        Self {
            display: get("DISPLAY"),
            xauthority: get("XAUTHORITY"),
            wayland_display: get("WAYLAND_DISPLAY"),
            xdg_runtime_dir: get("XDG_RUNTIME_DIR"),
            pulse_server: get("PULSE_SERVER"),
            lang: get("LANG"),
            path: "/usr/local/bin:/usr/bin:/bin".into(),
        }
    }

    /// Exactly these pairs; absent values are left out.
    pub fn pairs(&self, scratch: &Path) -> Vec<(OsString, OsString)> {
        let own = |leaf: &str| Some(scratch.join(leaf).into_os_string());
        [
            ("DISPLAY", self.display.clone()),
            (
                "XAUTHORITY",
                self.xauthority
                    .clone()
                    .filter(|x| Path::new(x).is_absolute()),
            ),
            ("WAYLAND_DISPLAY", self.wayland_display.clone()),
            ("XDG_RUNTIME_DIR", self.xdg_runtime_dir.clone()),
            ("PULSE_SERVER", self.pulse_server.clone()),
            ("LANG", self.lang.clone()),
            ("PATH", Some(self.path.clone())),
            ("HOME", own("home")),
            ("XDG_CONFIG_HOME", own("config")),
            ("XDG_DATA_HOME", own("data")),
            ("XDG_CACHE_HOME", own("cache")),
        ]
        .into_iter()
        .filter_map(|(name, value)| Some((OsString::from(name), value?)))
        .collect()
    }
}

/// How a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closed {
    /// The emulator left by itself after the polite quit.
    pub quit_cleanly: bool,
    /// It had to be told to stop, or killed.
    pub forced: bool,
    pub scratch: Discard,
    /// What the emulator could not do at the end (for the closing message).
    pub notes: Vec<String>,
}

pub struct Waits {
    pub connect: Duration,
    pub quit: Duration,
    pub term: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            connect: CONNECT_WAIT,
            quit: QUIT_WAIT,
            term: TERM_WAIT,
        }
    }
}

/// This session's own child. Stopped when let go of, however that happens.
struct OwnChild {
    child: Child,
    term: Duration,
}

impl Drop for OwnChild {
    fn drop(&mut self) {
        stop(&mut self.child, self.term);
    }
}

pub struct StandaloneSession<E: StandaloneEmulator> {
    emulator: E,
    backend: E::Backend,
    child: OwnChild,
    scratch: ScratchFolder,
    waits: Waits,
}

/// True when `path` is inside `root` without stepping out of it.
fn inside(root: &Path, path: &Path) -> bool {
    path.is_absolute()
        && path != root
        && path.starts_with(root)
        && !path.components().any(|c| c == Component::ParentDir)
}

fn wait_for(child: &mut Child, wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return true,
            Ok(None) if Instant::now() >= deadline => return false,
            Ok(None) => std::thread::sleep(POLL),
        }
    }
}

/// Stops this session's own child: told to stop, then killed. Only ever
/// the `Child` this session spawned and still holds.
/// Lines of the emulator's own output a failed start shows.
const LAST_OUTPUT_LINES: usize = 20;

/// The end of the emulator's log, for a start that failed after it ran: its
/// last non-empty lines, each cut short, with anything that may be a
/// credential removed. The log is opened without following a link (the
/// emulator could have put one there). Empty when there is nothing to show.
fn last_output(root: &Path) -> String {
    use std::io::{Read as _, Seek as _, SeekFrom};
    use std::os::unix::fs::OpenOptionsExt as _;
    let Ok(mut file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join(LOG_NAME))
    else {
        return String::new();
    };
    let Ok(meta) = file.metadata() else {
        return String::new();
    };
    if !meta.is_file() {
        return String::new();
    }
    let from = meta.len().saturating_sub(64 * 1024);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(from)).is_err()
        || file.take(64 * 1024).read_to_end(&mut bytes).is_err()
    {
        return String::new();
    }
    let text = super::kept_log::redact_credentials(&String::from_utf8_lossy(&bytes));
    let lines: Vec<String> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        // A licence file's name is never shown.
        .map(|line| {
            line.split(' ')
                .map(|word| {
                    if word.contains(".rap") {
                        "<licence file>"
                    } else {
                        word
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(300)
                .collect()
        })
        .collect();
    let tail = &lines[lines.len().saturating_sub(LAST_OUTPUT_LINES)..];
    if tail.is_empty() {
        return String::new();
    }
    format!(" Its last output:\n  {}", tail.join("\n  "))
}

fn stop(child: &mut Child, term: Duration) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    // SAFETY: the pid is our own un-reaped child's, so it cannot have been
    // reused by another process.
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    if !wait_for(child, term) {
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl<E: StandaloneEmulator> StandaloneSession<E> {
    /// Creates a scratch folder under `parent`, starts the emulator on
    /// `content` and connects. On any failure the child is stopped and the
    /// scratch folder discarded before the error is returned.
    pub fn start(
        emulator: E,
        parent: &Path,
        content: &Path,
        saves: SaveChoice,
        environment: &Environment,
        waits: Waits,
    ) -> Result<Self, String> {
        let control = StartControl {
            cancel: &START_CANCEL,
            status: &START_STATUS,
        };
        Self::start_controlled(
            emulator,
            parent,
            content,
            saves,
            environment,
            waits,
            &control,
        )
    }

    pub(crate) fn start_controlled(
        mut emulator: E,
        parent: &Path,
        content: &Path,
        saves: SaveChoice,
        environment: &Environment,
        waits: Waits,
        control: &StartControl<'_>,
    ) -> Result<Self, String> {
        let scratch = ScratchFolder::create(parent)?;
        let root = scratch.scratch();
        let fail = |scratch: ScratchFolder, why: String| {
            scratch.discard();
            Err(why)
        };
        let plan = match emulator.prepare(&root, content, saves) {
            Ok(plan) => plan,
            Err(why) => return fail(scratch, why),
        };
        if let Some(outside) = plan.sockets.iter().find(|s| !inside(&root, s)) {
            return fail(
                scratch,
                format!(
                    "the emulator's socket {} is outside the session's own folder",
                    outside.display()
                ),
            );
        }
        let log = match File::create(root.join(LOG_NAME)) {
            Ok(log) => log,
            Err(e) => return fail(scratch, format!("the emulator's log: {e}")),
        };
        let mut pairs = environment.pairs(&root);
        pairs.extend(plan.environment.iter().cloned());
        if let Some(preflight) = &plan.preflight
            && let Err(why) = proven(&plan.program, preflight, &pairs, &root)
        {
            return fail(scratch, why);
        }
        let mut command = Command::new(&plan.program);
        command
            .args(&plan.arguments)
            .env_clear()
            .envs(pairs)
            .current_dir(&root)
            .stdin(Stdio::null())
            .stdout(match log.try_clone() {
                Ok(out) => Stdio::from(out),
                Err(_) => Stdio::null(),
            })
            .stderr(Stdio::from(log))
            .process_group(0);
        // SAFETY: prctl is async-signal-safe; the hook touches nothing else.
        unsafe {
            command.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let mut child = match command.spawn() {
            Ok(child) => OwnChild {
                child,
                term: waits.term,
            },
            Err(e) => {
                return fail(
                    scratch,
                    format!("{} could not be started: {e}", plan.program.display()),
                );
            }
        };
        let began = Instant::now();
        let deadline = began + waits.connect;
        let ended = |scratch: ScratchFolder, child: OwnChild, why: String, note: Option<String>| {
            let why = match note {
                Some(note) => format!("{why} {note}"),
                None => why,
            };
            drop(child);
            set_start_status(control.status, None);
            control.cancel.store(false, Ordering::SeqCst);
            scratch.discard();
            Err(why)
        };
        let backend = loop {
            if control.cancel.load(Ordering::SeqCst) {
                return ended(scratch, child, "The start was stopped.".into(), None);
            }
            if let Ok(Some(status)) = child.child.try_wait() {
                let said = last_output(&root);
                return ended(
                    scratch,
                    child,
                    format!("the emulator closed by itself ({status}).{said}"),
                    emulator.failure_note(),
                );
            }
            match emulator.connect(&root, deadline) {
                Ok(backend) => break backend,
                Err(why) if Instant::now() >= deadline => {
                    let said = last_output(&root);
                    return ended(
                        scratch,
                        child,
                        format!("the emulator did not become ready: {why}.{said}"),
                        None,
                    );
                }
                Err(why) => {
                    if let Some(reason) = emulator.gave_up() {
                        let said = last_output(&root);
                        return ended(scratch, child, format!("{reason} ({why}).{said}"), None);
                    }
                    set_start_status(
                        control.status,
                        Some(StartStatus {
                            text: why,
                            waited: began.elapsed(),
                        }),
                    );
                    // In short steps, so Stop is heard within a moment.
                    for _ in 0..4 {
                        if control.cancel.load(Ordering::SeqCst) {
                            break;
                        }
                        std::thread::sleep(POLL);
                    }
                }
            }
        };
        set_start_status(control.status, None);
        control.cancel.store(false, Ordering::SeqCst);
        Ok(Self {
            emulator,
            backend,
            child,
            scratch,
            waits,
        })
    }

    pub fn backend(&mut self) -> &mut E::Backend {
        &mut self.backend
    }

    pub fn emulator(&mut self) -> &mut E {
        &mut self.emulator
    }

    /// The session folder: owned while the session runs, so never reported
    /// as left over.
    pub fn folder(&self) -> &Path {
        self.scratch.folder()
    }

    pub fn scratch_root(&self) -> PathBuf {
        self.scratch.scratch()
    }

    /// The saves this session plays on ([`StandaloneEmulator::progress`]).
    pub fn progress(&mut self) -> Vec<Progress> {
        let root = self.scratch.scratch();
        self.emulator.progress(&root)
    }

    /// True once the child has exited by itself. Sends nothing.
    pub fn child_exited(&mut self) -> bool {
        !matches!(self.child.child.try_wait(), Ok(None))
    }

    /// Polite quit, wait, stop this session's own child, discard scratch.
    /// The progress made in the session is discarded with it.
    pub fn close(self) -> Closed {
        self.close_with(None)
    }

    /// As [`close`](Self::close), but first hands every save the session
    /// played on to `keeper`, after the emulator has stopped writing them
    /// and before anything is discarded. If any save cannot be kept, the
    /// session folder is **not** discarded: progress the player asked to
    /// keep is never thrown away.
    pub fn close_keeping(self, keeper: Keeper<'_>) -> Closed {
        self.close_with(Some(keeper))
    }

    fn close_with(mut self, keeper: Option<Keeper<'_>>) -> Closed {
        // An emulator that has already left (the player closed it) needs
        // no asking: how it left decides.
        let running = matches!(self.child.child.try_wait(), Ok(None));
        let mut asked = !running || self.emulator.ask_to_quit(&mut self.backend).is_ok();
        let root = self.scratch.scratch();
        let quit_wait = self.waits.quit;
        let Self {
            mut emulator,
            backend,
            scratch,
            mut child,
            ..
        } = self;
        // The session's own connection closes before the wait: an emulator
        // may finish leaving only once it has (PCSX2's shutdown waits for
        // its memory-interface thread, which waits on this connection).
        drop(backend);
        if running
            && asked
            && let Some(name) = emulator.quits_when_asked_to_terminate()
        {
            asked = ask_descendant_to_terminate(&child.child, name).is_ok();
        }
        // Clean only when it was asked, left within the wait and reported
        // success: a crash or a forced stop is never called clean.
        let exit = if asked {
            left_in_time(&mut child.child, quit_wait)
        } else {
            None
        };
        let quit_cleanly = exit.is_some_and(|status| status.success());
        let ended = exit.is_some();
        // The child is stopped (if it has not left) before its saves are
        // read or their folder goes.
        drop(child);
        let notes = emulator.after_exit(&root, ended);
        let mut not_kept = Vec::new();
        if let Some(keeper) = keeper {
            for mut progress in emulator.progress(&root) {
                progress.left_by_itself = quit_cleanly;
                if let Err(why) = keeper(&progress) {
                    not_kept.push(format!("{}: {why}", progress.label));
                }
            }
        }
        let scratch = if not_kept.is_empty() {
            scratch.discard()
        } else {
            Discard::Kept {
                folder: scratch.folder().to_path_buf(),
                reason: format!("progress could not be kept ({})", not_kept.join("; ")),
            }
        };
        Closed {
            quit_cleanly,
            forced: !quit_cleanly,
            scratch,
            notes,
        }
    }
}

#[cfg(test)]
#[path = "standalone/tests.rs"]
mod tests;
