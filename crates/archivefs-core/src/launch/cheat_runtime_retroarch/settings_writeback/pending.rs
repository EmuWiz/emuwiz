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

use super::{SettingsWriteback, Writeback, read_regular, write_back_checked};
use crate::cheat_finder::running_guard::{
    LaunchMoment, ask_until, boot_id, launch_retroarch_running_until,
    retroarch_on_own_settings_until,
};
use crate::launch::cheat_runtime::{
    WORKSPACE_DIR_PREFIX, journal_owner_alive, owner_is_alive, read_journal, start_ticks,
    update_settings_waiting,
};

/// The settings as launched, in the launch folder (private).
pub const AT_LAUNCH_FILE: &str = ".emuwiz-settings-at-launch.cfg";
/// The packaged settings a new file was started from (only when there was no
/// settings file at launch).
pub const TEMPLATE_FILE: &str = ".emuwiz-settings-template.cfg";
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
    /// Nothing was saved, and settings were left out because the person's
    /// file reads another file (`#include`). An EmuWiz from before this
    /// state cannot read such a journal (it is invalid to it) and, failing
    /// closed, leaves that launch folder as it is.
    NotAdded,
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
    /// The override files this start applies (see
    /// [`SettingsWriteback::override_paths`]); a journal from an earlier build
    /// has none, and every override is looked at then. dev.10.5 has no
    /// settings journal at all and ignores this part of a marker.
    #[serde(default)]
    pub override_paths: Option<Vec<PathBuf>>,
    /// There was no settings file at launch (see
    /// [`SettingsWriteback::absent_at_launch`]); a journal from an earlier
    /// build has none and reads as `false`.
    #[serde(default)]
    pub absent_at_launch: bool,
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
    private_new(
        &w.launch_root.join(AT_LAUNCH_FILE),
        &super::without_accounts(w.launched.as_bytes()),
    )
    .map_err(|e| e.to_string())?;
    let part = part_for(w, program, launched_at);
    update_settings_waiting(approved, &w.launch_root, |slot| *slot = Some(part))
        .map_err(|e| e.to_string())
}

fn part_for(
    w: &SettingsWriteback,
    program: Option<&Path>,
    launched_at: Option<LaunchMoment>,
) -> SettingsWaiting {
    SettingsWaiting {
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
        override_paths: w.override_paths.clone(),
        absent_at_launch: w.absent_at_launch,
    }
}

/// A picture-style launch's (APOLLO) journal, beside its settings copy in
/// its own private folder under EmuWiz's data folder: the same settings
/// part, and the EmuWiz that started it.
pub const STYLE_JOURNAL: &str = ".emuwiz-settings-waiting.json";
const STYLE_PREFIX: &str = "session-";

#[derive(Serialize, Deserialize)]
struct StyleJournal {
    owner_pid: u32,
    owner_start_ticks: Option<u64>,
    created_unix: u64,
    settings_waiting: Option<SettingsWaiting>,
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// A style folder is read only when it is provably one: directly in the
/// style folder, named as APOLLO names it, a real folder (never a link),
/// this user's and private.
fn style_folder_ours(style_root: &Path, root: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    root.parent() == Some(style_root)
        && root
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(STYLE_PREFIX))
        && fs::symlink_metadata(root).is_ok_and(|m| {
            m.file_type().is_dir()
                // SAFETY: geteuid has no preconditions.
                && m.uid() == unsafe { libc::geteuid() }
                && m.mode() & 0o077 == 0
        })
}

