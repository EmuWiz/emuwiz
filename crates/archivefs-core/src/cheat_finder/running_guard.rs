//! EXCALIBUR W8.1 (owner 2026-11-28): no RetroArch cheat file is written or
//! undone while RetroArch is running. RetroArch reads the file when a game
//! starts and writes its own list back when it closes (measured), so a
//! change made in between would be lost, or an Undo undone.
//!
//! Which game a running RetroArch has open cannot be relied on (it can load
//! another from its menu), so any running RetroArch refuses. The detection
//! is the existing save guards' process scan ([`ProcScanQuiescence`]:
//! executable, launch form, Flatpak scope). The one exception is a Cheat
//! Finder session's own RetroArch, proved to use its session's cheat folder
//! and so never the person's files. Nothing is ever stopped from here.

use std::path::{Path, PathBuf};

use super::scratch_cleanup::{MARKER, SESSION_PREFIX};
use crate::memory_card_inventory::restore_guard::ProcScanQuiescence;
use crate::persistent_state_inventory::StateEmulator;
use crate::save_snapshots::history::closure_binding;

/// What the person is told.
pub const RUNNING: &str = "RetroArch is running. It rewrites its cheat files when it closes, which \
     would undo this change, so nothing was changed. Close RetroArch, then try again";

/// `Ok` only when no RetroArch that could touch `cheat_root` is running.
pub fn retroarch_idle(cheat_root: &Path) -> Result<(), String> {
    idle_in(Path::new("/proc"), cheat_root)
}

fn idle_in(proc_root: &Path, cheat_root: &Path) -> Result<(), String> {
    // The scan wants something that exists; a missing cheat folder says
    // nothing about RetroArch.
    let anchor = cheat_root
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or(Path::new("/"));
    let report = ProcScanQuiescence::with_root(proc_root.to_path_buf())
        .report(&closure_binding(StateEmulator::RetroArch, anchor));
    if report.listing_unavailable {
        return Err(
            "it could not be checked whether RetroArch is running, so nothing was changed".into(),
        );
    }
    if report
        .emulator_processes
        .iter()
        .all(|pid| is_finder_session(proc_root, *pid))
    {
        Ok(())
    } else {
        Err(RUNNING.into())
    }
}

/// Tests: settings files a RetroArch is pretended to be open on (a test
/// names its own file, so parallel tests do not see each other's).
#[cfg(test)]
pub(crate) static PRETEND_OPEN: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

/// What the person is told while a RetroArch on their own settings runs.
pub const OWN_SETTINGS_IN_USE: &str = "RetroArch is open with your own settings, and it writes \
     them itself when it closes";

/// `Ok` only when no RetroArch that may be using the person's own settings
/// file is running: every running RetroArch is proven to run on a launch's
/// own copy (its command line or an open file is inside one of
/// `launch_roots`) or is a Cheat Finder session's. One that cannot be read
/// counts as using them. Settings are never written while one may be, so
/// its own save on exit is never overwritten and never overwrites them.
/// Never on the window thread.
pub fn retroarch_on_own_settings(
    real_settings: &Path,
    launch_roots: &[PathBuf],
) -> Result<(), String> {
    retroarch_on_own_settings_until(ask_until(), real_settings, launch_roots)
}

/// [`retroarch_on_own_settings`], asking again no longer than until `until`
/// while another check is reading the process list.
pub(crate) fn retroarch_on_own_settings_until(
    until: std::time::Instant,
    real_settings: &Path,
    launch_roots: &[PathBuf],
) -> Result<(), String> {
    #[cfg(test)]
    if PRETEND_OPEN
        .lock()
        .is_ok_and(|open| open.iter().any(|path| path == real_settings))
    {
        return Err(OWN_SETTINGS_IN_USE.into());
    }
    own_settings_in(until, &process_list(real_settings), launch_roots)
}

