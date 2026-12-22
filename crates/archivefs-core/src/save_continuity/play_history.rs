//! Play history: what EmuWiz itself started, when, on which emulator, and
//! how it ended. Local only: nothing here talks to the network.
//!
//! There is no second recorder. Play history is a view of the play-session
//! journal ([`super::session`]): one record per launch Blue starts, kept in
//! `<save-continuity>/sessions/`. Save safety reads the same records (crash
//! and clean-exit detection, recovery, [`super::session::preceding_session`]),
//! so they are **always** written. This module decides what is kept once a
//! session is over and what is shown:
//!
//! - **Save-safety records** ([`operational_keep`]) are never removed: every
//!   session not over yet, and the newest finished one of each emulator and
//!   profile on each device (what the next status is decided from). That is
//!   at most one finished record per emulator, so it never grows into a
//!   history.
//! - **An on/off switch.** Recording is on unless the person switched it off.
//!   Off is the presence of one file, [`RECORDING_OFF_MARKER`], in the
//!   save-continuity folder; it lists the records there when it was switched
//!   off. While off, nothing is shown, and each time a session is over every
//!   finished record made since goes except the save-safety ones: nothing
//!   accumulates. What was recorded before switching off stays until it is
//!   cleared. Switching on hides what was kept while it was off.
//! - **Clearing.** [`PlayHistory::clear`] takes every finished record out of
//!   play history: the record is removed, or, for a save-safety record, kept
//!   and hidden (named in [`HIDDEN_LIST`]). A session still open is kept
//!   and still shown. Only regular files in `sessions/` with a record's exact
//!   name are removed, never a link, a folder or a file of another name. Each
//!   is first renamed, without replacing anything, to a private staging name
//!   inside the same folder and only removed if it is still the very file
//!   that was examined. The switch is kept.
//! - **A bound.** [`PlayHistory::trim`] keeps the newest
//!   [`PlayHistoryLimits::max_records`] records within
//!   [`PlayHistoryLimits::max_bytes`], removing the oldest finished ones
//!   first by the same route, never a save-safety record. The journal calls
//!   it whenever a session is over.
//! - **A reader.** [`PlayHistory::recent`] and [`PlayHistory::recently_played`]
//!   give a plain view of each launch for History, Home and the CLI. They
//!   read only; a damaged or partly written file is skipped, never fatal.

use super::session::{
    SESSION_FORMAT_VERSION, SessionEnd, SessionJournal, SessionRecord, SessionState,
    read_recorded_sessions_named,
};
use super::{ContinuityError, io};
use crate::patch_manager::anchored_fs::{DirectoryHandle, DirectoryIdentity, EntryKind};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Present in the save-continuity folder when the person switched play
/// history off. Its presence is the whole preference; it lists, one per
/// line, the records there were when it was switched off.
pub const RECORDING_OFF_MARKER: &str = "play-history-off";
/// In the save-continuity folder: records kept that play history does not
/// show (cleared, or kept while it was off), one name per line.
pub const HIDDEN_LIST: &str = "play-history-hidden";
/// A list of record names larger than this is not read.
const MAX_LIST_BYTES: u64 = 4 * 1024 * 1024;
const SESSIONS: &str = "sessions";
const OPEN_LIST: &str = "sessions-open";
/// Private name a record is given in `sessions/` just before it is removed.
const STAGED_PREFIX: &str = ".clearing-";
/// A record file larger than this is not read; it is not a record EmuWiz
/// wrote and counts as damaged.
const MAX_RECORD_BYTES: u64 = 8 * 1024 * 1024;

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayHistoryLimits {
    pub max_records: usize,
    pub max_bytes: u64,
}

impl Default for PlayHistoryLimits {
    fn default() -> Self {
        // The save-continuity status looks at the newest 500 sessions; keep
        // comfortably more than that.
        Self {
            max_records: 1000,
            max_bytes: 32 * 1024 * 1024,
        }
    }
}

/// How one launch went, as far as EmuWiz saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayOutcome {
    /// Asked for; no emulator process seen yet.
    Starting,
    /// The emulator process is running (or EmuWiz closed before it ended
    /// and has not looked since).
    Running,
    /// EmuWiz saw it end normally.
    Exited,
    /// EmuWiz saw it end with an error, a signal or a crash record.
    ExitedAbnormally,
    /// No emulator process was ever started.
    FailedToStart,
    /// The process is gone and EmuWiz did not see how it ended.
    EndNotSeen,
}

