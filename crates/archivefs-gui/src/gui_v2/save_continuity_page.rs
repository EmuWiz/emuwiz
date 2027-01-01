//! The play sessions EmuWiz itself recorded, and the save snapshots it
//! holds. Looking only.
//!
//! Everything shown comes from two places written by EmuWiz: the session
//! journal (one record per launch from EmuWiz, see `session_tracking`) and
//! the snapshot store. Nothing is inferred from an emulator's own history
//! files, from file times or from what is installed. A session that was
//! never recorded is not shown, and a recorded session says only what was
//! observed: it does not claim the game loaded or was played.
//!
//! The page reads and never writes: it does not settle open sessions, take
//! snapshots, restore anything or create the folder it reads. The one thing
//! written from here is the person's own word that a game worked
//! ([`State::confirm`]), and only when they press the button for it. That
//! word is kept beside the library ([`archivefs_core::confirmed_playback`]),
//! where clearing the play history does not reach it.
//!
//! Sessions follow play history's rule for games
//! ([`archivefs_core::save_continuity::play_history::TitleVisibility`]):
//! while play history is off, or after it was cleared, a kept session shows
//! only its emulator and what it means for save safety, never its game,
//! unless it is still running or needs attention.

use super::guidance::GuidanceCategory;
use super::played_page::{did_not_start, played_at};
use crate::ui::components::{self as widgets, ActionStyle, StatusTone};
use archivefs_core::confirmed_playback::{Confirmation, ConfirmedPlayback, Setup};
use archivefs_core::save_continuity::play_history::{
    PlayHistory, held_snapshots, recovery_available, safety_outcome,
};
use archivefs_core::save_continuity::ran_with::Standing;
use archivefs_core::save_continuity::session::{
    SaveChange, SaveTracking, SessionEnd, SessionJournal, SessionRecord, SessionState,
    read_recorded_sessions,
};
use archivefs_core::save_continuity::status::Advisory;
use archivefs_core::save_continuity::store::{CaptureReason, SnapshotStore};
use archivefs_core::save_continuity::workflow::{Timeline, TimelineEntry, timelines};
use eframe::egui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

/// Said for a session one of whose snapshots is still held. The page only
/// looks, so it names no action: nothing here can put a snapshot back.
const SNAPSHOT_KEPT: &str =
    "A snapshot taken for this session is kept. This page cannot put it back yet.";

/// How many sessions are shown, newest first.
const SESSIONS_SHOWN: usize = 50;
/// How many a game's own plays are counted from: all that are kept.
const SESSIONS_COUNTED: usize = 1000;
/// What was read is read again after this, while a page shows it: a game
/// closed since then is in it.
const READ_AGAIN: Duration = Duration::from_secs(15);

/// One game's plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Plays {
    pub last: i64,
    pub count: usize,
    /// The newest play that is over: the one the person may say worked.
    pub finished: Option<String>,
    /// What that play was started with.
    pub finished_with: Option<Setup>,
    /// The person's own word that the game worked: for what it is played
    /// with now, if there is one, else the newest.
    pub confirmed: Option<Confirmation>,
    /// How the emulator and core of that word compare with those of now.
    pub standing: Standing,
    /// The newest finished play has its answer already.
    pub finished_answered: bool,
}

impl Default for Plays {
    fn default() -> Self {
        Self {
            last: 0,
            count: 0,
            finished: None,
            finished_with: None,
            confirmed: None,
            standing: Standing::Unknown,
            finished_answered: false,
        }
    }
}

impl Plays {
    /// `given`: newest first. An answer stays whatever happens to the
    /// emulator. It is `Changed` only where a change was seen: in the
    /// confirmed emulator or core, or to another one the game was last
    /// played with. Looks at files: for a worker only.
    fn choose_confirmed(&mut self, given: &[Confirmation]) {
        let last = self.finished_with.as_ref();
        // Which emulator was played last is not on record.
        let last_unknown = last.is_some_and(|last| {
            last.ran_with
                .as_ref()
                .is_none_or(|ran| ran.program.is_script())
        });
        let of_what_is_played: Vec<(&Confirmation, Standing)> = given
            .iter()
            .filter(|one| last.is_none_or(|last| !last.differs_from(&one.setup)))
            .map(|one| (one, one.setup.standing()))
            .collect();
        // One that still holds; else the newest, and what is known of it.
        let current = of_what_is_played
            .iter()
            .find(|(_, standing)| *standing == Standing::Same)
            .or(of_what_is_played.first());
        self.standing = match current {
            Some((_, Standing::Same)) if last_unknown => Standing::Unknown,
            Some((_, standing)) => *standing,
            None => Standing::Changed,
        };
        let current = current.map(|(one, _)| *one);
        self.finished_answered = given
            .iter()
            .any(|one| self.finished_with.as_ref() == Some(&one.setup));
        self.confirmed = current.or(given.first()).cloned();
    }
}

/// Whether the person can say of this launch that the game worked.
pub(super) fn may_be_confirmed(record: &SessionRecord) -> bool {
    matches!(record.state, SessionState::Ended | SessionState::EndNotSeen) && !did_not_start(record)
}

pub(super) struct Loaded {
    pub sessions: Vec<ShownSession>,
    pub saves: Vec<Timeline>,
    /// By Library game, where the game may be shown.
    pub plays: HashMap<i64, Plays>,
    /// The session whose confirmation could not be written just now.
    pub not_kept: Option<String>,
    /// Why the confirmations cannot be read, or one could not be taken back.
    pub problem: Option<String>,
}

/// One recorded session and how much of it may be shown.
pub(super) struct ShownSession {
    pub record: SessionRecord,
    /// Its game may be shown (see the module notes).
    pub game_shown: bool,
    /// A snapshot taken for it is still kept.
    pub recovery_available: bool,
    /// The person said it worked: how what it ran with compares with now.
    pub confirmed: Option<Standing>,
}

impl std::ops::Deref for ShownSession {
    type Target = SessionRecord;

    fn deref(&self) -> &SessionRecord {
        &self.record
    }
}

#[derive(Default)]
pub(super) struct State {
    /// The save-continuity folder. `None` keeps the page inert (tests).
    root: Option<PathBuf>,
    /// The library database: the confirmations are kept beside it. `None`:
    /// only what the session records hold is known (tests).
    library: Option<PathBuf>,
    loading: Option<Receiver<Loaded>>,
    pub(super) loaded: Option<Loaded>,
    asked: Option<Instant>,
    error: Option<String>,
}

impl State {
    /// There is no folder to read (tests, or no profile).
    pub(super) fn is_inert(&self) -> bool {
        self.root.is_none()
    }