fn read_style(style_root: &Path, root: &Path) -> Option<StyleJournal> {
    if !style_folder_ours(style_root, root) {
        return None;
    }
    let bytes = read_regular(&root.join(STYLE_JOURNAL)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Atomic: a new private file, then renamed over the journal.
fn write_style(root: &Path, journal: &StyleJournal) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(journal).map_err(std::io::Error::other)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp = root.join(format!(
        "{STYLE_JOURNAL}.{}-{nanos}.tmp",
        std::process::id()
    ));
    private_new(&temp, &bytes)?;
    fs::rename(&temp, root.join(STYLE_JOURNAL)).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// Before RetroArch starts with a picture style: the settings as launched
/// and the journal, in the style's private folder. An error leaves nothing
/// promised (the launch still keeps changes while EmuWiz runs).
pub fn record_style(
    w: &SettingsWriteback,
    program: Option<&Path>,
    launched_at: Option<LaunchMoment>,
) -> Result<(), String> {
    private_new(
        &w.launch_root.join(AT_LAUNCH_FILE),
        &super::without_accounts(w.launched.as_bytes()),
    )
    .map_err(|e| e.to_string())?;
    if w.absent_at_launch && !w.template.is_empty() {
        private_new(&w.launch_root.join(TEMPLATE_FILE), w.template.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let me = std::process::id();
    write_style(
        &w.launch_root,
        &StyleJournal {
            owner_pid: me,
            owner_start_ticks: start_ticks(me),
            created_unix: now_unix(),
            settings_waiting: Some(part_for(w, program, launched_at)),
        },
    )
    .map_err(|e| e.to_string())
}

/// The style launch's own EmuWiz, after its write-back: `true` when it is
/// finished and its folder may go; otherwise it waits, handed over to the
/// next look (also after a restart), and everything is kept.
pub fn finish_style_in_session(root: &Path, outcome: &Writeback) -> bool {
    let Some(style_root) = root.parent() else {
        return false;
    };
    let (state, reason, kept) = state_of(outcome);
    let result = Place::Style(style_root.to_path_buf()).update(root, |slot| {
        if let Some(part) = slot.as_mut() {
            part.state = state;
            part.reason.clone_from(&reason);
            part.kept_file.clone_from(&kept);
            part.handed_over = part.waiting();
        }
    });
    if let Err(error) = result {
        log::warn!("APOLLO: the settings journal could not be updated: {error}");
        return false;
    }
    state != WaitingState::Waiting
}

/// The picture-style launch's own EmuWiz saw the started process end. That
/// is not proof RetroArch closed (an AppImage launcher ends first; the
/// player's own RetroArch may be open), so nothing is written here: the
/// launch is handed over and the look that finishes launches (which checks
/// both, under the settings lock) saves the settings and removes the folder.
/// `Err`: the journal could not be updated; everything is kept as it is.
pub fn hand_over_style(root: &Path) -> std::io::Result<()> {
    let style_root = root
        .parent()
        .ok_or_else(|| std::io::Error::other("no style root"))?;
    Place::Style(style_root.to_path_buf()).update(root, |slot| {
        if let Some(part) = slot.as_mut() {
            part.handed_over = part.waiting();
        }
    })
}

/// The launch never reached RetroArch (the start failed or was not made):
/// nothing was changed during play, so the journal's settings part is
/// removed. Left in place it would refuse the clean-up, add a second error,
/// and later report settings saved for a game that never ran.
pub(crate) fn discard_cheat_settings(launch_root: &Path) {
    let Some(approved) = launch_root.parent() else {
        return;
    };
    if let Err(error) = update_settings_waiting(approved, launch_root, |slot| *slot = None) {
        log::warn!("Cheat launch: the settings journal could not be cleared: {error}");
    }
}

/// Where a launch's settings journal is.
#[derive(Clone)]
enum Place {
    /// A cheat launch folder in this approved root (its marker).
    Cheat(PathBuf),
    /// A picture-style folder in this style root (its own journal file).
    Style(PathBuf),
}

struct Found {
    created_unix: u64,
    owner_alive: bool,
    part: Option<SettingsWaiting>,
}

impl Place {
    fn root(&self) -> &Path {
        match self {
            Self::Cheat(root) | Self::Style(root) => root,
        }
    }

    fn names_a_launch(&self, name: &str) -> bool {
        match self {
            Self::Cheat(_) => name.starts_with(WORKSPACE_DIR_PREFIX),
            Self::Style(_) => name.starts_with(STYLE_PREFIX),
        }
    }

    fn read(&self, root: &Path) -> Option<Found> {
        match self {
            Self::Cheat(approved) => read_journal(approved, root).ok().map(|marker| Found {
                created_unix: marker.created_unix,
                owner_alive: journal_owner_alive(&marker),
                part: marker.settings_waiting,
            }),
            Self::Style(style_root) => read_style(style_root, root).map(|journal| Found {
                created_unix: journal.created_unix,
                owner_alive: owner_is_alive(journal.owner_pid, journal.owner_start_ticks),
                part: journal.settings_waiting,
            }),
        }
    }

    fn update(
        &self,
        root: &Path,
        change: impl FnOnce(&mut Option<SettingsWaiting>),
    ) -> std::io::Result<()> {
        match self {
            Self::Cheat(approved) => update_settings_waiting(approved, root, change),
            Self::Style(style_root) => {
                let mut journal = read_style(style_root, root)
                    .ok_or_else(|| std::io::Error::other("not a picture-style folder"))?;
                change(&mut journal.settings_waiting);
                write_style(root, &journal)
            }
        }
    }

    /// After a proven, verified result: a style folder has done its work; a
    /// cheat launch folder stays for its own lifecycle, but the copy of the
    /// settings as launched goes (it can hold account data and nothing
    /// needs it once the result is recorded).
    fn finished(&self, root: &Path) {
        match self {
            Self::Style(style_root) if style_folder_ours(style_root, root) => {
                let _ = fs::remove_dir_all(root);
            }
            Self::Style(_) => {}
            Self::Cheat(_) => {
                let _ = fs::remove_file(root.join(AT_LAUNCH_FILE));
            }
        }
    }
}

/// The state an outcome leaves, and why it still waits.
fn state_of(outcome: &Writeback) -> (WaitingState, Option<String>, Option<PathBuf>) {
    match outcome {
        Writeback::NothingChanged => (WaitingState::NothingChanged, None, None),
        Writeback::Saved { .. } => (WaitingState::Saved, None, None),
        Writeback::KeptAside { file, .. } => (WaitingState::KeptAside, None, Some(file.clone())),
        Writeback::NotSaved(why) => (WaitingState::Waiting, Some(why.clone()), None),
        // What was left out is carried in `reason`, which a finished state
        // does not otherwise use (an older EmuWiz ignores it there), so it
        // is still said after a restart.
        Writeback::Partly { done, left } => {
            let (state, _, kept) = match **done {
                Writeback::NothingChanged if left.include_held_back => {
                    (WaitingState::NotAdded, None, None)
                }
                _ => state_of(done),
            };
            let said = left.words();
            (state, Some(said).filter(|s| !s.is_empty()), kept)
        }
    }
}

/// The launch copy of the settings holds the player's whole settings, sign-ins
/// included, so it goes as soon as the result is saved or put aside (never
/// while the change waits): only a regular file inside the launch's own folder,
/// never a link or anything else.
fn remove_launch_copy(copy: &Path, launch_root: &Path) {
    if copy.starts_with(launch_root)
        && fs::symlink_metadata(copy).is_ok_and(|m| m.file_type().is_file())
    {
        let _ = fs::remove_file(copy);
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
    let mut settled_copy: Option<PathBuf> = None;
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
        if outcome.is_some() && !part.waiting() {
            settled_copy = Some(part.copy.clone());
        }
    });
    match result {
        Ok(()) => {
            if let Some(copy) = settled_copy {
                remove_launch_copy(&copy, launch_root);
            }
        }
        Err(error) => {
            log::warn!("Cheat launch: the settings journal could not be updated: {error}");
        }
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
    /// The reason without the system's own error text: a refused write is
    /// said in plain words (the error text is [`Self::technical`]).
    fn plain_reason(&self) -> Option<String> {
        let reason = self.reason.as_deref()?;
        let Some(start) = reason.find(" (") else {
            return Some(reason.to_string());
        };
        if !reason.starts_with("your settings file could not be written") {
            return Some(reason.to_string());
        }
        let technical = &reason[start..];
        Some(
            if technical.contains("Permission denied") || technical.contains("Read-only") {
                "your settings file or its folder is write-protected. EmuWiz tries again by itself"
                    .to_string()
            } else {
                "your settings file could not be written. EmuWiz tries again by itself".to_string()
            },
        )
    }

    /// The system's own words for why it still waits, for details only.
    #[must_use]
    pub fn technical(&self) -> String {
        match (&self.reason, self.plain_reason()) {
            (Some(reason), Some(plain)) if *reason != plain => reason.clone(),
            _ => String::new(),
        }
    }

    /// What the player is told. A finished launch that left a setting out
    /// says so too (names only, never a value; carried in `reason`).
    #[must_use]
    pub fn words(&self) -> String {
        let extra = self.reason.as_deref().filter(|_| {
            matches!(
                self.state,
                WaitingState::Saved
                    | WaitingState::NothingChanged
                    | WaitingState::KeptAside
                    | WaitingState::NotAdded
            )
        });
        match (extra, self.state) {
            (Some(extra), WaitingState::NothingChanged | WaitingState::NotAdded) => {
                extra.to_string()
            }
            (Some(extra), _) => format!("{} {extra}", self.base_words()),
            (None, _) => self.base_words(),
        }
    }

    fn base_words(&self) -> String {
        match self.state {
            WaitingState::Waiting => format!(
                "Settings from {} are waiting to be saved: {}.",
                self.game,
                self.plain_reason()
                    .unwrap_or_else(|| "EmuWiz saves them once RetroArch has closed".into())
            ),
            WaitingState::Saved => format!("Settings from {} were saved.", self.game),
            WaitingState::NothingChanged => {
                format!("Nothing more needed saving from {}.", self.game)
            }
            WaitingState::KeptAside => format!(
                "Settings from {} were saved where your RetroArch settings had not changed \
                 since. Where they had, your newer value stayed and the one from the game is kept \
                 for you to choose on Home.",
                self.game
            ),
            WaitingState::NotAdded => format!(
                "Your RetroArch settings file reads another file (#include), so settings from \
                 {} that it does not list itself were not added to it.",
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

/// After a recovered save (the launch's own EmuWiz was gone): the launch
/// folder of a launch whose settings are saved, or needed no saving, is
/// removed like at an ordinary run's end. Never while settings wait, and
/// never when a choice is open (`KeptAside`) or the copy is gone.
pub fn clear_settled_launch(approved_roots: &[PathBuf], item: &WaitingItem) -> bool {
    if !matches!(
        item.state,
        WaitingState::Saved | WaitingState::NothingChanged | WaitingState::NotAdded
    ) {
        return false;
    }
    let Some(parent) = item.launch_root.parent() else {
        return false;
    };
    approved_roots.iter().any(|approved| {
        approved.as_path() == parent
            && crate::launch::cheat_runtime::remove_settled_workspace(approved, &item.launch_root)
                .is_ok()
    })
}

const STILL_OPEN: &str = "RetroArch from that game is still open; they are saved when it closes";
const CANNOT_TELL: &str = "EmuWiz can't tell yet whether RetroArch from that game has closed, \
     so it keeps checking and saves them once it has. Closing RetroArch helps";

/// An exclusive hold on one launch folder's settings (released when dropped,
/// or when the process ends).
struct Hold {
    file: fs::File,
}

impl Drop for Hold {
    fn drop(&mut self) {
        super::unlock(&self.file);
    }
}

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
    held.then(|| Hold { file })
}

/// Whether this launch's RetroArch is proven closed: `Ok(())`, or why not.
fn proven_closed(part: &SettingsWaiting, until: std::time::Instant) -> Result<(), &'static str> {
    proven_closed_with(part, boot_id(), &|| {
        let at = part
            .launched_at_ms
            .map(|ms| LaunchMoment::after_boot(std::time::Duration::from_millis(ms)));
        launch_retroarch_running_until(until, &part.launch_root, part.program.as_deref(), at).state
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
/// returns those still waiting and those finished in this look: cheat
/// launches in `approved_roots`, picture-style launches in `style_roots`.
/// Never on the window thread.
#[must_use]
pub fn resume_waiting_settings(
    approved_roots: &[PathBuf],
    style_roots: &[PathBuf],
) -> Vec<WaitingItem> {
    let mut launch_roots = approved_roots.to_vec();
    launch_roots.extend_from_slice(style_roots);
    // One limit for all launches together, not one for each question.
    let until = ask_until();
    resume_with(
        approved_roots,
        style_roots,
        &|real| retroarch_on_own_settings_until(until, real, &launch_roots),
        &|part| proven_closed(part, until),
    )
}

pub(crate) fn resume_with(
    approved_roots: &[PathBuf],
    style_roots: &[PathBuf],
    own_settings_free: &dyn Fn(&Path) -> Result<(), String>,
    closed: &dyn Fn(&SettingsWaiting) -> Result<(), &'static str>,
) -> Vec<WaitingItem> {
    let places = approved_roots
        .iter()
        .cloned()
        .map(Place::Cheat)
        .chain(style_roots.iter().cloned().map(Place::Style));
    let mut launches = Vec::new();
    for place in places {
        let Ok(entries) = fs::read_dir(place.root()) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let root = entry.path();
            if !root
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| place.names_a_launch(n))
            {
                continue;
            }
            // Only a launch folder provably EmuWiz's, with a settings part
            // still waiting (an older journal has none: nothing promised).
            let Some(found) = place.read(&root) else {
                continue;
            };
            if found.part.as_ref().is_some_and(SettingsWaiting::waiting) {
                launches.push((found.created_unix, root, place.clone()));
            }
        }
    }
    launches.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let mut out = Vec::new();
    for (created_unix, root, place) in launches {
        let Some(hold) = hold(&root) else {
            continue;
        };
        // Read again under the hold: another EmuWiz may have finished it.
        let Some(found) = place.read(&root) else {
            continue;
        };
        let Some(part) = found.part.clone().filter(SettingsWaiting::waiting) else {
            continue;
        };
        // A running EmuWiz finishes its own launch unless it handed it over.
        if found.owner_alive && !part.handed_over {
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
            let _ = place.update(&root, |slot| {
                if let Some(p) = slot.as_mut() {
                    p.reason = Some(why.clone());
                }
            });
            item(WaitingState::Waiting, Some(why), None, proven)
        };
        // Records the result; a finished style folder then goes (after
        // the hold is let go, so its lock file goes with it).
        let finish = |hold: Hold, state, reason: Option<String>, kept: Option<PathBuf>| {
            let recorded = place.update(&root, |slot| {
                if let Some(p) = slot.as_mut() {
                    p.state = state;
                    p.reason.clone_from(&reason);
                    p.kept_file.clone_from(&kept);
                }
            });
            drop(hold);
            match recorded {
                Err(error) => {
                    // Not recorded as finished: it is looked at again, and
                    // said as waiting meanwhile, never as saved over and over.
                    log::warn!("RetroArch settings: the journal could not be updated: {error}");
                    return item(
                        WaitingState::Waiting,
                        Some("the result could not be recorded yet; EmuWiz tries again".into()),
                        kept,
                        true,
                    );
                }
                Ok(()) if state != WaitingState::Waiting => {
                    place.finished(&root);
                    remove_launch_copy(&part.copy, &root);
                }
                Ok(()) => {}
            }
            item(state, reason, kept, true)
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
            out.push(finish(hold, WaitingState::CopyGone, None, None));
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
            override_paths: part.override_paths.clone(),
            absent_at_launch: part.absent_at_launch,
            template: if part.absent_at_launch {
                read_regular(&root.join(TEMPLATE_FILE))
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_default()
            } else {
                String::new()
            },
        };
        // Checked again with the lock held (it may have waited): RetroArch
        // from this launch, or the player's own, may be open by now.
        let recheck = || {
            closed(&part).map_err(str::to_string)?;
            own_settings_free(&part.real)
        };
        let outcome = write_back_checked(&w, &recheck);
        let (state, reason, kept) = state_of(&outcome);
        out.push(finish(hold, state, reason, kept));
    }
    out
}

#[cfg(test)]
#[path = "pending_tests.rs"]
mod tests;