/// One launch, for a list. Built from a session record; no file paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlayEntry {
    pub session_id: String,
    /// The Library game, when the launch came from one.
    pub library_id: Option<i64>,
    pub title: String,
    /// Emulator or route; empty when it was not known.
    pub emulator: String,
    pub core: Option<String>,
    pub requested_unix: i64,
    pub started_unix: Option<i64>,
    pub ended_unix: Option<i64>,
    pub duration_seconds: Option<i64>,
    pub outcome: PlayOutcome,
    /// The journal's own one-line wording of the outcome.
    pub outcome_words: String,
}

impl PlayEntry {
    pub fn from_record(record: &SessionRecord) -> Self {
        let outcome = match record.state {
            SessionState::Requested => PlayOutcome::Starting,
            SessionState::Started => PlayOutcome::Running,
            SessionState::NeverStarted => PlayOutcome::FailedToStart,
            SessionState::EndNotSeen => PlayOutcome::EndNotSeen,
            SessionState::Ended => {
                if record.end.as_ref().is_some_and(|end| end.abnormal()) {
                    PlayOutcome::ExitedAbnormally
                } else {
                    PlayOutcome::Exited
                }
            }
        };
        Self {
            session_id: record.session_id.clone(),
            library_id: record.game.library_id,
            title: record.game.title.clone(),
            emulator: record.launch.emulator.clone(),
            core: record.launch.core.clone(),
            requested_unix: record.requested_unix,
            started_unix: record.started_unix,
            ended_unix: record.ended_unix,
            duration_seconds: record.duration_seconds(),
            outcome,
            outcome_words: record.status_line(),
        }
    }
}

/// What is stored, for a confirmation ("N entries will be removed").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct HistorySummary {
    /// Entries [`PlayHistory::clear`] would remove now.
    pub clearable: usize,
    /// Sessions still open (a game running now); kept by clearing.
    pub open: usize,
    /// Record files that cannot be read as a record. Not shown; clearing
    /// removes them too.
    pub unreadable: usize,
}

/// What [`PlayHistory::clear`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ClearOutcome {
    /// Entries play history no longer shows.
    pub removed: usize,
    /// Open sessions, kept (and still shown).
    pub kept_open: usize,
    /// Finished save-safety records ([`operational_keep`]): kept, not shown.
    pub kept_for_save_safety: usize,
    /// Records that could not be removed (each was left as it was).
    pub failed: usize,
}

/// Whether play history is kept under the save-continuity folder `root`.
/// On unless switched off. If the switch cannot be examined, the answer is
/// "off": no history is kept or shown against a choice that cannot be read.
/// Sessions are recorded for save safety either way.
pub fn recording_enabled(root: &Path) -> bool {
    match std::fs::symlink_metadata(root.join(RECORDING_OFF_MARKER)) {
        Ok(_) => false,
        Err(error) => error.kind() == std::io::ErrorKind::NotFound,
    }
}

/// A record's exact file name: `<12 digits>-<9 digits>-<16 hex>.json`.
fn is_record_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    let parts: Vec<&str> = stem.split('-').collect();
    matches!(parts.as_slice(), [seconds, order, id]
        if seconds.len() == 12 && seconds.bytes().all(|b| b.is_ascii_digit())
            && order.len() == 9 && order.bytes().all(|b| b.is_ascii_digit())
            && id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The record name inside a staged name, if it is one.
fn staged_original(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(STAGED_PREFIX)?;
    // `<pid>-<counter>-<record name>`
    let mut parts = rest.splitn(3, '-');
    let (pid, counter, original) = (parts.next()?, parts.next()?, parts.next()?);
    (pid.bytes().all(|b| b.is_ascii_digit())
        && counter.bytes().all(|b| b.is_ascii_digit())
        && is_record_name(original))
    .then_some(original)
}

/// Who a session's record answers for in save safety: what
/// [`super::session::preceding_session`] looks the last session up by (the
/// device, and the emulator and profile ignoring case), per record format.
type Scope = (u32, String, String, String);

/// What a record file's content says about removing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Content {
    /// A session not over yet: never removed.
    Open,
    /// A finished session.
    Finished,
    /// Not readable as a record.
    Unreadable,
}