    pub(super) fn live() -> Self {
        Self {
            root: archivefs_core::save_continuity::default_root().ok(),
            library: archivefs_core::default_database_path().ok(),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn with_root(root: &Path) -> Self {
        Self {
            root: Some(root.to_path_buf()),
            ..Self::default()
        }
    }

    pub(super) fn reload(&mut self, context: &egui::Context) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.loading = Some(receiver);
        self.asked = Some(Instant::now());
        self.error = None;
        let (context, library) = (context.clone(), self.library.clone());
        let spawned = std::thread::Builder::new()
            .name("emuwiz-save-continuity-page".to_string())
            .spawn(move || {
                let _ = sender.send(load_with(&root, library.as_deref()));
                context.request_repaint();
            });
        if spawned.is_err() {
            self.loading = None;
            self.error = Some("EmuWiz could not start reading the recorded sessions.".to_string());
        }
    }

    /// Keeps the person's word that the game worked in this session, or
    /// takes it back, on a worker; the sessions are then read again.
    pub(super) fn confirm(&mut self, context: &egui::Context, session: &str, worked: bool) {
        let session = session.to_owned();
        self.answer(context, move |root, library| {
            let kept = if worked {
                keep_answer(root, library, &session)
            } else {
                take_back_session(root, library, &session)
            };
            (kept.is_err().then_some(session), None)
        });
    }

    /// Takes back that `game` worked with `setup`, whether or not the play
    /// it was given for is still in the history.
    pub(super) fn take_back(&mut self, context: &egui::Context, game: i64, setup: Setup) {
        self.answer(context, move |root, library| {
            (None, take_back(root, library, game, &setup).err())
        });
    }

    /// Runs `work` on a worker and reads the sessions again. It says which
    /// session's answer was not kept, and what else went wrong.
    fn answer(
        &mut self,
        context: &egui::Context,
        work: impl FnOnce(&Path, Option<&Path>) -> (Option<String>, Option<String>) + Send + 'static,
    ) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let (sender, receiver) = mpsc::channel();
        self.loading = Some(receiver);
        self.asked = Some(Instant::now());
        self.error = None;
        let (context, library) = (context.clone(), self.library.clone());
        let spawned = std::thread::Builder::new()
            .name("emuwiz-confirm-working".to_string())
            .spawn(move || {
                let (not_kept, problem) = work(&root, library.as_deref());
                let mut loaded = load_with(&root, library.as_deref());
                loaded.not_kept = not_kept;
                loaded.problem = problem.or(loaded.problem);
                let _ = sender.send(loaded);
                context.request_repaint();
            });
        if spawned.is_err() {
            self.loading = None;
        }
    }

    pub(super) fn poll(&mut self, context: &egui::Context) {
        if let Some(receiver) = &self.loading {
            match receiver.try_recv() {
                Ok(loaded) => {
                    self.loaded = Some(loaded);
                    self.loading = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.loading = None;
                    self.error =
                        Some("Reading the recorded sessions stopped unexpectedly.".to_string());
                }
            }
        } else if self.error.is_none()
            && (self.loaded.is_none()
                || self
                    .asked
                    .is_some_and(|asked| asked.elapsed() >= READ_AGAIN))
        {
            self.reload(context);
        }
    }
}

/// The device id is only written into new sessions.
fn journal(root: &Path) -> Result<SessionJournal, String> {
    SessionJournal::open(root, "").map_err(|error| error.to_string())
}

fn mark(journal: &SessionJournal, session: &str, worked: bool) -> Result<SessionRecord, String> {
    journal
        .confirm_working(session, worked)
        .map_err(|error| error.to_string())
}

/// Marks the session, and keeps the answer where clearing the play history
/// does not reach it. Both or neither.
fn keep_answer(root: &Path, library: Option<&Path>, session: &str) -> Result<(), String> {
    let journal = journal(root)?;
    let before = journal
        .get(session)
        .map_err(|error| error.to_string())?
        .confirmed_working_unix;
    let record = mark(&journal, session, true)?;
    if let (Some(library), Some(unix)) = (library, record.confirmed_working_unix)
        && let Err(why) = ConfirmedPlayback::beside_database(library).confirm(&record, unix)
    {
        if before.is_none() {
            drop(mark(&journal, session, false));
        }
        return Err(why);
    }
    Ok(())
}

fn take_back_session(root: &Path, library: Option<&Path>, session: &str) -> Result<(), String> {
    let journal = journal(root)?;
    let record = journal.get(session).map_err(|error| error.to_string())?;
    match record.game.library_id {
        Some(game) => take_back(root, library, game, &Setup::from(&record.launch)),
        None => mark(&journal, session, false).map(drop),
    }
}

/// The marks of the sessions go first: one left behind would bring the answer
/// back.
fn take_back(root: &Path, library: Option<&Path>, game: i64, setup: &Setup) -> Result<(), String> {
    let sessions = read_recorded_sessions(root, SESSIONS_COUNTED);
    let store = library.map(ConfirmedPlayback::beside_database);
    let marked = match &store {
        Some(store) => store.sessions_with(game, setup, &sessions)?,
        None => sessions
            .iter()
            .filter(|session| {
                session.game.library_id == Some(game)
                    && session.confirmed_working_unix.is_some()
                    && Setup::from(&session.launch) == *setup
            })
            .map(|session| session.session_id.clone())
            .collect(),
    };
    if !marked.is_empty() {
        let journal = journal(root)?;
        for session in marked {
            mark(&journal, &session, false)?;
        }
    }
    if let Some(store) = store {
        store.withdraw(game, setup)?;
    }
    Ok(())
}

/// What the person confirmed, by Library game and newest first: from the
/// file beside the library, which first takes over what only sessions hold.
fn confirmations(
    library: Option<&Path>,
    sessions: &[SessionRecord],
) -> (HashMap<i64, Vec<Confirmation>>, Option<String>) {
    let why = match library {
        Some(library) => {
            let store = ConfirmedPlayback::beside_database(library);
            match store.take_over(sessions).and_then(|_| store.by_game()) {
                Ok(given) => return (given, None),
                Err(why) => Some(why),
            }
        }
        None => None,
    };
    // Newest first, as the sessions are.
    let mut given: HashMap<i64, Vec<Confirmation>> = HashMap::new();
    for session in sessions {
        if let (Some(game), Some(confirmed_unix)) =
            (session.game.library_id, session.confirmed_working_unix)
        {
            given.entry(game).or_default().push(Confirmation {
                setup: Setup::from(&session.launch),
                confirmed_unix,
            });
        }
    }
    (given, why)
}

/// [`load_with`] without a library: what the sessions alone say.
#[cfg(test)]
pub(super) fn load(root: &Path) -> Loaded {
    load_with(root, None)
}

