//! Settings changed during play survive an EmuWiz restart (owner
//! 2026-12-23: "Preserve pending RetroArch settings changes across EmuWiz
//! restarts. Reuse the existing recovery journal to resume saving settings
//! once RetroArch is confirmed closed. Never overwrite active settings or
//! assume an unconfirmed process has stopped. Show the user when settings
//! are awaiting recovery, and retain them if recovery fails.").
//!
//! - The journal is the launch folder's marker (one journal, no second
//!   one): before RetroArch starts, its `settings_waiting` part records what
//!   the write-back needs (paths, the setting NAMES the launch owns, this
//!   computer's start and the launch moment, the program). The settings as
//!   launched go in a private file in the launch folder, never in the
//!   journal.
//! - [`resume_waiting_settings`] (at EmuWiz start and while it runs, on a
//!   worker) takes each waiting launch in play order whose EmuWiz is gone
//!   (or that its EmuWiz handed over), and writes back only once THAT
//!   launch's RetroArch is proven closed (another computer start, or the
//!   launch's own running check says closed; "cannot tell" keeps waiting),
//!   and only while no RetroArch is open on the person's own settings.
//! - Failure keeps everything (the copy, the journal, the launch folder,
//!   which is never removed while settings wait) and is tried again.
//!   Running it again after it finished changes nothing.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{SettingsWriteback, Writeback, read_regular, write_back};
use crate::cheat_finder::running_guard::{
    LaunchMoment, boot_id, launch_retroarch_running_now, retroarch_on_own_settings,
};
use crate::launch::cheat_runtime::{
    WORKSPACE_DIR_PREFIX, journal_owner_alive, read_journal, update_settings_waiting,
};

/// The settings as launched, in the launch folder (private).
pub const AT_LAUNCH_FILE: &str = ".emuwiz-settings-at-launch.cfg";
/// Held while one EmuWiz finishes a launch's settings.
const LOCK_FILE: &str = ".emuwiz-settings.lock";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingState {
    /// Not saved yet; tried again.
    Waiting,
    Saved,
    NothingChanged,
    /// Some values met a newer one and are kept for the person to choose.
    KeptAside,
    /// The copy RetroArch saved is gone: there is nothing left to save.
    CopyGone,
}

/// The settings part of a launch's journal. Never a settings value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsWaiting {
    pub game: String,
    pub copy: PathBuf,
    pub real: PathBuf,
    pub owned: Vec<String>,
    pub launch_root: PathBuf,
    pub backup_dir: PathBuf,
    pub kept_dir: PathBuf,
    pub home: Option<PathBuf>,
    /// This computer's start when the game was launched.
    pub boot_id: Option<String>,
    /// The launch moment, in milliseconds from that start.
    pub launched_at_ms: Option<u64>,
    /// The RetroArch program the launch used (a renamed AppImage too).
    pub program: Option<PathBuf>,
    pub state: WaitingState,
    /// The launch's EmuWiz could not finish it and left it to the next look
    /// (it may still be running).
    #[serde(default)]
    pub handed_over: bool,
    /// Why it still waits, in words (never a value).
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub kept_file: Option<PathBuf>,
}

impl SettingsWaiting {
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.state == WaitingState::Waiting
    }
}

fn private_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

/// Before RetroArch starts: the settings as launched in the launch folder,
/// and the journal's settings part. An error leaves nothing promised.
pub(crate) fn record(
    w: &SettingsWriteback,
    program: Option<&Path>,
    launched_at: Option<LaunchMoment>,
) -> Result<(), String> {
    let approved = w
        .launch_root
        .parent()
        .ok_or("the launch folder has no parent")?;
    private_new(&w.launch_root.join(AT_LAUNCH_FILE), w.launched.as_bytes())
        .map_err(|e| e.to_string())?;
    let part = SettingsWaiting {
        game: w.game.clone(),
        copy: w.copy.clone(),
        real: w.real.clone(),
        owned: w.owned.clone(),
        launch_root: w.launch_root.clone(),
        backup_dir: w.backup_dir.clone(),
        kept_dir: w.kept_dir.clone(),
        home: w.home.clone(),
        boot_id: boot_id(),
        launched_at_ms: launched_at.and_then(|at| u64::try_from(at.since_boot().as_millis()).ok()),
        program: program.map(Path::to_path_buf),
        state: WaitingState::Waiting,
        handed_over: false,
        reason: None,
        kept_file: None,
    };
    update_settings_waiting(approved, &w.launch_root, |slot| *slot = Some(part))
        .map_err(|e| e.to_string())
}