fn judge(bytes: &[u8]) -> Content {
    // Judged on the state field alone, so a record written by a newer
    // EmuWiz with more fields is still recognised as open. Only the states
    // this build knows to be final count as finished: a state added by a
    // newer build is treated as still open and never removed.
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Content::Unreadable;
    };
    match value.get("state").and_then(serde_json::Value::as_str) {
        Some("ended" | "never_started" | "end_not_seen") => Content::Finished,
        Some(_) => Content::Open,
        None => Content::Unreadable,
    }
}

/// The scope of a finished record that save safety may take as the last
/// session of its emulator. `None` for an open record, one that never
/// started (save safety passes over those), or one this build's own reader
/// would not read.
fn scope_of(bytes: &[u8]) -> Option<Scope> {
    let value = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    let format = u32::try_from(value.get("format_version")?.as_u64()?).ok()?;
    if format == SESSION_FORMAT_VERSION {
        // Exactly as the save-safety reader reads it.
        let record: SessionRecord = serde_json::from_value(value).ok()?;
        return matches!(record.state, SessionState::Ended | SessionState::EndNotSeen).then(|| {
            let (device, emulator, profile) = safety_scope(&record);
            (format, device, emulator, profile)
        });
    }
    // Another build's format: by the same fields, so that build keeps its
    // own last session too.
    let text = |field: Option<&serde_json::Value>| {
        field
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase()
    };
    let state = value.get("state").and_then(serde_json::Value::as_str);
    matches!(state, Some("ended" | "end_not_seen")).then(|| {
        let launch = value.get("launch");
        (
            format,
            value
                .get("device_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
            text(launch.and_then(|launch| launch.get("emulator"))),
            text(launch.and_then(|launch| launch.get("profile"))),
        )
    })
}

/// One record file, as far as keeping or removing it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Examined {
    content: Content,
    scope: Option<Scope>,
}

/// Reads a regular file by name, with its identity.
fn read_entry(
    directory: &DirectoryHandle,
    name: &OsStr,
) -> std::io::Result<(Examined, (u64, u64))> {
    let file = directory.open_file(name)?;
    let metadata = file.metadata()?;
    let identity = (metadata.dev(), metadata.ino());
    if metadata.len() > MAX_RECORD_BYTES {
        let examined = Examined {
            content: Content::Unreadable,
            scope: None,
        };
        return Ok((examined, identity));
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes)?;
    let examined = Examined {
        content: judge(&bytes),
        scope: scope_of(&bytes),
    };
    Ok((examined, identity))
}

/// The records save safety needs, by name: every session not over yet (or
/// in a state this build does not know), and for each [`Scope`] the newest
/// finished one, which is what [`super::session::preceding_session`] decides
/// the next status from. Over those records it answers exactly as over the
/// whole store: an older record of a scope is never looked at while a newer
/// finished one exists, and records that never started are passed over.
/// `records` is oldest first, as record names sort.
fn operational_keep(records: &[(String, Examined)]) -> HashSet<String> {
    let mut newest: HashMap<&Scope, &str> = HashMap::new();
    let mut keep = HashSet::new();
    for (name, examined) in records.iter().rev() {
        if examined.content == Content::Open {
            keep.insert(name.clone());
        } else if let Some(scope) = &examined.scope {
            if scope.0 != SESSION_FORMAT_VERSION {
                // Another build's finished session: that build may look up
                // its last session by fields this build does not know, so
                // none of its records are removed here.
                keep.insert(name.clone());
            } else {
                newest.entry(scope).or_insert(name);
            }
        }
    }
    keep.extend(newest.into_values().map(str::to_string));
    keep
}

/// Record names listed one per line in the file at `path`: empty when there
/// is no such file, `None` when there is one that cannot be read as a list
/// (a link, a folder, too large, unreadable).
fn read_names(path: &Path) -> Option<HashSet<String>> {
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(HashSet::new()),
        Err(_) => return None,
    };
    let metadata = file.metadata().ok()?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_LIST_BYTES {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_LIST_BYTES + 1)
        .read_to_string(&mut text)
        .ok()?;
    Some(
        text.lines()
            .filter(|name| is_record_name(name))
            .map(str::to_string)
            .collect(),
    )
}