/// Reads what is recorded under `root`. Creates and changes nothing there; a
/// folder that does not exist yet is simply nothing recorded.
fn load_with(root: &Path, library: Option<&Path>) -> Loaded {
    let store = SnapshotStore::open_existing(root).ok();
    let held = held_snapshots(store.as_ref());
    let sessions = read_recorded_sessions(root, SESSIONS_COUNTED);
    // A copy in quarantine is shown as the identical copy that stayed.
    let stands_for = library
        .and_then(|library| {
            use archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir;
            let journals = default_rename_transaction_dir().ok()?;
            Some(archivefs_core::repair::quarantine_handover::stands_for(
                &journals, library,
            ))
        })
        .unwrap_or_default();
    let shown_as = |id: i64| archivefs_core::repair::quarantine_handover::shown_as(&stands_for, id);
    let shown = PlayHistory::at(root)
        .title_visibility()
        .games_shown(&sessions);
    let mut plays: HashMap<i64, Plays> = HashMap::new();
    for (record, _) in sessions.iter().zip(&shown).filter(|(_, shown)| **shown) {
        if let Some(own) = record.game.library_id
            && !did_not_start(record)
        {
            let game = plays.entry(shown_as(own)).or_default();
            // Newest first.
            game.last = game.last.max(played_at(record));
            game.count += 1;
            // An answer is kept with the copy that was played, so it is not
            // asked about one that is in quarantine now.
            if shown_as(own) == own && game.finished.is_none() && may_be_confirmed(record) {
                game.finished = Some(record.session_id.clone());
                game.finished_with = Some(Setup::from(&record.launch));
            }
        }
    }
    // Not play history: shown also when that is off or was cleared.
    let (given, problem) = confirmations(library, &sessions);
    for (game, given) in &given {
        plays.entry(*game).or_default().choose_confirmed(given);
    }
    Loaded {
        plays,
        not_kept: None,
        problem,
        sessions: sessions
            .into_iter()
            .zip(shown)
            .take(SESSIONS_SHOWN)
            .map(|(mut record, game_shown)| {
                let recovery_available = recovery_available(&record, &held);
                record.game.library_id = record.game.library_id.map(shown_as);
                ShownSession {
                    game_shown,
                    recovery_available,
                    confirmed: record
                        .confirmed_working_unix
                        .map(|_| Setup::from(&record.launch).standing()),
                    record,
                }
            })
            .collect(),
        saves: store.as_ref().map(timelines).unwrap_or_default(),
    }
}

/// Everything shown for a session whose game is not shown: its emulator,
/// what it means for save safety, and whether recovery is available.
/// Never its game, content, save names or notes.
pub(super) fn safety_card(session: &ShownSession) -> (String, String, StatusTone, Vec<String>) {
    let outcome = safety_outcome(session);
    let tone = match outcome {
        "Shut down cleanly" => StatusTone::Success,
        "Ended unexpectedly" | "Closed by force" | "A save was not written" => StatusTone::Warning,
        "Session in progress" => StatusTone::Active,
        _ => StatusTone::Info,
    };
    let mut lines = Vec::new();
    if session.recovery_available {
        lines.push(SNAPSHOT_KEPT.to_string());
    }
    lines.push("The game is not shown because play history is off or was cleared.".to_string());
    (emulator_words(session), outcome.to_string(), tone, lines)
}

fn emulator_words(record: &SessionRecord) -> String {
    if record.launch.emulator.is_empty() {
        "not identified".to_string()
    } else if record.launch.profile.is_empty() {
        record.launch.emulator.clone()
    } else {
        format!("{} ({})", record.launch.emulator, record.launch.profile)
    }
}

pub(super) fn when(unix: i64) -> String {
    super::save_snapshots::format_unix_seconds(unix.max(0) as u64)
}