/// The state an outcome leaves, and why it still waits.
fn state_of(outcome: &Writeback) -> (WaitingState, Option<String>, Option<PathBuf>) {
    match outcome {
        Writeback::NothingChanged => (WaitingState::NothingChanged, None, None),
        Writeback::Saved { .. } => (WaitingState::Saved, None, None),
        Writeback::KeptAside { file, .. } => (WaitingState::KeptAside, None, Some(file.clone())),
        Writeback::NotSaved(why) => (WaitingState::Waiting, Some(why.clone()), None),
    }
}

/// The launch's own EmuWiz, after its write-back ran (or could not run):
/// records the outcome; a launch still waiting is handed over to the next
/// look, which may then finish it while this EmuWiz still runs.
pub(crate) fn finish_in_session(
    launch_root: &Path,
    outcome: Option<&Writeback>,
    why: Option<&str>,
) {
    let Some(approved) = launch_root.parent() else {
        return;
    };
    let result = update_settings_waiting(approved, launch_root, |slot| {
        let Some(part) = slot.as_mut() else {
            return;
        };
        match outcome {
            Some(outcome) => {
                let (state, reason, kept) = state_of(outcome);
                part.state = state;
                part.reason = reason;
                part.kept_file = kept;
            }
            None => part.reason = why.map(str::to_string),
        }
        part.handed_over = part.waiting();
    });
    if let Err(error) = result {
        log::warn!("Cheat launch: the settings journal could not be updated: {error}");
    }
}

/// One launch whose settings wait or just finished, for the player.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingItem {
    pub launch_root: PathBuf,
    pub game: String,
    pub created_unix: u64,
    pub state: WaitingState,
    /// Why it still waits and what helps (never a value).
    pub reason: Option<String>,
    pub kept_file: Option<PathBuf>,
    /// This launch's RetroArch was proven closed in this look.
    pub closed_proven_now: bool,
}

impl WaitingItem {
    /// What the player is told.
    #[must_use]
    pub fn words(&self) -> String {
        match self.state {
            WaitingState::Waiting => format!(
                "Settings from {} are waiting to be saved: {}.",
                self.game,
                self.reason
                    .as_deref()
                    .unwrap_or("EmuWiz saves them once RetroArch has closed")
            ),
            WaitingState::Saved | WaitingState::NothingChanged => {
                format!("Settings from {} were saved.", self.game)
            }
            WaitingState::KeptAside => format!(
                "Settings from {} were saved where your RetroArch settings had not changed \
                 since. Where they had, your newer value stayed and the one from the game is kept \
                 for you to choose on Home.",
                self.game
            ),
            WaitingState::CopyGone => format!(
                "Settings from {} could not be saved: the copy RetroArch saved them in is no \
                 longer there. Your own RetroArch settings were not changed.",
                self.game
            ),
        }
    }
}

const STILL_OPEN: &str = "RetroArch from that game is still open; they are saved when it closes";
const CANNOT_TELL: &str = "EmuWiz can't tell yet whether RetroArch from that game has closed, \
     so it keeps checking and saves them once it has. Closing RetroArch helps";

/// An exclusive hold on one launch folder's settings (released when dropped,
/// or when the process ends).
struct Hold(fs::File);

fn hold(root: &Path) -> Option<Hold> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join(LOCK_FILE))
        .ok()?;
    // SAFETY: a valid open descriptor; flock has no other preconditions.
    let held = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    held.then_some(Hold(file))
}

/// Whether this launch's RetroArch is proven closed: `Ok(())`, or why not.
fn proven_closed(part: &SettingsWaiting) -> Result<(), &'static str> {
    proven_closed_with(part, boot_id(), &|| {
        let at = part
            .launched_at_ms
            .map(|ms| LaunchMoment::after_boot(std::time::Duration::from_millis(ms)));
        launch_retroarch_running_now(&part.launch_root, part.program.as_deref(), at).state
    })
}

pub(crate) fn proven_closed_with(
    part: &SettingsWaiting,
    boot_now: Option<String>,
    running: &dyn Fn() -> crate::save_snapshots::tree_restore::safety::EmulatorQuiescence,
) -> Result<(), &'static str> {
    use crate::save_snapshots::tree_restore::safety::EmulatorQuiescence;
    if let (Some(then), Some(now)) = (&part.boot_id, boot_now)
        && then != &now
    {
        // The computer started again since: every process of then is gone.
        return Ok(());
    }
    match running() {
        EmulatorQuiescence::Closed => Ok(()),
        EmulatorQuiescence::Running | EmulatorQuiescence::CardInUse => Err(STILL_OPEN),
        EmulatorQuiescence::Unknown => Err(CANNOT_TELL),
    }
}