fn names_text<'a>(names: impl IntoIterator<Item = &'a String>) -> Vec<u8> {
    let mut names: Vec<&String> = names.into_iter().collect();
    names.sort();
    names.dedup();
    let mut text = String::new();
    for name in names {
        text.push_str(name);
        text.push('\n');
    }
    text.into_bytes()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Removal {
    Removed,
    KeptOpen,
    /// Not a regular file, or gone already: nothing was done.
    Skipped,
}

/// Removes one record, by the safe route: examine it, rename it (never
/// replacing anything) to a staging name, and remove the staged file only
/// if it is still the file that was examined.
fn remove_record(directory: &DirectoryHandle, name: &str) -> std::io::Result<Removal> {
    let os_name = OsStr::new(name);
    match directory.lstat(os_name)? {
        Some(EntryKind::RegularFile { .. }) => {}
        _ => return Ok(Removal::Skipped),
    }
    let (Examined { content, .. }, identity) = match read_entry(directory, os_name) {
        Ok(read) => read,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Removal::Skipped),
        Err(error) => return Err(error),
    };
    if content == Content::Open {
        return Ok(Removal::KeptOpen);
    }
    let staged = format!(
        "{STAGED_PREFIX}{}-{}-{name}",
        std::process::id(),
        STAGE_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let os_staged = OsStr::new(&staged);
    match directory.rename_no_replace(os_name, os_staged) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Removal::Skipped),
        Err(error) => return Err(error),
    }
    let (Examined { content: now, .. }, staged_identity) = match read_entry(directory, os_staged) {
        Ok(read) => read,
        // Another clear or trim settled the staged copy first (removed it,
        // or put an open record back): nothing is lost and nothing failed.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Removal::Skipped),
        Err(error) => return Err(error),
    };
    if staged_identity == identity || now != Content::Open {
        // The file examined, or a later version of a record that was
        // already finished (a finished session never reopens).
        directory.unlink(os_staged)?;
        return Ok(Removal::Removed);
    }
    // Rewritten as open in between: put it back. If a newer version has
    // taken the name since, that one is current and this copy is stale.
    match directory.rename_no_replace(os_staged, os_name) {
        Ok(()) => Ok(Removal::KeptOpen),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            directory.unlink(os_staged)?;
            Ok(Removal::KeptOpen)
        }
        Err(error) => Err(error),
    }
}

/// Settles a staged file an interrupted removal left behind: an open
/// session goes back under its own name; anything else is removed.
fn settle_staged(directory: &DirectoryHandle, staged: &str, original: &str) {
    let os_staged = OsStr::new(staged);
    if !matches!(
        directory.lstat(os_staged),
        Ok(Some(EntryKind::RegularFile { .. }))
    ) {
        return;
    }
    match read_entry(directory, os_staged).map(|(examined, _)| examined.content) {
        Ok(Content::Open) => match directory.rename_no_replace(os_staged, OsStr::new(original)) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = directory.unlink(os_staged);
            }
            _ => {}
        },
        Ok(_) => {
            let _ = directory.unlink(os_staged);
        }
        Err(_) => {}
    }
}

/// Which recorded sessions a view beside play history (the Save Continuity
/// page, `continuity sessions`) may show with their game. A session is
/// shown with its game while play history shows it, while it is still open
/// (a game running now), or while it is an unresolved save-safety matter:
/// it needs attention (an abnormal or unseen end, a save gone missing) and
/// it is the session the save-continuity status is decided from, the newest
/// one of its emulator and profile on its device that started
/// ([`super::session::preceding_session`]). Every other session is shown by
/// its emulator and [`safety_outcome`] only. If what play history hides
/// cannot be read, no game is shown but those exceptions.
pub struct TitleVisibility {
    /// Record names play history does not show; `None`: it shows nothing.
    hidden: Option<HashSet<String>>,
}

/// Who a session answers for in save safety: its device, and its emulator
/// and profile ignoring case, as [`super::session::preceding_session`] and
/// [`operational_keep`] look sessions up.
fn safety_scope(record: &SessionRecord) -> (String, String, String) {
    (
        record.device_id.clone(),
        record.launch.emulator.to_ascii_lowercase(),
        record.launch.profile.to_ascii_lowercase(),
    )
}