pub(super) fn length(seconds: i64) -> String {
    match seconds.max(0) {
        1 => "1 second".to_string(),
        s if s < 60 => format!("{s} seconds"),
        s if s < 120 => "1 minute".to_string(),
        s if s < 3600 => format!("{} minutes", s / 60),
        s => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// One fact on one line.
fn row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.label(format!("{label}: {value}"));
}

/// How long the emulator process ran, only where both ends were seen. For a
/// session whose end EmuWiz did not see, the recorded end time is when it
/// was found gone, which says nothing about how long it ran.
pub(super) fn ran_for(record: &SessionRecord) -> Option<String> {
    match (&record.state, record.started_unix, record.ended_unix) {
        (SessionState::Ended, Some(started), Some(ended)) => Some(length(ended - started)),
        _ => None,
    }
}

/// The state of a session, in the words shown, and how it is coloured.
/// Only an end that was actually observed to be abnormal is a warning;
/// everything not known is neutral.
pub(super) fn session_status(record: &SessionRecord) -> (String, StatusTone) {
    // What the launch page knew is said first: a close forced through EmuWiz,
    // or a save the emulator's own output proved it could not write.
    if record.forced_by_emuwiz() || record.save_write_failed().is_some() {
        return (record.status_line(), StatusTone::Warning);
    }
    match (&record.state, &record.end) {
        (SessionState::Requested, _) => (
            "Launch requested; no emulator process recorded yet".to_string(),
            StatusTone::Pending,
        ),
        (SessionState::Started, _) => ("Recorded as still running".to_string(), StatusTone::Active),
        (SessionState::NeverStarted, _) => {
            ("The emulator did not start".to_string(), StatusTone::Info)
        }
        (SessionState::EndNotSeen, _) => (
            "Ended; EmuWiz was not watching, so how is not known".to_string(),
            StatusTone::Pending,
        ),
        (SessionState::Ended, Some(end)) => {
            let tone = match end {
                SessionEnd::Clean => StatusTone::Success,
                end if end.abnormal() => StatusTone::Warning,
                _ => StatusTone::Info,
            };
            (end.label(), tone)
        }
        (SessionState::Ended, None) => ("Ended; how is not known".to_string(), StatusTone::Info),
    }
}

/// What happened to the saves in a session, as recorded.
pub(super) fn save_summary(record: &SessionRecord) -> String {
    if matches!(
        record.state,
        SessionState::Requested | SessionState::Started | SessionState::NeverStarted
    ) {
        return String::new();
    }
    if let Some(SaveTracking::Unavailable { reason }) = &record.save_tracking {
        return format!("Save changes were not tracked for this session: {reason}.");
    }
    if record.saves_after.is_none() {
        return "The saves were not compared after this session.".to_string();
    }
    if record.save_changes.is_empty() {
        return "None of the saves EmuWiz read changed in this session.".to_string();
    }
    let changes: Vec<String> = record
        .save_changes
        .iter()
        .map(|change| match change {
            SaveChange::Created { label } => format!("new: {label}"),
            SaveChange::Modified { label } => format!("changed: {label}"),
            SaveChange::Missing { label } => format!("no longer there: {label}"),
            SaveChange::ModifiedBeforeNotKnown { label } => {
                format!("changed (what it held before the session is not known): {label}")
            }
            SaveChange::NotKnown { label } => format!("not known whether it changed: {label}"),
            SaveChange::CreatedBeforeNotKnown { label } => {
                format!("written (not known whether it existed before the session): {label}")
            }
        })
        .collect();
    format!("Saves in this session: {}.", changes.join("; "))
}

fn session_card(ui: &mut egui::Ui, session: &ShownSession) {
    if !session.game_shown {
        let (emulator, outcome, tone, lines) = safety_card(session);
        widgets::full_width_card(ui, |ui| {
            ui.label(crate::ui::theme::card_title(format!(
                "Emulator: {emulator}"
            )));
            widgets::status_badge(ui, outcome, tone);
            for line in &lines {
                ui.weak(line);
            }
        });
        return;
    }
    let record = &session.record;
    widgets::full_width_card(ui, |ui| {
        let title = if record.game.title.trim().is_empty() {
            "Game not named in the record"
        } else {
            record.game.title.as_str()
        };
        ui.label(crate::ui::theme::card_title(title));
        let (status, tone) = session_status(record);
        widgets::status_badge(ui, status, tone);
        row(ui, "Emulator", &emulator_words(record));
        row(ui, "Launch requested", &when(record.requested_unix));
        if let Some(time) = ran_for(record) {
            row(ui, "Emulator process ran for", &time);
        }
        // The number as observed, whatever was or was not concluded from it.
        // It belongs to the process EmuWiz started, which may be a launcher.
        if let Some(status) = &record.observed_status {
            use archivefs_core::save_continuity::session::ObservedStatus;
            let text = match status {
                ObservedStatus::ExitCode { code } => format!("exit status {code}"),
                ObservedStatus::Signal { signal, .. } => format!("ended by signal {signal}"),
            };
            row(ui, "Process EmuWiz started", &text);
        }
        let saves = save_summary(record);
        if !saves.is_empty() {
            ui.label(saves);
        }
        if !record.snapshots.is_empty() {
            ui.label(format!(
                "Snapshots taken for this session: {}.",
                record.snapshots.len()
            ));
        }
        if session.recovery_available {
            ui.label(SNAPSHOT_KEPT);
        }
        for note in &record.notes {
            ui.weak(note);
        }
    });
}

fn reason(reason: &CaptureReason) -> &'static str {
    match reason {
        CaptureReason::Manual => "taken by hand",
        CaptureReason::SessionStart => "before a session",
        CaptureReason::SessionEnd => "after a session",
        CaptureReason::BeforeContinuation => "before a continuation copy",
        CaptureReason::Imported => "received from another device",
    }
}

/// What to say about the session before a snapshot.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum SessionNotice {
    /// An abnormal end that was actually observed.
    Warning(String),
    /// Something that is not known: said quietly, never as a warning.
    Quiet(String),
    None,
}

/// Decided from the preceding session alone. How the copy was taken and
/// whether its structure was checked are separate answers with their own
/// badge and lines; they never turn into a warning about the session.
pub(super) fn session_notice(entry: &TimelineEntry) -> SessionNotice {
    let Some(session) = &entry.preceding_session else {
        return SessionNotice::None;
    };
    if let Some(warning) = session.warning() {
        return SessionNotice::Warning(warning);
    }
    match session.uncertainty() {
        Some(text) if session.advisory() == Advisory::Caution => SessionNotice::Quiet(text),
        _ => SessionNotice::None,
    }
}