pub(crate) fn own_settings_in(
    until: std::time::Instant,
    proc_root: &Path,
    launch_roots: &[PathBuf],
) -> Result<(), String> {
    use crate::save_snapshots::tree_restore::safety::EmulatorQuiescence;
    let root = proc_root.to_path_buf();
    let on_a_copy = |pid: u32| {
        another_users(&root, pid)
            || is_finder_session(&root, pid)
            || launch_roots
                .iter()
                .any(|launch| workspace_use(&root, pid, launch) == WorkspaceUse::Names)
    };
    // The running check: on its own worker with a time limit, and a process
    // that cannot be read counts as possibly using the settings. Only a
    // proven `Closed` lets a write go ahead.
    let check = ask_again(until, || {
        ProcScanQuiescence::with_root(root.clone()).running_check("RetroArch", &on_a_copy)
    });
    match check.state {
        EmulatorQuiescence::Closed => Ok(()),
        EmulatorQuiescence::Running | EmulatorQuiescence::CardInUse => {
            Err(OWN_SETTINGS_IN_USE.into())
        }
        EmulatorQuiescence::Unknown => Err(check
            .message
            .unwrap_or_else(|| "it could not be checked whether RetroArch is open".into())),
    }
}

/// This computer's start, as the kernel names it (`None` when unreadable):
/// a different one means every process of an earlier start has ended.
#[must_use]
pub fn boot_id() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}

/// Whether a RetroArch started for one launch is still running, through
/// the same process scan, for a step that must wait until it has closed
/// (a cheat launch's settings write-back and clean-up). A RetroArch is left
/// out only when it is proven not to be this launch's: another user's, one
/// whose command line and every open file could be read and none is inside
/// `workspace` (the launch's own folder, which holds its `--config`), or
/// one that cannot be read and started before this launch (`launched_at`).
/// One that names the folder always counts, whatever its start time; one
/// that cannot be read and whose start is not clearly earlier counts too,
/// so it is never taken for closed. `program`: the
/// RetroArch the launch used, so a renamed AppImage is found too. Never on
/// the window thread.
pub fn launch_retroarch_running_now(
    workspace: &Path,
    program: Option<&Path>,
    launched_at: Option<LaunchMoment>,
) -> crate::memory_card_inventory::restore_guard::RunningCheck {
    launch_retroarch_running_until(ask_until(), workspace, program, launched_at)
}

/// [`launch_retroarch_running_now`], asking again no longer than until
/// `until` while another check is reading the process list.
pub(crate) fn launch_retroarch_running_until(
    until: std::time::Instant,
    workspace: &Path,
    program: Option<&Path>,
    launched_at: Option<LaunchMoment>,
) -> crate::memory_card_inventory::restore_guard::RunningCheck {
    let list = process_list(workspace);
    ask_again(until, || {
        launch_retroarch_running_in(&list, workspace, program, launched_at)
    })
}

/// The process list a question about `path` reads (tests can give their own).
fn process_list(path: &Path) -> PathBuf {
    #[cfg(test)]
    {
        let lists = TEST_PROCESS_LISTS.lock().unwrap_or_else(|p| p.into_inner());
        let named = lists.iter().find(|(asked, _)| asked == path);
        if let Some(list) = named
            .map(|(_, list)| list.clone())
            .or_else(|| TEST_PROCESS_LIST.with_borrow(Clone::clone))
        {
            return list;
        }
    }
    let _ = path;
    "/proc".into()
}

/// Tests: the process list read for a question about one settings file or
/// launch folder, from whichever thread it is asked.
#[cfg(test)]
pub(crate) static TEST_PROCESS_LISTS: std::sync::Mutex<Vec<(PathBuf, PathBuf)>> =
    std::sync::Mutex::new(Vec::new());

/// Until when a check that starts now asks again: a scan of the process
/// list takes a fraction of a second unless a program is stuck.
pub(crate) fn ask_until() -> std::time::Instant {
    std::time::Instant::now() + std::time::Duration::from_secs(3)
}