impl TitleVisibility {
    /// For each of `newest_first` (as the journal lists sessions, newest
    /// first), whether its game may be shown.
    pub fn games_shown(&self, newest_first: &[SessionRecord]) -> Vec<bool> {
        let mut seen = HashSet::new();
        newest_first
            .iter()
            .map(|record| {
                // The first started session of a scope is the one the
                // status is decided from; never-started ones are skipped.
                let decides =
                    record.state != SessionState::NeverStarted && seen.insert(safety_scope(record));
                matches!(
                    record.state,
                    SessionState::Requested | SessionState::Started
                ) || (decides && record.needs_attention())
                    || self.hidden.as_ref().is_some_and(|hidden| {
                        !hidden.contains(&SessionJournal::record_file_name(record))
                    })
            })
            .collect()
    }
}

/// What a session means for save safety, in plain words, for a view that
/// does not show its game. The same distinctions the save-continuity
/// status draws ([`super::session::preceding_session`]): a clean close only
/// when the saves were compared afterwards.
pub fn safety_outcome(record: &SessionRecord) -> &'static str {
    match (&record.state, &record.end) {
        (SessionState::Requested | SessionState::Started, _) => "Session in progress",
        // The person forced the close through EmuWiz: the last in-game save
        // may not have been written. Never "cleanly", never just "unknown".
        _ if record.forced_by_emuwiz() => "Closed by force",
        _ if record.save_write_failed().is_some() => "A save was not written",
        (SessionState::Ended, Some(SessionEnd::Clean)) if record.saves_after.is_some() => {
            "Shut down cleanly"
        }
        (SessionState::Ended, Some(end)) if end.abnormal() => "Ended unexpectedly",
        _ => "Save status unknown",
    }
}

/// The snapshots still held, read once for a whole list of sessions.
pub fn held_snapshots(store: Option<&super::store::SnapshotStore>) -> HashSet<String> {
    store
        .map(|store| {
            store
                .list()
                .into_iter()
                .map(|manifest| manifest.snapshot_id)
                .collect()
        })
        .unwrap_or_default()
}

/// Whether a snapshot taken for this session is still held (one of
/// [`held_snapshots`]): a recovery point for its saves.
pub fn recovery_available(record: &SessionRecord, held: &HashSet<String>) -> bool {
    record.snapshots.iter().any(|id| held.contains(id))
}

pub struct PlayHistory {
    root: PathBuf,
    limits: PlayHistoryLimits,
}

impl PlayHistory {
    /// Play history in the person's own save-continuity folder.
    pub fn open_default() -> Result<Self, ContinuityError> {
        let root = super::default_root().map_err(|error| ContinuityError::Io(error.to_string()))?;
        Ok(Self::at(root))
    }

