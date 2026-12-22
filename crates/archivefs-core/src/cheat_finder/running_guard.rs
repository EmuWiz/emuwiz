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

/// Whether a RetroArch started for one launch is still running, through
/// the same process scan, for a step that must wait until it has closed
/// (a cheat launch's settings write-back and clean-up). Only a RetroArch
/// whose command line or open files name `workspace` (the launch's own
/// folder, which holds its `--config`) counts: one the player opened
/// separately never holds the launch back. `program`: the RetroArch the
/// launch used, so a renamed AppImage is found too. Never on the window
/// thread.
pub fn launch_retroarch_running_now(
    workspace: &Path,
    program: Option<&Path>,
) -> crate::memory_card_inventory::restore_guard::RunningCheck {
    launch_retroarch_running_in(Path::new("/proc"), workspace, program)
}

/// [`launch_retroarch_running_now`] against a process list (tests use a
/// fake one).
pub(crate) fn launch_retroarch_running_in(
    proc_root: &Path,
    workspace: &Path,
    program: Option<&Path>,
) -> crate::memory_card_inventory::restore_guard::RunningCheck {
    let root = proc_root.to_path_buf();
    ProcScanQuiescence::with_root(root.clone())
        .with_executables(program.map(Path::to_path_buf))
        .running_check("RetroArch", &|pid| {
            !references_workspace(&root, pid, workspace)
        })
}

/// Whether process `pid`'s command line, or a file it has open, is inside
/// `workspace`. Anything unreadable does not name it.
fn references_workspace(proc_root: &Path, pid: u32, workspace: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let dir = proc_root.join(pid.to_string());
    let inside = |path: &Path| path.starts_with(workspace);
    if let Ok(raw) = std::fs::read(dir.join("cmdline")) {
        let named = raw.split(|b| *b == 0).any(|arg| {
            let arg = std::ffi::OsStr::from_bytes(arg);
            let arg = Path::new(arg);
            // `--config=<path>` as well as a separate argument.
            inside(arg)
                || arg
                    .to_str()
                    .and_then(|a| a.split_once('='))
                    .is_some_and(|(_, value)| inside(Path::new(value)))
        });
        if named {
            return true;
        }
    }
    std::fs::read_dir(dir.join("fd"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .any(|target| inside(&target))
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