/// Only one check reads the process list at a time, and one that comes
/// meanwhile learns nothing: it asks again until `until`. Any other answer,
/// and one still unknown then, is returned as it is; unknown is never closed.
fn ask_again(
    until: std::time::Instant,
    ask: impl Fn() -> crate::memory_card_inventory::restore_guard::RunningCheck,
) -> crate::memory_card_inventory::restore_guard::RunningCheck {
    loop {
        let check = ask();
        if !check.another_scan_was_running() || std::time::Instant::now() >= until {
            return check;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(test)]
thread_local! {
    /// The process list [`launch_retroarch_running_now`] reads for this test:
    /// the real one answers "cannot tell" while another test is reading it.
    pub(crate) static TEST_PROCESS_LIST: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// [`launch_retroarch_running_now`] against a process list (tests use a
/// fake one).
pub(crate) fn launch_retroarch_running_in(
    proc_root: &Path,
    workspace: &Path,
    program: Option<&Path>,
    launched_at: Option<LaunchMoment>,
) -> crate::memory_card_inventory::restore_guard::RunningCheck {
    let root = proc_root.to_path_buf();
    ProcScanQuiescence::with_root(root.clone())
        .with_executables(program.map(Path::to_path_buf))
        .running_check("RetroArch", &|pid| {
            not_this_launch(&root, pid, workspace, launched_at)
        })
}

/// What a process's command line and open files say about `workspace`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkspaceUse {
    /// Its command line or an open file is inside it.
    Names,
    /// Everything could be read and nothing is inside it.
    DefinitelyNot,
    /// Something could not be read.
    CannotTell,
}

/// Proven not to be the RetroArch this launch started.
fn not_this_launch(
    proc_root: &Path,
    pid: u32,
    workspace: &Path,
    launched_at: Option<LaunchMoment>,
) -> bool {
    if another_users(proc_root, pid) {
        return true;
    }
    match workspace_use(proc_root, pid, workspace) {
        // It uses this launch's folder: this launch's, whatever the clock says.
        WorkspaceUse::Names => false,
        WorkspaceUse::DefinitelyNot => true,
        // Only then does its start time decide.
        WorkspaceUse::CannotTell => {
            launched_at.is_some_and(|at| started_before(proc_root, pid, at) == Some(true))
        }
    }
}

/// A moment counted from the computer's start, as process start times are
/// (`CLOCK_BOOTTIME`): setting the clock never moves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LaunchMoment(std::time::Duration);

impl LaunchMoment {
    /// Now; `None` when the clock cannot be read.
    #[must_use]
    pub fn now() -> Option<Self> {
        let mut time = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `time` is a valid timespec for the call to fill.
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &raw mut time) } != 0 {
            return None;
        }
        Some(Self(std::time::Duration::new(
            u64::try_from(time.tv_sec).ok()?,
            u32::try_from(time.tv_nsec).ok()?,
        )))
    }

    /// A process's start (field 22 of `/proc/<pid>/stat`, clock ticks since
    /// the computer started).
    #[must_use]
    pub fn from_start_ticks(ticks: u64) -> Option<Self> {
        // SAFETY: sysconf has no preconditions.
        let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
        if per_second == 0 {
            return None;
        }
        Some(Self(std::time::Duration::from_millis(
            ticks.checked_mul(1000)? / per_second,
        )))
    }

    /// `after` from the computer's start (tests, and a moment kept in a
    /// launch's journal; it means nothing after another start).
    #[must_use]
    pub fn after_boot(after: std::time::Duration) -> Self {
        Self(after)
    }

    /// Time from the computer's start, for a launch's journal.
    #[must_use]
    pub fn since_boot(self) -> std::time::Duration {
        self.0
    }
}

/// Another user's process never runs on this person's launch folder.
/// Unknown (unreadable) is not another user's.
fn another_users(proc_root: &Path, pid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    std::fs::metadata(proc_root.join(pid.to_string())).is_ok_and(|m| m.uid() != me)
}