    /// Play history under the save-continuity folder `root`.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            limits: PlayHistoryLimits::default(),
        }
    }

    pub fn with_limits(mut self, limits: PlayHistoryLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn limits(&self) -> PlayHistoryLimits {
        self.limits
    }

    pub fn is_enabled(&self) -> bool {
        recording_enabled(&self.root)
    }

    /// Switches recording on or off. Off keeps what is stored and notes
    /// which records those are; on removes only the switch file (and refuses
    /// one that is not a regular file), after hiding what was kept while off.
    pub fn set_enabled(&self, enabled: bool) -> Result<(), ContinuityError> {
        let marker = self.root.join(RECORDING_OFF_MARKER);
        if enabled {
            return match std::fs::symlink_metadata(&marker) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(io("cannot examine", &marker, error)),
                Ok(metadata) if metadata.file_type().is_file() => {
                    // Kept while off for save safety only: never shown.
                    let before = read_names(&marker).unwrap_or_default();
                    let present = self.present_names();
                    let made_while_off = present.iter().filter(|name| !before.contains(*name));
                    self.hide(made_while_off.cloned().collect(), &present)?;
                    std::fs::remove_file(&marker)
                        .map_err(|error| io("cannot remove", &marker, error))?;
                    sync_folder(&self.root);
                    Ok(())
                }
                Ok(_) => Err(ContinuityError::Refused(format!(
                    "{} is not a regular file; it was left as it is",
                    marker.display()
                ))),
            };
        }
        match std::fs::symlink_metadata(&marker) {
            // Already off: the list of what came before stays as it was.
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io("cannot examine", &marker, error)),
        }
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)
            .map_err(|error| io("cannot create", &self.root, error))?;
        // Written whole under a private name, then published without
        // replacing anything: the switch is never seen half-written.
        let work = self.root.join(format!(
            ".{RECORDING_OFF_MARKER}.{}-{}.part",
            std::process::id(),
            STAGE_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&work)
            .and_then(|mut file| {
                std::io::Write::write_all(&mut file, &names_text(&self.present_names()))?;
                file.sync_all()
            });
        if let Err(error) = written {
            let _ = std::fs::remove_file(&work);
            return Err(io("cannot write", &work, error));
        }
        let published = std::fs::hard_link(&work, &marker);
        // The work file was created by this call.
        let _ = std::fs::remove_file(&work);
        match published {
            Ok(()) => {
                sync_folder(&self.root);
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(io("cannot create", &marker, error)),
        }
    }

    /// Records not shown: `None` when that cannot be read, so nothing is.
    fn hidden(&self) -> Option<HashSet<String>> {
        read_names(&self.root.join(HIDDEN_LIST))
    }

    /// Adds `names` to the records not shown. The list is rewritten whole
    /// and keeps only names still in `present`.
    fn hide(
        &self,
        names: HashSet<String>,
        present: &HashSet<String>,
    ) -> Result<(), ContinuityError> {
        // A list that cannot be read is never replaced: the names in it
        // would be lost and those entries shown again.
        let Some(mut hidden) = self.hidden() else {
            return Err(ContinuityError::Refused(
                "the list of hidden play history entries cannot be read, so nothing was changed"
                    .into(),
            ));
        };
        hidden.extend(names);
        hidden.retain(|name| present.contains(name));
        let path = self.root.join(HIDDEN_LIST);
        if hidden.is_empty() && std::fs::symlink_metadata(&path).is_err() {
            return Ok(());
        }
        super::write_state_file(&path, &names_text(&hidden))
    }

    /// While switched off, the records there were when it was switched off.
    /// `None` while on.
    fn kept_from_before_off(&self) -> Option<HashSet<String>> {
        (!self.is_enabled())
            .then(|| read_names(&self.root.join(RECORDING_OFF_MARKER)).unwrap_or_default())
    }

    /// Which records count as play history now (for counting and clearing):
    /// not hidden and, while off, recorded before it was switched off.
    /// `None` when the hidden list cannot be read.
    fn listed(&self) -> Option<impl Fn(&str) -> bool> {
        let hidden = self.hidden()?;
        let before_off = self.kept_from_before_off();
        Some(move |name: &str| {
            !hidden.contains(name)
                && before_off
                    .as_ref()
                    .is_none_or(|before| before.contains(name))
        })
    }

    /// Which sessions other views may show with their game.
    pub fn title_visibility(&self) -> TitleVisibility {
        TitleVisibility {
            hidden: self.shown(),
        }
    }

    /// What is shown: nothing while off, otherwise every record not hidden.
    fn shown(&self) -> Option<HashSet<String>> {
        if self.is_enabled() {
            self.hidden()
        } else {
            None
        }
    }

    /// The newest `limit` launches, newest first. Reads only; never creates
    /// a folder. Damaged files are skipped. Nothing while recording is off.
    pub fn recent(&self, limit: usize) -> Vec<PlayEntry> {
        let Some(hidden) = self.shown() else {
            return Vec::new();
        };
        read_recorded_sessions_named(&self.root, limit, &|name| !hidden.contains(name))
            .iter()
            .map(PlayEntry::from_record)
            .collect()
    }

    /// The most recent launch of each Library game that got as far as
    /// starting an emulator, newest first, at most `limit` games. For
    /// "recently played". Launches with no Library game are left out.
    /// Nothing while recording is off.
    pub fn recently_played(&self, limit: usize) -> Vec<PlayEntry> {
        let Some(hidden) = self.shown() else {
            return Vec::new();
        };
        let mut seen = HashSet::new();
        read_recorded_sessions_named(&self.root, self.limits.max_records, &|name| {
            !hidden.contains(name)
        })
        .iter()
        .map(PlayEntry::from_record)
        .filter(|entry| {
            !matches!(
                entry.outcome,
                PlayOutcome::FailedToStart | PlayOutcome::Starting
            )
        })
        .filter(|entry| entry.library_id.is_some_and(|id| seen.insert(id)))
        .take(limit)
        .collect()
    }

    /// The `sessions/` folder, opened and checked to be a real directory.
    /// `None` when there is none yet (nothing recorded).
    fn sessions(&self) -> Result<Option<DirectoryHandle>, ContinuityError> {
        let path = self.root.join(SESSIONS);
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io("cannot examine", &path, error)),
        };
        if !metadata.file_type().is_dir() {
            return Err(ContinuityError::Refused(format!(
                "{} is not a folder; nothing was changed",
                path.display()
            )));
        }
        DirectoryHandle::open_verified(&path, DirectoryIdentity::of_metadata(&metadata))
            .map(Some)
            .map_err(|error| io("cannot open", &path, error))
    }

    /// Names in `sessions/`, sorted (oldest record first).
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root.join(SESSIONS))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        names
    }

    /// Record names in `sessions/`, whatever the files are.
    fn present_names(&self) -> HashSet<String> {
        self.names()
            .into_iter()
            .filter(|name| is_record_name(name))
            .collect()
    }

    /// The record files (regular files with a record's name) and their
    /// sizes, oldest first.
    fn record_files(&self, directory: &DirectoryHandle) -> Vec<(String, u64)> {
        self.names()
            .into_iter()
            .filter(|name| is_record_name(name))
            .filter_map(|name| match directory.lstat(OsStr::new(&name)) {
                Ok(Some(EntryKind::RegularFile { len })) => Some((name, len)),
                _ => None,
            })
            .collect()
    }

    /// Reads each record file once. One that cannot be read now is left out
    /// (and so never removed on the strength of this reading).
    fn examine(
        &self,
        directory: &DirectoryHandle,
        files: &[(String, u64)],
    ) -> Vec<(String, Examined)> {
        files
            .iter()
            .filter_map(|(name, _)| {
                #[cfg(test)]
                if tests::examine_fails_for(name) {
                    return None;
                }
                read_entry(directory, OsStr::new(name))
                    .ok()
                    .map(|(examined, _)| (name.clone(), examined))
            })
            .collect()
    }

    /// Drops the journal's "not over" mark for a record that was removed.
    /// Only an empty regular file of the record's own name is removed.
    fn unlist(&self, name: &str) {
        let folder = self.root.join(OPEN_LIST);
        // Never through a linked folder.
        if !std::fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.file_type().is_dir()) {
            return;
        }
        let listed = folder.join(name);
        if std::fs::symlink_metadata(&listed)
            .is_ok_and(|metadata| metadata.file_type().is_file() && metadata.len() == 0)
        {
            let _ = std::fs::remove_file(&listed);
        }
    }

    /// Counts what clearing would take out of play history. Reads only.
    /// Save-safety records already hidden are not counted.
    pub fn summary(&self) -> HistorySummary {
        let mut summary = HistorySummary::default();
        let Some(listed) = self.listed() else {
            return summary;
        };
        let Ok(Some(directory)) = self.sessions() else {
            return summary;
        };
        for (name, _) in self.record_files(&directory) {
            if !listed(&name) {
                continue;
            }
            let Ok((examined, _)) = read_entry(&directory, OsStr::new(&name)) else {
                continue;
            };
            match examined.content {
                Content::Open => summary.open += 1,
                Content::Finished => summary.clearable += 1,
                Content::Unreadable => {
                    summary.clearable += 1;
                    summary.unreadable += 1;
                }
            }
        }
        summary
    }

    /// Takes every finished record out of play history. Save-safety records
    /// ([`operational_keep`]) are kept and hidden, every other finished one
    /// is removed. Open sessions and the switch stay as they are.
    pub fn clear(&self) -> Result<ClearOutcome, ContinuityError> {
        let mut outcome = ClearOutcome::default();
        let Some(directory) = self.sessions()? else {
            return Ok(outcome);
        };
        self.settle_staged_in(&directory);
        let listed_before = self.listed();
        let was_listed = |name: &str| listed_before.as_ref().is_none_or(|listed| listed(name));
        let examined = self.examine(&directory, &self.record_files(&directory));
        let keep = operational_keep(&examined);
        let finished: HashSet<String> = examined
            .iter()
            .filter(|(_, examined)| examined.content != Content::Open)
            .map(|(name, _)| name.clone())
            .collect();
        outcome.kept_open = examined.len() - finished.len();
        if finished.is_empty() {
            return Ok(outcome);
        }
        // Hidden first: if clearing stops part-way, nothing it was asked to
        // clear is shown again. Nothing is removed unless this is written.
        self.hide(finished, &self.present_names())?;
        for (name, examined) in &examined {
            if examined.content == Content::Open {
                continue;
            }
            if keep.contains(name) {
                outcome.kept_for_save_safety += 1;
                outcome.removed += usize::from(was_listed(name));
                continue;
            }
            match remove_record(&directory, name) {
                Ok(Removal::Removed) => {
                    outcome.removed += usize::from(was_listed(name));
                    self.unlist(name);
                }
                Ok(Removal::KeptOpen) => outcome.kept_open += 1,
                Ok(Removal::Skipped) => {}
                Err(error) => {
                    log::warn!("play history: a record could not be removed: {error}");
                    outcome.failed += 1;
                }
            }
        }
        let _ = directory.sync();
        // Only names still there need to stay hidden.
        if let Err(error) = self.hide(HashSet::new(), &self.present_names()) {
            log::warn!("play history: the hidden list could not be tidied: {error}");
        }
        Ok(outcome)
    }

    /// Removes what play history does not keep, oldest first, never a
    /// save-safety record ([`operational_keep`]) or an open session. While
    /// on, that is what brings the store back within its limits (even if
    /// save-safety records alone exceed them). While off, it is every
    /// finished record made since it was switched off, so nothing
    /// accumulates. Returns how many were removed.
    pub fn trim(&self) -> Result<usize, ContinuityError> {
        let Some(directory) = self.sessions()? else {
            return Ok(0);
        };
        self.settle_staged_in(&directory);
        let files = self.record_files(&directory);
        // Switched off but the list of earlier records cannot be read:
        // those must stay until cleared, so nothing is removed.
        if !self.is_enabled() && read_names(&self.root.join(RECORDING_OFF_MARKER)).is_none() {
            return Ok(0);
        }
        let before_off = self.kept_from_before_off();
        let mut count = files.len();
        let mut bytes: u64 = files.iter().map(|(_, len)| *len).sum();
        let within = |count: usize, bytes: u64| {
            before_off.is_none()
                && count <= self.limits.max_records
                && bytes <= self.limits.max_bytes
        };
        if within(count, bytes) {
            return Ok(0);
        }
        let examined = self.examine(&directory, &files);
        let keep = operational_keep(&examined);
        // Only a record read in this pass is removed: one that could not be
        // read might be the newest of its emulator.
        let read_now: HashSet<&str> = examined.iter().map(|(name, _)| name.as_str()).collect();
        let mut removed = 0;
        for (name, len) in files {
            if within(count, bytes) {
                break;
            }
            if !read_now.contains(name.as_str())
                || keep.contains(&name)
                || before_off
                    .as_ref()
                    .is_some_and(|before| before.contains(&name))
            {
                continue;
            }
            match remove_record(&directory, &name) {
                Ok(Removal::Removed) => {
                    self.unlist(&name);
                    removed += 1;
                    count -= 1;
                    bytes = bytes.saturating_sub(len);
                }
                Ok(Removal::Skipped) => {
                    count -= 1;
                    bytes = bytes.saturating_sub(len);
                }
                Ok(Removal::KeptOpen) => {}
                Err(error) => {
                    log::warn!("play history: an old record could not be removed: {error}");
                }
            }
        }
        if removed > 0 {
            let _ = directory.sync();
        }
        Ok(removed)
    }

    fn settle_staged_in(&self, directory: &DirectoryHandle) {
        for name in self.names() {
            if let Some(original) = staged_original(&name) {
                settle_staged(directory, &name, original);
            }
        }
    }
}

fn sync_folder(folder: &Path) {
    if let Ok(handle) = std::fs::File::open(folder) {
        let _ = handle.sync_all();
    }
}

#[cfg(test)]
#[path = "tests/play_history.rs"]
mod tests;