/// Finishes every launch whose settings wait, in play order, where it can;
/// returns those still waiting and those finished in this look. Never on
/// the window thread.
#[must_use]
pub fn resume_waiting_settings(approved_roots: &[PathBuf]) -> Vec<WaitingItem> {
    resume_with(
        approved_roots,
        &|real| retroarch_on_own_settings(real, approved_roots),
        &|part| proven_closed(part),
    )
}

pub(crate) fn resume_with(
    approved_roots: &[PathBuf],
    own_settings_free: &dyn Fn(&Path) -> Result<(), String>,
    closed: &dyn Fn(&SettingsWaiting) -> Result<(), &'static str>,
) -> Vec<WaitingItem> {
    let mut launches = Vec::new();
    for approved in approved_roots {
        let Ok(entries) = fs::read_dir(approved) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let root = entry.path();
            if !root
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(WORKSPACE_DIR_PREFIX))
            {
                continue;
            }
            // Only a launch folder provably EmuWiz's, with a settings part
            // still waiting (an older journal has none: nothing promised).
            let Ok(marker) = read_journal(approved, &root) else {
                continue;
            };
            if marker
                .settings_waiting
                .as_ref()
                .is_some_and(SettingsWaiting::waiting)
            {
                launches.push((marker.created_unix, approved.clone(), root));
            }
        }
    }
    launches.sort();
    let mut out = Vec::new();
    for (created_unix, approved, root) in launches {
        let Some(_hold) = hold(&root) else {
            continue;
        };
        // Read again under the hold: another EmuWiz may have finished it.
        let Ok(marker) = read_journal(&approved, &root) else {
            continue;
        };
        let Some(part) = marker
            .settings_waiting
            .clone()
            .filter(SettingsWaiting::waiting)
        else {
            continue;
        };
        // A running EmuWiz finishes its own launch unless it handed it over.
        if journal_owner_alive(&marker) && !part.handed_over {
            continue;
        }
        let item = |state, reason: Option<String>, kept_file, closed_proven_now| WaitingItem {
            launch_root: root.clone(),
            game: part.game.clone(),
            created_unix,
            state,
            reason,
            kept_file,
            closed_proven_now,
        };
        let wait = |why: String, proven: bool| {
            let _ = update_settings_waiting(&approved, &root, |slot| {
                if let Some(p) = slot.as_mut() {
                    p.reason = Some(why.clone());
                }
            });
            item(WaitingState::Waiting, Some(why), None, proven)
        };
        if let Err(why) = closed(&part) {
            out.push(wait(why.into(), false));
            continue;
        }
        if let Err(why) = own_settings_free(&part.real) {
            out.push(wait(format!("{why}; they are saved after it closes"), true));
            continue;
        }
        if fs::symlink_metadata(&part.copy).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            let _ = update_settings_waiting(&approved, &root, |slot| {
                if let Some(p) = slot.as_mut() {
                    p.state = WaitingState::CopyGone;
                    p.reason = None;
                }
            });
            out.push(item(WaitingState::CopyGone, None, None, true));
            continue;
        }
        let launched = match read_regular(&root.join(AT_LAUNCH_FILE))
            .and_then(|b| String::from_utf8(b).map_err(|_| "not text".to_string()))
        {
            Ok(text) => text,
            Err(why) => {
                out.push(wait(
                    format!("the settings as launched could not be read ({why})"),
                    true,
                ));
                continue;
            }
        };
        let w = SettingsWriteback {
            copy: part.copy.clone(),
            real: part.real.clone(),
            launched,
            real_sha256: [0; 32],
            owned: part.owned.clone(),
            launch_root: part.launch_root.clone(),
            backup_dir: part.backup_dir.clone(),
            home: part.home.clone(),
            kept_dir: part.kept_dir.clone(),
            game: part.game.clone(),
        };
        let outcome = write_back(&w);
        let (state, reason, kept) = state_of(&outcome);
        let recorded = update_settings_waiting(&approved, &root, |slot| {
            if let Some(p) = slot.as_mut() {
                p.state = state;
                p.reason.clone_from(&reason);
                p.kept_file.clone_from(&kept);
            }
        });
        if let Err(error) = recorded {
            log::warn!("Cheat launch: the settings journal could not be updated: {error}");
        }
        out.push(item(state, reason, kept, true));
    }
    out
}

#[cfg(test)]
#[path = "pending_tests.rs"]
mod tests;