/// Rounding never makes this launch's own RetroArch look older than the
/// launch: only a start clearly before it counts.
const STARTED_BEFORE_MARGIN: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether `pid` started clearly before `launched_at`; `None` when its start
/// time cannot be read. Both are counted from the computer's start.
fn started_before(proc_root: &Path, pid: u32, launched_at: LaunchMoment) -> Option<bool> {
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    // The command name (field 2) can hold spaces and brackets: count from
    // after its closing bracket, where field 3 starts.
    let after = &stat[stat.rfind(')')? + 1..];
    let ticks: u64 = after.split_whitespace().nth(19)?.parse().ok()?;
    let started = LaunchMoment::from_start_ticks(ticks)?;
    Some(started.0 + STARTED_BEFORE_MARGIN < launched_at.0)
}

/// Whether process `pid`'s command line, or a file it has open, is inside
/// `workspace`; [`WorkspaceUse::CannotTell`] when the command line, the
/// open-file list or any one open file cannot be read and nothing read
/// names it.
fn workspace_use(proc_root: &Path, pid: u32, workspace: &Path) -> WorkspaceUse {
    use std::os::unix::ffi::OsStrExt;
    let dir = proc_root.join(pid.to_string());
    let inside = |path: &Path| path.starts_with(workspace);
    let mut complete = true;
    match std::fs::read(dir.join("cmdline")) {
        // An empty command line (a process ending, or hidden) says nothing.
        Ok(raw) if raw.is_empty() => complete = false,
        Ok(raw) => {
            let named = raw.split(|b| *b == 0).any(|arg| {
                let arg = Path::new(std::ffi::OsStr::from_bytes(arg));
                // `--config=<path>` as well as a separate argument.
                inside(arg)
                    || arg
                        .to_str()
                        .and_then(|a| a.split_once('='))
                        .is_some_and(|(_, value)| inside(Path::new(value)))
            });
            if named {
                return WorkspaceUse::Names;
            }
        }
        Err(_) => complete = false,
    }
    match std::fs::read_dir(dir.join("fd")) {
        Ok(entries) => {
            for entry in entries {
                match entry.and_then(|entry| std::fs::read_link(entry.path())) {
                    Ok(target) if inside(&target) => return WorkspaceUse::Names,
                    Ok(_) => {}
                    Err(_) => complete = false,
                }
            }
        }
        Err(_) => complete = false,
    }
    if complete {
        WorkspaceUse::DefinitelyNot
    } else {
        WorkspaceUse::CannotTell
    }
}

/// A RetroArch started by a finder session: `--config` names that session's
/// own generated configuration, whose only cheat folder is the session's.
fn is_finder_session(proc_root: &Path, pid: u32) -> bool {
    finder_session(proc_root, pid).is_some()
}