fn snapshot_card(ui: &mut egui::Ui, entry: &TimelineEntry) {
    widgets::full_width_card(ui, |ui| {
        ui.label(crate::ui::theme::card_title(format!(
            "{} · {}",
            when(entry.captured_unix),
            reason(&entry.reason)
        )));
        if entry.verified_safe_point {
            widgets::status_badge(ui, "Copied at a verified safe point", StatusTone::Success);
        } else if entry.safety
            == archivefs_core::save_continuity::store::CopySafety::ClosedNotWatched
        {
            widgets::status_badge(
                ui,
                "Copied with the emulator closed: very likely complete",
                StatusTone::Pending,
            );
        } else {
            widgets::status_badge(
                ui,
                "Best-effort copy: not verified as safe",
                StatusTone::Pending,
            );
        }
        match session_notice(entry) {
            SessionNotice::Warning(text) => widgets::banner(
                ui,
                "About the session before this snapshot",
                &text,
                StatusTone::Warning,
            ),
            SessionNotice::Quiet(text) => {
                ui.weak(text);
            }
            SessionNotice::None => {}
        }
        // Capture safety, structure and game-level validity are three
        // separate answers; they are shown as three lines, never as one.
        for line in &entry.status_lines {
            ui.label(line);
        }
        for change in &entry.changes {
            ui.weak(change);
        }
    });
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut State) {
    state.poll(ui.ctx());
    super::save_snapshots::tip(
        ui,
        "save-continuity-page",
        GuidanceCategory::Explain,
        "These are the play sessions EmuWiz recorded when a game was launched from EmuWiz, and the save snapshots EmuWiz holds. Nothing here is guessed from an emulator's own history. A recorded session shows that EmuWiz started the emulator for that game; it does not show that the game loaded. This page only looks: nothing is restored or changed from here.",
    );
    ui.horizontal(|ui| {
        let busy = state.loading.is_some();
        if widgets::action_button(
            ui,
            "Refresh",
            ActionStyle::Secondary,
            !busy && state.root.is_some(),
        )
        .clicked()
        {
            state.reload(ui.ctx());
        }
        if busy {
            ui.weak("Reading what was recorded…");
        }
    });
    if let Some(error) = &state.error {
        widgets::banner(ui, "Could not read the records", error, StatusTone::Blocked);
    }
    let Some(loaded) = &state.loaded else {
        if state.root.is_none() {
            widgets::empty_state(
                ui,
                "Nothing to show",
                "The save-continuity folder is not available in this profile.",
                None,
            );
        }
        return;
    };

    widgets::section_header(
        ui,
        "Recorded sessions",
        Some("Newest first. Only launches made from EmuWiz are recorded."),
    );
    if loaded.sessions.is_empty() {
        widgets::empty_state(
            ui,
            "No sessions recorded yet",
            "A session is recorded each time a game is launched from EmuWiz.",
            None,
        );
    }
    for session in &loaded.sessions {
        session_card(ui, session);
    }

    widgets::section_header(
        ui,
        "Save snapshots",
        Some(
            "Per save, newest first. Each snapshot keeps three separate answers: how it was copied, whether its structure was checked, and whether the game's own data was checked.",
        ),
    );
    if loaded.saves.is_empty() {
        widgets::empty_state(
            ui,
            "No snapshots yet",
            "EmuWiz has not taken a snapshot of any save in this profile. Snapshots are never taken or restored automatically.",
            None,
        );
    }
    for save in &loaded.saves {
        ui.label(crate::ui::theme::section_title(format!(
            "{} · {}",
            save.emulator,
            save.source.display()
        )));
        for entry in save.entries.iter().rev() {
            snapshot_card(ui, entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::save_continuity::session::{
        ExitObservation, SaveMark, SessionGame, SessionJournal, SessionLaunch,
    };

    struct Nothing;
    impl archivefs_core::save_continuity::session::ProcessTable for Nothing {
        fn start_ticks(&self, _pid: u32) -> Option<u64> {
            None
        }
    }

    fn mark(content: &str) -> SaveMark {
        SaveMark {
            save_id: "save-1".into(),
            label: "Slot 1".into(),
            content_sha256: content.into(),
            last_changed_unix: None,
            before_launch: None,
            folder: None,
            path: None,
        }
    }

    fn tree(root: &Path) -> Vec<(PathBuf, u64)> {
        let mut found = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                let meta = entry.metadata().unwrap();
                if meta.is_dir() {
                    stack.push(path.clone());
                }
                found.push((path, meta.len()));
            }
        }
        found.sort();
        found
    }

    /// One RetroArch session ended with status 1, with `marks` from Blue.
    fn retroarch_ended(
        marks: Option<archivefs_core::save_continuity::session::EmuWizMarks>,
    ) -> SessionRecord {
        let dir = tempfile::tempdir().unwrap();
        let journal = SessionJournal::open(dir.path(), "dev").unwrap();
        let launch = SessionLaunch {
            emulator: "RetroArch".into(),
            profile: "native".into(),
            ..Default::default()
        };
        let session = journal
            .request(SessionGame::default(), launch, vec![mark("v1")])
            .unwrap();
        journal
            .mark_started(&session.session_id, 72, &Nothing)
            .unwrap();
        if let Some(marks) = marks {
            journal
                .record_emuwiz_marks(&session.session_id, &marks)
                .unwrap();
        }
        journal
            .mark_ended(
                &session.session_id,
                ExitObservation::Code(1),
                Some(&[mark("v1")]),
                &Nothing,
            )
            .unwrap()
    }

    #[test]
    fn a_close_forced_through_blue_is_a_warning_in_the_save_centre() {
        use archivefs_core::save_continuity::session::EmuWizMarks;
        let forced = retroarch_ended(Some(EmuWizMarks {
            forced_close: true,
            save_write_failed: None,
        }));
        assert_eq!(
            session_status(&forced),
            (
                "You closed this by force. The last in-game save may not have been written"
                    .to_string(),
                StatusTone::Warning
            )
        );
        assert_eq!(
            archivefs_core::save_continuity::play_history::safety_outcome(&forced),
            "Closed by force"
        );
        let failed = retroarch_ended(Some(EmuWizMarks {
            forced_close: false,
            save_write_failed: Some("Save state could not be written".into()),
        }));
        let (words, tone) = session_status(&failed);
        assert_eq!(tone, StatusTone::Warning);
        assert!(words.ends_with("A save could not be written: Save state could not be written"));

        // Without marks the same session reads exactly as it did before.
        let plain = retroarch_ended(None);
        let (words, tone) = session_status(&plain);
        assert_eq!(tone, StatusTone::Info);
        assert_eq!(words, plain.end.as_ref().unwrap().label());
        assert_eq!(
            archivefs_core::save_continuity::play_history::safety_outcome(&plain),
            "Save status unknown"
        );
    }

    /// A second play of a game is in the answer without a new start of
    /// EmuWiz, also behind many later launches; a start that gave up at once
    /// is not a play, a crash later on is.
    #[test]
    fn a_games_plays_are_counted_from_all_records_and_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        let journal = SessionJournal::open(&root, "dev").unwrap();
        let launch = |game: i64| {
            let game = SessionGame {
                title: format!("Game {game}"),
                library_id: Some(game),
                ..Default::default()
            };
            let launch = SessionLaunch {
                emulator: "RetroArch".into(),
                profile: "native".into(),
                ..Default::default()
            };
            journal.request(game, launch, Vec::new()).unwrap()
        };
        let give_up = |id: &str| {
            journal.mark_started(id, 72, &Nothing).unwrap();
            journal
                .mark_ended(id, ExitObservation::Code(1), None, &Nothing)
                .unwrap()
        };
        launch(7);
        let context = egui::Context::default();
        let mut state = State::with_root(&root);
        let read = |state: &mut State| {
            state.poll(&context);
            while state.loading.is_some() {
                std::thread::yield_now();
                state.poll(&context);
            }
        };
        read(&mut state);
        let plays = |state: &State, game| {
            let loaded = state.loaded.as_ref().unwrap();
            loaded.plays.get(&game).map_or(0, |plays| plays.count)
        };
        assert_eq!(plays(&state, 7), 1);

        launch(7);
        let failed = give_up(&launch(8).session_id);
        assert!(did_not_start(&failed));
        let mut later = failed.clone();
        later.ended_unix = later.started_unix.map(|at| at + 60);
        assert!(!did_not_start(&later), "a crash is a play, too");
        for _ in 0..SESSIONS_SHOWN {
            launch(9);
        }
        read(&mut state);
        assert_eq!(plays(&state, 7), 1, "read again only after a while");
        state.asked = Instant::now().checked_sub(READ_AGAIN);
        read(&mut state);
        assert_eq!(plays(&state, 7), 2);
        assert_eq!(plays(&state, 8), 0);
        let loaded = state.loaded.as_ref().unwrap();
        assert_eq!(loaded.sessions.len(), SESSIONS_SHOWN);
    }

    /// Owner, r12: launched before is not "not tested", and not "works"
    /// either; only the person says the second, and can take it back.
    #[test]
    fn a_launched_game_is_confirmed_only_by_the_person_and_can_be_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        let journal = SessionJournal::open(&root, "dev").unwrap();
        let game = SessionGame {
            title: "Game 7".into(),
            library_id: Some(7),
            ..Default::default()
        };
        let launch = SessionLaunch {
            emulator: "SameBoy".into(),
            profile: "native".into(),
            ..Default::default()
        };
        let id = journal
            .request(game, launch, Vec::new())
            .unwrap()
            .session_id;
        journal.mark_started(&id, 72, &Nothing).unwrap();
        assert_eq!(load(&root).plays[&7].finished, None, "it still runs");
        journal
            .mark_ended(&id, ExitObservation::Code(0), None, &Nothing)
            .unwrap();
        let context = egui::Context::default();
        let mut state = State::with_root(&root);
        let settle = |state: &mut State| {
            state.poll(&context);
            while state.loading.is_some() {
                std::thread::yield_now();
                state.poll(&context);
            }
            let loaded = state.loaded.as_ref().unwrap();
            assert_eq!(loaded.not_kept, None);
            loaded.plays[&7].clone()
        };
        let launched = settle(&mut state);
        assert_eq!(launched.count, 1);
        assert_eq!(launched.finished.as_deref(), Some(id.as_str()));
        assert_eq!(launched.confirmed, None, "a launch confirms nothing");
        state.confirm(&context, &id, true);
        let confirmed = settle(&mut state).confirmed.unwrap();
        assert_eq!(confirmed.setup.emulator, "SameBoy");
        // Nothing was noted of what ran: that is no change.
        assert_eq!(settle(&mut state).standing, Standing::Unknown);
        state.confirm(&context, &id, false);
        assert_eq!(settle(&mut state), launched, "the play itself stays");
        // One that cannot be written is said, not shown as kept.
        state.confirm(&context, "no-such-session", true);
        state.poll(&context);
        while state.loading.is_some() {
            std::thread::yield_now();
            state.poll(&context);
        }
        let loaded = state.loaded.as_ref().unwrap();
        assert_eq!(loaded.not_kept.as_deref(), Some("no-such-session"));
    }

    /// Owner, 2026-12-31: a confirmation does not belong to the history, is
    /// never lost to an update, and never vouches for what came after it.
    #[test]
    fn a_confirmation_outlives_the_history_and_an_update_makes_it_previous() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        let library = dir.path().join("library.sqlite3");
        let game = library_with_one_game(dir.path(), &library);
        let program = dir.path().join("retroarch");
        let core = dir.path().join("snes9x_libretro.so");
        std::fs::write(&program, "\x7fELF 1").unwrap();
        std::fs::write(&core, "core 1").unwrap();
        let journal = SessionJournal::open(&root, "dev").unwrap();
        let play = || {
            let asked = SessionGame {
                title: "Game".into(),
                library_id: Some(game),
                ..Default::default()
            };
            let mut launch = SessionLaunch {
                emulator: "RetroArch".into(),
                profile: "native".into(),
                ..Default::default()
            };
            let process = archivefs_core::launch::process_log::StartedProcess {
                sequence: 1,
                pid: u32::MAX,
                start_ticks: None,
                executable: program.clone(),
                arguments: vec!["-L".into(), core.display().to_string()],
                exit: None,
                gate_token: None,
            };
            archivefs_core::save_continuity::ran_with::describe(
                &mut launch,
                &process,
                None,
                Some(i64::MAX),
            );
            let id = journal
                .request(asked, launch, Vec::new())
                .unwrap()
                .session_id;
            journal.mark_started(&id, 72, &Nothing).unwrap();
            journal
                .mark_ended(&id, ExitObservation::Code(0), None, &Nothing)
                .unwrap();
            id
        };
        let plays = || {
            let loaded = load_with(&root, Some(&library));
            assert_eq!(loaded.problem, None);
            loaded.plays.get(&game).cloned().unwrap_or_default()
        };
        let first = play();
        assert_eq!(plays().confirmed, None);
        keep_answer(&root, Some(&library), &first).unwrap();
        let now = plays();
        assert!(now.standing == Standing::Same && now.finished_answered);
        assert_eq!(now.confirmed.unwrap().setup.core.as_deref(), Some("snes9x"));

        // The core is updated: still confirmed, but for the one before.
        std::fs::write(&core, "core 2, newer").unwrap();
        let now = plays();
        assert!(now.confirmed.is_some() && now.standing == Standing::Changed);
        // Played with it, and it worked too.
        let second = play();
        assert!(!plays().finished_answered);
        keep_answer(&root, Some(&library), &second).unwrap();
        assert_eq!(plays().standing, Standing::Same);
        // Back on the first core: that one was confirmed as well.
        std::fs::write(&core, "core 1").unwrap();
        assert_eq!(plays().standing, Standing::Same);
        std::fs::write(&core, "core 2, newer").unwrap();

        // Without any history the answers are still there.
        std::fs::remove_dir_all(root.join("sessions")).unwrap();
        let cleared = plays();
        assert_eq!((cleared.count, cleared.finished.as_deref()), (0, None));
        assert_eq!(cleared.standing, Standing::Same);
        std::fs::write(&program, "\x7fELF 2, newer").unwrap();
        for _ in 0..2 {
            let now = plays();
            assert_eq!(now.standing, Standing::Changed);
            let setup = now.confirmed.unwrap().setup;
            take_back(&root, Some(&library), game, &setup).unwrap();
        }
        assert_eq!(plays().confirmed, None);
    }

    /// Owner, 2026-12-31: "Previously" only where a change was seen.
    #[test]
    fn it_worked_on_a_wrapper_launched_game_says_at_once_that_it_cannot_be_checked() {
        use super::super::game_detail_blue::confirmed_label;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        let library = dir.path().join("library.sqlite3");
        let game = library_with_one_game(dir.path(), &library);
        let wrapper = dir.path().join("mame");
        std::fs::write(&wrapper, "#!/bin/sh\nexec /usr/games/mame \"$@\"\n").unwrap();
        let journal = SessionJournal::open(&root, "dev").unwrap();
        let asked = SessionGame {
            title: "Game".into(),
            library_id: Some(game),
            ..Default::default()
        };
        let mut launch = SessionLaunch {
            emulator: "mame".into(),
            profile: "native".into(),
            ..Default::default()
        };
        let process = archivefs_core::launch::process_log::StartedProcess {
            sequence: 1,
            pid: u32::MAX,
            start_ticks: None,
            executable: wrapper.clone(),
            arguments: vec!["game".into()],
            exit: None,
            gate_token: None,
        };
        archivefs_core::save_continuity::ran_with::describe(
            &mut launch,
            &process,
            None,
            Some(i64::MAX),
        );
        let id = journal
            .request(asked, launch, Vec::new())
            .unwrap()
            .session_id;
        journal.mark_started(&id, 72, &Nothing).unwrap();
        journal
            .mark_ended(&id, ExitObservation::Code(0), None, &Nothing)
            .unwrap();
        let labels = || {
            let loaded = load_with(&root, Some(&library));
            assert_eq!(loaded.problem, None);
            let plays = &loaded.plays[&game];
            assert!(plays.confirmed.is_some());
            let row = loaded.sessions[0].confirmed.unwrap();
            (confirmed_label(plays.standing).0, confirmed_label(row).0)
        };
        keep_answer(&root, Some(&library), &id).unwrap();
        let unchecked = "You confirmed it works (emulator version can't be checked)";
        assert_eq!(labels(), (unchecked, unchecked));
        std::fs::write(&wrapper, "#!/bin/sh\nexec /opt/mame \"$@\"\n").unwrap();
        let before = "Previously confirmed working";
        assert_eq!(labels(), (before, before));
        assert_eq!(confirmed_label(Standing::Same).0, "You confirmed it works");
    }

    /// Taken back is taken back: no mark left in the history returns it.
    #[test]
    fn an_answer_taken_back_does_not_return_from_the_history() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        let library = dir.path().join("library.sqlite3");
        let game = library_with_one_game(dir.path(), &library);
        let journal = SessionJournal::open(&root, "dev").unwrap();
        let ids: Vec<String> = (0..2)
            .map(|_| {
                let game = SessionGame {
                    title: "Game".into(),
                    library_id: Some(game),
                    ..Default::default()
                };
                let launch = SessionLaunch {
                    emulator: "SameBoy".into(),
                    profile: "native".into(),
                    ..Default::default()
                };
                let id = journal
                    .request(game, launch, Vec::new())
                    .unwrap()
                    .session_id;
                journal.mark_started(&id, 72, &Nothing).unwrap();
                journal
                    .mark_ended(&id, ExitObservation::Code(0), None, &Nothing)
                    .unwrap();
                keep_answer(&root, Some(&library), &id).unwrap();
                id
            })
            .collect();
        take_back_session(&root, Some(&library), &ids[0]).unwrap();
        let loaded = load_with(&root, Some(&library));
        assert_eq!(loaded.plays[&game].confirmed, None);
        assert_eq!(loaded.plays[&game].count, 2, "the plays stay");
        let marked = |s: &ShownSession| s.record.confirmed_working_unix.is_some();
        assert!(!loaded.sessions.iter().any(marked));
    }

    fn library_with_one_game(folder: &Path, library: &Path) -> i64 {
        let games = folder.join("games");
        std::fs::create_dir(&games).unwrap();
        std::fs::write(games.join("game.zip"), "game").unwrap();
        let mut db = archivefs_core::Database::open_or_create(library).unwrap();
        let config = archivefs_core::Config {
            configured_source_roots: None,
            source_folders: vec![games],
            mount_root: folder.join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        archivefs_core::scan_and_persist(&mut db, &config, "test").unwrap();
        let listed = db.load_archives().unwrap();
        assert_eq!(listed.len(), 1);
        listed[0].id
    }

    #[test]
    fn a_profile_with_nothing_recorded_shows_nothing_and_creates_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        let loaded = load(&root);
        assert!(loaded.sessions.is_empty() && loaded.saves.is_empty());
        assert!(!root.exists(), "looking must not create the folder");
    }

    #[test]
    fn only_recorded_sessions_are_shown_and_reading_them_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        let journal = SessionJournal::open(&root, "dev").unwrap();
        let game = |title: &str| SessionGame {
            title: title.into(),
            ..Default::default()
        };
        let launch = |emulator: &str, direct: bool| SessionLaunch {
            emulator: emulator.into(),
            profile: "native".into(),
            through_launcher: !direct,
            ..Default::default()
        };
        // One that never started, one still open, one that ended with a
        // status that cannot be interpreted, one that ended normally.
        let never = journal
            .request(game("Never"), launch("PCSX2", true), vec![mark("v1")])
            .unwrap();
        journal
            .mark_never_started(&never.session_id, "the BIOS is missing")
            .unwrap();
        let open = journal
            .request(game("Open"), launch("DuckStation", true), vec![mark("v1")])
            .unwrap();
        journal
            .mark_started(&open.session_id, std::process::id(), &Nothing)
            .unwrap();
        let odd = journal
            .request(game("Odd"), launch("PCSX2", true), vec![mark("v1")])
            .unwrap();
        journal.mark_started(&odd.session_id, 70, &Nothing).unwrap();
        journal
            .mark_ended(&odd.session_id, ExitObservation::Code(139), None, &Nothing)
            .unwrap();
        let clean = journal
            .request(game("Clean"), launch("DuckStation", true), vec![mark("v1")])
            .unwrap();
        journal
            .mark_started(&clean.session_id, 71, &Nothing)
            .unwrap();
        journal
            .mark_ended(
                &clean.session_id,
                ExitObservation::Code(0),
                Some(&[mark("v2")]),
                &Nothing,
            )
            .unwrap();

        let before = tree(&root);
        let loaded = load(&root);
        assert_eq!(tree(&root), before, "the page only reads");
        let titles: Vec<&str> = loaded
            .sessions
            .iter()
            .map(|session| session.game.title.as_str())
            .collect();
        assert_eq!(
            titles,
            ["Clean", "Odd", "Open", "Never"],
            "newest first, nothing else"
        );

        let by = |title: &str| {
            loaded
                .sessions
                .iter()
                .find(|session| session.game.title == title)
                .unwrap()
        };
        // A normal close that was observed.
        let (text, tone) = session_status(by("Clean"));
        assert_eq!(
            (text.as_str(), tone),
            ("Closed normally", StatusTone::Success)
        );
        assert_eq!(
            save_summary(by("Clean")),
            "Saves in this session: changed: Slot 1."
        );
        // 139 that cannot be interpreted: neutral, never a warning or "crash".
        let (text, tone) = session_status(by("Odd"));
        assert_eq!(tone, StatusTone::Info, "{text}");
        assert!(!text.to_lowercase().contains("crash"), "{text}");
        assert_eq!(
            save_summary(by("Odd")),
            "The saves were not compared after this session."
        );
        // Still open: shown as recorded, not settled by the page.
        assert_eq!(session_status(by("Open")).1, StatusTone::Active);
        assert_eq!(by("Open").state, SessionState::Started);
        assert_eq!(save_summary(by("Open")), "");
        assert_eq!(session_status(by("Never")).0, "The emulator did not start");
        // A duration only where both ends were seen.
        assert!(ran_for(by("Clean")).is_some());
        assert_eq!(ran_for(by("Open")), None);
        assert_eq!(ran_for(by("Never")), None);
        let mut unseen = by("Clean").record.clone();
        unseen.state = SessionState::EndNotSeen;
        assert_eq!(
            ran_for(&unseen),
            None,
            "found gone later is not how long it ran"
        );
        assert_eq!(
            [
                length(1),
                length(59),
                length(60),
                length(119),
                length(120),
                length(3700)
            ],
            [
                "1 second",
                "59 seconds",
                "1 minute",
                "1 minute",
                "2 minutes",
                "1 h 1 min"
            ]
        );
    }

    #[test]
    fn only_the_preceding_session_decides_the_notice_on_a_snapshot() {
        use archivefs_core::save_continuity::status::PrecedingSession;
        use archivefs_core::save_continuity::store::CaptureBoundary;
        // A best-effort copy: its own caution is in `warning`, which is
        // about how the copy was taken, not about any session.
        let entry = |session: Option<PrecedingSession>| TimelineEntry {
            snapshot_id: "s".into(),
            captured_unix: 1,
            device_id: "d".into(),
            emulator: "PCSX2".into(),
            profile: "flatpak".into(),
            source: PathBuf::from("/saves/card.ps2"),
            boundary: CaptureBoundary::StableReadOnly,
            safety: archivefs_core::save_continuity::store::CopySafety::Unconfirmed,
            verified_safe_point: false,
            reason: CaptureReason::Manual,
            session_id: None,
            total_bytes: 1,
            saves: Vec::new(),
            changes: Vec::new(),
            structure: None,
            game_integrity: None,
            preceding_session: session,
            advisory: Advisory::Warning,
            warning: Some("Emulator state not confirmed: may have been taken mid-write".into()),
            uncertainty: None,
            status_lines: Vec::new(),
        };
        // Nothing known about the session: said quietly, never a warning.
        let unknown = session_notice(&entry(Some(PrecedingSession::unknown(
            "no session was recorded",
        ))));
        assert!(matches!(unknown, SessionNotice::Quiet(_)), "{unknown:?}");
        // A normal close, or no session information at all: nothing.
        let clean = PrecedingSession::CleanExit {
            session_id: "x".into(),
            save_write_failed: None,
        };
        assert_eq!(session_notice(&entry(Some(clean))), SessionNotice::None);
        assert_eq!(session_notice(&entry(None)), SessionNotice::None);
        // An abnormal end that was observed: the warning, in its own words.
        let fatal = PrecedingSession::FatalSignal {
            session_id: "x".into(),
            signal: 11,
        };
        match session_notice(&entry(Some(fatal))) {
            SessionNotice::Warning(text) => {
                assert!(text.starts_with("Abnormal termination detected"), "{text}");
                assert!(!text.contains("mid-write"), "{text}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn sessions_show_their_game_only_as_play_history_allows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        let journal = SessionJournal::open(&root, "dev").unwrap();
        let ended = |title: &str, emulator: &str, exit, after: Option<&[SaveMark]>| {
            let record = journal
                .request(
                    SessionGame {
                        title: title.into(),
                        ..Default::default()
                    },
                    SessionLaunch {
                        emulator: emulator.into(),
                        profile: "native".into(),
                        ..Default::default()
                    },
                    vec![mark("v1")],
                )
                .unwrap();
            journal
                .mark_started(&record.session_id, 71, &Nothing)
                .unwrap();
            journal
                .mark_ended(&record.session_id, exit, after, &Nothing)
                .unwrap();
        };
        ended(
            "Quiet Title",
            "DuckStation",
            ExitObservation::Code(0),
            Some(&[mark("v1")]),
        );
        ended(
            "Crashed Title",
            "PCSX2",
            ExitObservation::Signal {
                signal: 11,
                core_dumped: false,
            },
            None,
        );
        let by = |loaded: &Loaded, title: &str| {
            loaded
                .sessions
                .iter()
                .position(|session| session.game.title == title)
                .unwrap()
        };
        // On: every game is shown, as before.
        let loaded = load(&root);
        assert!(loaded.sessions.iter().all(|session| session.game_shown));

        // Off, and after clearing: the kept clean session says what it
        // means for its saves, never which game it was. A session that
        // ended badly and one running now still name their game.
        let history = PlayHistory::at(&root);
        history.set_enabled(false).unwrap();
        let running = journal
            .request(
                SessionGame {
                    title: "Running Title".into(),
                    ..Default::default()
                },
                SessionLaunch::default(),
                vec![],
            )
            .unwrap();
        journal
            .mark_started(&running.session_id, std::process::id(), &Nothing)
            .unwrap();
        let hidden_shows_only_safety = |loaded: &Loaded| {
            let quiet = &loaded.sessions[by(loaded, "Quiet Title")];
            assert!(!quiet.game_shown);
            let (emulator, outcome, _, lines) = safety_card(quiet);
            assert_eq!(emulator, "DuckStation (native)");
            assert_eq!(outcome, "Shut down cleanly");
            let all = format!("{emulator} {outcome} {lines:?}");
            assert!(!all.contains("Quiet Title"), "{all}");
            assert!(loaded.sessions[by(loaded, "Crashed Title")].game_shown);
            assert!(loaded.sessions[by(loaded, "Running Title")].game_shown);
        };
        hidden_shows_only_safety(&load(&root));
        history.set_enabled(true).unwrap();
        assert!(
            load(&root)
                .sessions
                .iter()
                .all(|session| session.game_shown)
        );
        history.clear().unwrap();
        hidden_shows_only_safety(&load(&root));
        // Drawing a hidden session works.
        let context = egui::Context::default();
        crate::ui::theme::apply(&context);
        let mut state = State::with_root(&root);
        state.loaded = Some(load(&root));
        let _ = context.run(Default::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| show(ui, &mut state));
        });
    }

    #[test]
    fn the_page_draws_with_and_without_records() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("save-continuity");
        let draw = |state: &mut State| {
            let context = egui::Context::default();
            crate::ui::theme::apply(&context);
            let _ = context.run(Default::default(), |context| {
                egui::CentralPanel::default().show(context, |ui| show(ui, state));
            });
        };
        // Inert (no folder known): draws, starts nothing.
        let mut inert = State::default();
        draw(&mut inert);
        assert!(inert.loading.is_none() && inert.loaded.is_none());
        // Nothing recorded.
        let mut empty = State::with_root(&root);
        empty.loaded = Some(load(&root));
        draw(&mut empty);
        // With a record.
        let journal = SessionJournal::open(&root, "dev").unwrap();
        journal
            .request(
                SessionGame {
                    title: "Drawn".into(),
                    ..Default::default()
                },
                SessionLaunch::default(),
                vec![],
            )
            .unwrap();
        let mut some = State::with_root(&root);
        some.loaded = Some(load(&root));
        assert_eq!(some.loaded.as_ref().unwrap().sessions.len(), 1);
        draw(&mut some);
    }
}