fn finder_session(proc_root: &Path, pid: u32) -> Option<()> {
    use std::os::unix::ffi::OsStrExt;
    let raw = std::fs::read(proc_root.join(pid.to_string()).join("cmdline")).ok()?;
    let args: Vec<&[u8]> = raw.split(|b| *b == 0).collect();
    let mut configs = args.windows(2).filter(|w| w[0] == b"--config");
    let config = PathBuf::from(std::ffi::OsStr::from_bytes(configs.next()?[1]));
    let others = args
        .iter()
        .any(|a| a.starts_with(b"--appendconfig") || a.starts_with(b"--config=") || *a == b"-c");
    if configs.next().is_some() || others {
        return None;
    }
    let scratch = config.parent()?.parent()?;
    let session = scratch.parent()?;
    let hex = session
        .file_name()?
        .to_str()?
        .strip_prefix(SESSION_PREFIX)?;
    if config != session.join("scratch/config/retroarch.cfg")
        || hex.len() != 16
        || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        || std::fs::canonicalize(&config).ok()? != config
        || !std::fs::symlink_metadata(session.join(MARKER))
            .ok()?
            .is_file()
    {
        return None;
    }
    let text = std::fs::read_to_string(&config).ok()?;
    let mut folders = text.lines().filter_map(|l| {
        let (key, value) = l.split_once('=')?;
        (key.trim() == "cheat_database_path").then(|| value.trim().trim_matches('"'))
    });
    let folder = Path::new(folders.next()?);
    (folders.next().is_none()
        && !text.lines().any(|l| l.trim_start().starts_with("#include"))
        && folder == scratch.join("cheats"))
    .then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Proc(tempfile::TempDir);

    impl Proc {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }
        fn add(&self, pid: u32, comm: &str, args: &[&str]) {
            let d = self.0.path().join(pid.to_string());
            std::fs::create_dir_all(d.join("fd")).unwrap();
            std::fs::write(d.join("comm"), format!("{comm}\n")).unwrap();
            std::fs::write(d.join("cmdline"), args.join("\0") + "\0").unwrap();
            std::fs::write(d.join("cgroup"), "0::/user.slice\n").unwrap();
            std::fs::write(d.join("status"), "State:\tS (sleeping)\n").unwrap();
        }
        fn idle(&self) -> Result<(), String> {
            idle_in(self.0.path(), self.0.path())
        }
    }

    #[test]
    fn any_running_retroarch_refuses_and_other_programs_do_not() {
        let p = Proc::new();
        p.add(900_001, "bash", &["bash"]);
        p.add(900_002, "vim", &["vim", "retroarch.cfg"]);
        assert_eq!(p.idle(), Ok(()));
        p.add(900_003, "retroarch", &["/usr/bin/retroarch"]);
        let why = p.idle().unwrap_err();
        assert!(why.contains("Close RetroArch") && why.contains("nothing was changed"));
        // Flatpak's sandbox process.
        let p = Proc::new();
        p.add(900_004, "bwrap", &["bwrap", "org.libretro.RetroArch"]);
        assert!(p.idle().is_err());
        // Nothing to read: refused, never taken as closed.
        assert!(idle_in(Path::new("/nonexistent-proc"), Path::new("/")).is_err());
    }

    #[test]
    fn only_a_proved_finder_session_is_not_the_persons_retroarch() {
        let d = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(d.path()).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        // The finder's own folder and configuration, not a copy of their
        // layout (found in the live run).
        let folder = crate::cheat_finder::scratch_cleanup::ScratchFolder::create(&root).unwrap();
        let scratch = folder.scratch();
        let session = scratch.parent().unwrap().to_path_buf();
        std::fs::create_dir_all(scratch.join("config")).unwrap();
        let cfg = scratch.join("config/retroarch.cfg");
        let good = crate::cheat_finder::retroarch_stdin::session::generated_config(
            &scratch,
            &scratch.join("system"),
        )
        .unwrap();
        std::fs::write(&cfg, &good).unwrap();
        let cfg_arg = cfg.to_str().unwrap().to_string();
        let try_args = |args: &[&str]| {
            let p = Proc::new();
            p.add(900_005, "retroarch", args);
            p.idle().is_ok()
        };
        let base = [
            "/usr/bin/retroarch",
            "--config",
            cfg_arg.as_str(),
            "-L",
            "core",
        ];
        assert!(try_args(&base));
        assert!(!try_args(&[&base[..], &["--appendconfig", "/x"]].concat()));
        assert!(!try_args(&[&base[..], &["--config", "/x"]].concat()));
        // Its cheat folder is not its own, or is said twice.
        for bad in [
            "cheat_database_path = \"/home/me/cheats\"\n".to_string(),
            format!("{good}cheat_database_path = \"/home/me/cheats\"\n"),
            format!("#include \"/x\"\n{good}"),
            String::new(),
        ] {
            std::fs::write(&cfg, bad).unwrap();
            assert!(!try_args(&base));
        }
        std::fs::write(&cfg, &good).unwrap();
        std::fs::remove_file(session.join(MARKER)).unwrap();
        assert!(!try_args(&base));
        // The finder's own next to the person's: still refused.
        std::fs::write(session.join(MARKER), "x").unwrap();
        let p = Proc::new();
        p.add(900_005, "retroarch", &base);
        p.add(900_006, "retroarch", &["/usr/bin/retroarch"]);
        assert!(p.idle().is_err());
    }
}
