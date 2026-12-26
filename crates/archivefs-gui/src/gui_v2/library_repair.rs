//! Guided repair, in Blue, of a library that EmuWiz will not open because a
//! change to it was cut off (a crash, power loss or forced exit while it was
//! being saved: a SQLite rollback journal with a live header).
//!
//! Everything that changes nothing in the library runs by itself: finding the
//! cut-off change, the safety copy, and the repair of a second copy with its
//! check. Only when that worked is the repair offered, in one message with
//! one button, and only that button changes the library.
//!
//! Core does all of the work and every check: `interrupted_write` tells an
//! interrupted change from a writer still at work, `check_journal_recovery`
//! copies the library file and its journal into a new folder and checks a
//! recovered copy (or finds the one it made before),
//! `apply_journal_recovery` lets SQLite roll the journal back
//! on the library itself and proves the result is the checked copy, and
//! `undo_journal_recovery` puts the preserved pair back. This module only
//! decides what to offer, says it in plain words, and runs those calls on a
//! background worker so the window never waits for them.
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use archivefs_core::{InterruptedWrite, JournalRecoveryReceipt, JournalRecoveryState};
use eframe::egui;

use super::{App, Notice, pages::primary};

/// Who still has the library open, as far as it could be established.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Holder {
    ThisWindow,
    AnotherEmuWiz(u32),
    OtherProgram { pid: u32, name: String },
}

impl Holder {
    fn of(pid: u32) -> Self {
        if pid == std::process::id() {
            Self::ThisWindow
        } else if crate::library_busy::is_another_emuwiz(pid) {
            Self::AnotherEmuWiz(pid)
        } else {
            Self::OtherProgram {
                pid,
                name: crate::library_busy::process_name(pid).unwrap_or_else(|| "unknown".into()),
            }
        }
    }
}

/// What the person is offered for a library that needs recovering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Offer {
    /// A new repair: safety copy, check, roll back.
    Repair,
    /// A repair whose last step was cut off; the same rollback finishes it.
    FinishRepair(PathBuf),
    /// An undo that was cut off; undoing again finishes it.
    FinishUndo(PathBuf),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Checking,
    SafetyCopy,
    Repairing,
    CheckingResult,
    Undoing,
}

impl Step {
    fn label(self) -> &'static str {
        match self {
            Self::Checking => "Checking that nothing else is using your library…",
            Self::SafetyCopy => "Checking the safety copy of your library…",
            Self::Repairing => "Undoing the half-finished change…",
            Self::CheckingResult => "Checking your repaired library…",
            Self::Undoing => "Putting your library back as it was before the repair…",
        }
    }
}

/// A repair or undo that stopped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Failure {
    /// Set when it stopped because something still had the library open.
    pub holder: Option<Holder>,
    /// The library file and journal are exactly as they were.
    pub unchanged: bool,
    /// The recovery folder, once a safety copy exists.
    pub folder: Option<PathBuf>,
    /// What to offer next (a cut-off repair is finished, not restarted).
    pub next: Option<Offer>,
    /// Undo was refused because the library has changed since the repair
    /// (it would drop those changes).
    pub changed_since_repair: bool,
    /// The repair did not work on the copy, so it is not offered.
    pub copy_failed: bool,
    /// Checks that were cut off left these folders with unfinished copies, so
    /// no further copy is made without being asked for.
    pub left_unfinished: Option<Box<LeftUnfinished>>,
    /// Boxed so that the whole value stays small enough to be an error.
    pub technical: Box<str>,
}

/// Folders with copies that a check which was cut off left behind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LeftUnfinished {
    pub folders: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Repaired {
    pub receipt: Box<JournalRecoveryReceipt>,
    /// This build could read the games in the repaired library.
    pub opens: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    /// Nothing to say (the library loaded, or the failure is not ours).
    Idle,
    /// Looking at the library. True once a change that was cut off is found
    /// and the repair is being tried on a copy, which can take a while.
    Checking(bool),
    /// Another EmuWiz or program is still saving to the library.
    StillSaving(Option<Holder>),
    Needed(Offer),
    Working(Step),
    Stopped(Failure),
    Repaired(Repaired),
    ConfirmUndo(Repaired),
}

/// What the app must do after a poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Finished {
    /// The library file changed (repaired or undone) or is clear: load it.
    Reload,
}

enum Message {
    /// A change that was cut off was found; the copies are being made.
    CutOffFound,
    Step(Step),
    /// What the check found, and whether some of this person's programs
    /// could not be looked at.
    Checked(Phase, bool),
    Repaired(Result<Option<Repaired>, Failure>),
    Undone(Result<Box<JournalRecoveryReceipt>, Failure>),
}

#[derive(Default)]
pub(super) struct LibraryRepair {
    /// `None` keeps the controller inert (test fixtures, previews): it then
    /// never looks at any library.
    context: Option<egui::Context>,
    /// Tests bind the controller to a disposable library.
    pinned: Option<PathBuf>,
    phase: Option<Phase>,
    /// A sentence shown above the next panel (what an undo did).
    notice: Option<String>,
    /// Some of this person's programs could not be looked at, so one may
    /// have the library open unseen.
    unseen_programs: bool,
    /// The repair an undo was asked for: what "Try again" goes back to when
    /// the undo stopped before it changed anything.
    undoing: Option<Repaired>,
    /// The person asked for another check: earlier results that did not pass
    /// and unfinished copies hold nothing back.
    asked: bool,
    /// The general message about the load that failed. Shown only when the
    /// check finds nothing that this card speaks about.
    load_notice: Option<Notice>,
    job: Option<Receiver<Message>>,
}

impl LibraryRepair {
    pub(super) fn live(context: &egui::Context) -> Self {
        Self {
            context: Some(context.clone()),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(super) fn pinned(context: &egui::Context, database: PathBuf) -> Self {
        Self {
            context: Some(context.clone()),
            pinned: Some(database),
            ..Self::default()
        }
    }

    pub(super) fn phase(&self) -> &Phase {
        self.phase.as_ref().unwrap_or(&Phase::Idle)
    }

    pub(super) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// A check, repair or undo is running on the worker. Library loads wait.
    pub(super) fn working(&self) -> bool {
        self.job.is_some()
    }

    /// Whether a finished repair can still be undone from its card. Nothing
    /// is saved to the library by itself then, because Undo is refused once
    /// the library has changed.
    pub(super) fn holds_automatic_changes(&self) -> bool {
        self.undoing.is_some() || matches!(self.phase(), Phase::Repaired(_) | Phase::ConfirmUndo(_))
    }

    /// Tells the workers beside the window what
    /// [`Self::holds_automatic_changes`] says.
    fn tell_workers(&self) {
        if self.context.is_none() {
            return;
        }
        let Some(database) = self.database() else {
            return;
        };
        let mut held = held_libraries();
        held.retain(|path| path != &database);
        if self.holds_automatic_changes() {
            held.push(database);
        }
    }

    fn database(&self) -> Option<PathBuf> {
        if let Some(pinned) = &self.pinned {
            return Some(pinned.clone());
        }
        archivefs_core::default_database_path().ok()
    }

    fn start(&mut self, work: impl FnOnce(&Sender<Message>) + Send + 'static) {
        let Some(context) = self.context.clone() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        crate::gui_v2::backend::spawn_worker(move || {
            work(&tx);
            context.request_repaint();
        });
    }

    /// The library could not be loaded: find out, off the UI thread,
    /// whether an interrupted change is why.
    pub(super) fn library_unavailable(&mut self) {
        if self.context.is_none() || self.working() {
            return;
        }
        if matches!(self.phase(), Phase::Stopped(_) | Phase::Needed(_))
            || self.holds_automatic_changes()
        {
            // Keep what the person is reading; Retry on it checks again, and
            // the repair itself checks everything once more. A repair that
            // can still be undone stays so when the load after it fails.
            return;
        }
        let Some(database) = self.database() else {
            return;
        };
        self.phase = Some(Phase::Checking(false));
        let asked = std::mem::take(&mut self.asked);
        self.start(move |tx| {
            let phase = check(&database, asked, &|| {
                let _ = tx.send(Message::CutOffFound);
            });
            let unseen = matches!(phase, Phase::Needed(_))
                && archivefs_core::own_processes_not_inspectable() > 0;
            let _ = tx.send(Message::Checked(phase, unseen));
        });
    }

    /// The library loaded: nothing left to repair. A finished repair keeps
    /// its report until it is dismissed.
    pub(super) fn library_loaded(&mut self) {
        if self.working() {
            return;
        }
        self.asked = false;
        if !self.holds_automatic_changes() {
            self.phase = None;
            self.notice = None;
        }
    }

    pub(super) fn cancel_undo(&mut self) {
        if let Phase::ConfirmUndo(repaired) = self.phase().clone() {
            self.phase = Some(Phase::Repaired(repaired));
        }
    }

    /// The person pressed the one repair button: runs the offered repair (or
    /// finishes a cut-off one).
    pub(super) fn repair(&mut self) {
        let Phase::Needed(offer) = self.phase().clone() else {
            return;
        };
        let Some(database) = self.database() else {
            return;
        };
        self.notice = None;
        self.phase = Some(Phase::Working(Step::Checking));
        self.start(move |tx| {
            let report = |step: Step| {
                let _ = tx.send(Message::Step(step));
            };
            let result = match offer {
                Offer::FinishUndo(folder) => {
                    let _ = tx.send(Message::Undone(run_undo(&database, &folder, &report)));
                    return;
                }
                offer => run_repair(&database, &offer, &report),
            };
            let _ = tx.send(Message::Repaired(result));
        });
    }

    pub(super) fn ask_undo(&mut self) {
        if let Phase::Repaired(repaired) = self.phase().clone() {
            self.phase = Some(Phase::ConfirmUndo(repaired));
        }
    }

    pub(super) fn confirm_undo(&mut self) {
        let Phase::ConfirmUndo(repaired) = self.phase().clone() else {
            return;
        };
        let Some(database) = self.database() else {
            return;
        };
        let folder = repaired.receipt.recovery_dir.clone();
        self.undoing = Some(repaired);
        self.phase = Some(Phase::Working(Step::Checking));
        self.start(move |tx| {
            let report = |step: Step| {
                let _ = tx.send(Message::Step(step));
            };
            let _ = tx.send(Message::Undone(run_undo(&database, &folder, &report)));
        });
    }

    /// Retry: forget what was shown. The app loads the library again (when
    /// this says so), and a load that still fails starts a fresh check. An
    /// undo that stopped before it changed anything goes back to its repair,
    /// where it can be asked for again.
    #[must_use]
    pub(super) fn retry(&mut self) -> bool {
        if self.working() {
            return false;
        }
        if let Some(repaired) = self.undoing.take() {
            self.phase = Some(Phase::Repaired(repaired));
            self.tell_workers();
            return false;
        }
        self.phase = None;
        true
    }

    /// Like [`Self::retry`], and the check tries again even where it stopped
    /// by itself.
    #[must_use]
    pub(super) fn check_again(&mut self) -> bool {
        self.asked = true;
        self.retry()
    }

    /// True when changes were held back until now: the library is to be
    /// loaded again, which brings them in.
    pub(super) fn dismiss(&mut self) -> bool {
        if self.working() {
            return false;
        }
        let held = self.holds_automatic_changes()
            || matches!(self.phase(), Phase::Stopped(failure) if failure.changed_since_repair);
        self.phase = None;
        self.notice = None;
        self.undoing = None;
        self.tell_workers();
        held
    }

    pub(super) fn poll(&mut self) -> Option<Finished> {
        let mut finished = None;
        while let Some(job) = &self.job {
            let message = match job.try_recv() {
                Ok(message) => message,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.job = None;
                    if matches!(self.phase(), Phase::Working(_) | Phase::Checking(_)) {
                        self.phase = Some(Phase::Stopped(Failure {
                            technical: "The repair worker stopped before reporting.".into(),
                            ..Failure::default()
                        }));
                        self.undoing = None;
                        self.tell_workers();
                    }
                    break;
                }
            };
            match message {
                Message::CutOffFound => self.phase = Some(Phase::Checking(true)),
                Message::Step(step) => self.phase = Some(Phase::Working(step)),
                Message::Checked(phase, unseen) => {
                    self.job = None;
                    self.unseen_programs = unseen;
                    self.phase = Some(phase);
                }
                Message::Repaired(result) => {
                    self.job = None;
                    match result {
                        Ok(Some(repaired)) => {
                            self.phase = Some(Phase::Repaired(repaired));
                            // Before the reload, which looks for new games.
                            self.tell_workers();
                            finished = Some(Finished::Reload);
                        }
                        Ok(None) => {
                            self.phase = None;
                            finished = Some(Finished::Reload);
                        }
                        Err(failure) => self.phase = Some(Phase::Stopped(failure)),
                    }
                }
                Message::Undone(result) => {
                    self.job = None;
                    match result {
                        Ok(receipt) => {
                            self.notice = Some(undone_notice(&receipt));
                            self.phase = None;
                            self.undoing = None;
                            finished = Some(Finished::Reload);
                        }
                        Err(failure) => {
                            // Undo stays possible only while nothing changed.
                            if !failure.unchanged || failure.changed_since_repair {
                                self.undoing = None;
                            }
                            self.phase = Some(Phase::Stopped(failure));
                        }
                    }
                    self.tell_workers();
                }
            }
        }
        finished
    }

    pub(super) fn keep_load_notice(&mut self, notice: Notice) {
        self.load_notice = Some(notice);
    }

    /// The kept message, once the check has ended without a card of its own.
    fn take_load_notice(&mut self) -> Option<Notice> {
        if self.working() {
            return None;
        }
        let notice = self.load_notice.take();
        notice.filter(|_| !self.takes_over_failure())
    }

    /// Whether this controller's panel replaces the plain load-failure one.
    /// A writer still at work is the load-failure panel's own case (#770's
    /// "Another EmuWiz is still updating your library"), so it keeps it.
    pub(super) fn takes_over_failure(&self) -> bool {
        !matches!(self.phase(), Phase::Idle | Phase::StillSaving(_))
    }
}

static HELD: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

fn held_libraries() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    HELD.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether nothing may be saved to this library by itself right now, because
/// the person can still undo its repair.
pub(super) fn holds_automatic_changes_to(database: &Path) -> bool {
    held_libraries().iter().any(|path| path == database)
}

/// Which EmuWiz this is, so that another one checks a failed copy again.
fn this_build() -> &'static str {
    crate::build_identity::build_commit().unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// A repair or undo of exactly this cut-off change that can be finished.
fn cut_off(database: &Path) -> Result<Option<Offer>, Failure> {
    match archivefs_core::cut_off_journal_recovery(database) {
        Ok(found) => Ok(found.map(|receipt| match receipt.state {
            JournalRecoveryState::Undoing => Offer::FinishUndo(receipt.recovery_dir),
            _ => Offer::FinishRepair(receipt.recovery_dir),
        })),
        Err(error) => Err(Failure {
            unchanged: true,
            technical: error.to_string().into(),
            ..Failure::default()
        }),
    }
}

/// How long a check waits for this window's own reads of the library to end.
const OWN_READS_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Finds out what is wrong and tries the repair on a copy. Changes nothing
/// in the library.
fn check(database: &Path, asked: bool, cut_off_found: &dyn Fn()) -> Phase {
    match archivefs_core::interrupted_write(database) {
        Ok(InterruptedWrite::NeedsRecovery) => {
            cut_off_found();
            // Another page may just be reading the library file.
            let until = std::time::Instant::now() + OWN_READS_WAIT;
            loop {
                match require_nobody_holds(database) {
                    Ok(()) => break,
                    Err(failure)
                        if failure.holder == Some(Holder::ThisWindow)
                            && std::time::Instant::now() < until =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                    }
                    Err(failure) => return Phase::Stopped(failure),
                }
            }
            match cut_off(database) {
                Ok(Some(offer)) => return Phase::Needed(offer),
                Ok(None) => {}
                Err(failure) => return Phase::Stopped(failure),
            }
            match checked_copy(database, asked) {
                Ok(_) => Phase::Needed(Offer::Repair),
                Err(failure) => Phase::Stopped(failure),
            }
        }
        Ok(InterruptedWrite::WriterActive) => {
            Phase::StillSaving(crate::library_busy::write_lock_holder(database).map(Holder::of))
        }
        // An undo that lost the journal on its way leaves no cut-off change
        // to see. Anything else is not ours: the load-failure panel speaks.
        Ok(InterruptedWrite::None) => match cut_off(database) {
            Ok(Some(offer)) => Phase::Needed(offer),
            Ok(None) | Err(_) => Phase::Idle,
        },
        Err(_) => Phase::Idle,
    }
}

/// The recovery whose copy was repaired and checked: the one made before when
/// the library is still exactly the same, otherwise a new one.
fn checked_copy(database: &Path, asked: bool) -> Result<PathBuf, Failure> {
    use archivefs_core::JournalRecoveryCheck;
    let stopped = |folder, copy_failed, technical: String| Failure {
        unchanged: true,
        folder,
        copy_failed,
        technical: technical.into(),
        ..Failure::default()
    };
    match archivefs_core::check_journal_recovery(database, this_build(), asked) {
        Ok(JournalRecoveryCheck::Ready(receipt)) => Ok(receipt.recovery_dir),
        Ok(JournalRecoveryCheck::CopyFailed {
            recovery_dir,
            reason,
        }) => Err(stopped(Some(recovery_dir), true, reason)),
        Ok(JournalRecoveryCheck::LeftUnfinished { folders }) => Err(Failure {
            left_unfinished: Some(Box::new(LeftUnfinished { folders })),
            ..stopped(None, false, "Earlier checks were cut off.".into())
        }),
        Err(error) => Err(stopped(None, false, error.to_string())),
    }
}

/// Refuses, before anything is created, while anything has the library open.
fn require_nobody_holds(database: &Path) -> Result<(), Failure> {
    let stopped = |holder, technical: String| Failure {
        holder,
        unchanged: true,
        technical: technical.into(),
        ..Failure::default()
    };
    match archivefs_core::interrupted_write(database) {
        Ok(InterruptedWrite::WriterActive) => {
            let holder = crate::library_busy::write_lock_holder(database).map(Holder::of);
            return Err(stopped(
                holder.or(Some(Holder::OtherProgram {
                    pid: 0,
                    name: "unknown".into(),
                })),
                "A SQLite write lock is held on the library database.".into(),
            ));
        }
        Err(error) => return Err(stopped(None, error.to_string())),
        Ok(_) => {}
    }
    match archivefs_core::library_database_open_by(database) {
        Ok(holders) if holders.is_empty() => Ok(()),
        Ok(holders) => Err(stopped(
            Some(Holder::of(holders[0])),
            format!(
                "The library database or its journal is open in process {}.",
                holders
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
        Err(error) => Err(stopped(None, error.to_string())),
    }
}

/// The whole guided repair, on the worker. `Ok(None)`: nothing needed
/// repairing any more.
pub(super) fn run_repair(
    database: &Path,
    offer: &Offer,
    report: &dyn Fn(Step),
) -> Result<Option<Repaired>, Failure> {
    report(Step::Checking);
    if matches!(offer, Offer::Repair)
        && matches!(
            archivefs_core::interrupted_write(database),
            Ok(InterruptedWrite::None)
        )
    {
        return Ok(None);
    }
    require_nobody_holds(database)?;
    report(Step::SafetyCopy);
    let folder = match offer {
        Offer::FinishRepair(folder) => folder.clone(),
        _ => checked_copy(database, true)?,
    };
    report(Step::Repairing);
    let receipt = archivefs_core::apply_journal_recovery(database, &folder).map_err(|error| {
        // Whether SQLite had started on the library is read off the receipt.
        let cut_off = archivefs_core::read_journal_recovery_receipt(&folder)
            .is_ok_and(|receipt| receipt.state == JournalRecoveryState::Applying);
        Failure {
            unchanged: !cut_off,
            folder: Some(folder.clone()),
            next: Some(if cut_off {
                Offer::FinishRepair(folder.clone())
            } else {
                Offer::Repair
            }),
            technical: error.to_string().into(),
            ..Failure::default()
        }
    })?;
    report(Step::CheckingResult);
    let opens = archivefs_core::Database::open_read_only(database)
        .and_then(|db| db.load_library_archives())
        .is_ok();
    Ok(Some(Repaired {
        receipt: Box::new(receipt),
        opens,
    }))
}

/// Undo of an applied repair, on the worker.
pub(super) fn run_undo(
    database: &Path,
    folder: &Path,
    report: &dyn Fn(Step),
) -> Result<Box<JournalRecoveryReceipt>, Failure> {
    report(Step::Checking);
    match archivefs_core::library_database_open_by(database) {
        Ok(holders) if !holders.is_empty() => {
            return Err(Failure {
                holder: Some(Holder::of(holders[0])),
                unchanged: true,
                folder: Some(folder.to_path_buf()),
                technical: format!("The library database is open in process {}.", holders[0])
                    .into(),
                ..Failure::default()
            });
        }
        _ => {}
    }
    // Undo would put back the library as it was before the repair and
    // silently drop anything saved since: refuse that, plainly.
    if let Ok(receipt) = archivefs_core::read_journal_recovery_receipt(folder)
        && receipt.state == JournalRecoveryState::Applied
        && archivefs_core::changed_since_journal_recovery(database, &receipt).unwrap_or(false)
    {
        return Err(Failure {
            unchanged: true,
            folder: Some(folder.to_path_buf()),
            changed_since_repair: true,
            technical: archivefs_core::UNDO_REFUSED_CHANGED_SINCE_REPAIR.into(),
            ..Failure::default()
        });
    }
    report(Step::Undoing);
    archivefs_core::undo_journal_recovery(database, folder)
        .map(Box::new)
        .map_err(|error| {
            let state = archivefs_core::read_journal_recovery_receipt(folder)
                .map(|receipt| receipt.state)
                .ok();
            Failure {
                unchanged: state == Some(JournalRecoveryState::Applied),
                folder: Some(folder.to_path_buf()),
                next: (state == Some(JournalRecoveryState::Undoing))
                    .then(|| Offer::FinishUndo(folder.to_path_buf())),
                changed_since_repair: error
                    .to_string()
                    .contains(archivefs_core::UNDO_REFUSED_CHANGED_SINCE_REPAIR),
                technical: error.to_string().into(),
                ..Failure::default()
            }
        })
}

// ---- Words -----------------------------------------------------------------

pub(super) const NEEDED_HEADING: &str = "Your library needs a quick repair";
pub(super) const NEEDED: &str = "EmuWiz was closed while it was saving a change to your library, so the change was left half-finished and EmuWiz cannot open your library until it is repaired. The repair undoes that half-finished change, which puts your library back exactly as it was last saved. Your games and saves are not affected.";
pub(super) const SAFETY_FIRST: &str = "EmuWiz has already made a safety copy and tried the repair on a second copy, which worked. You can undo the repair as long as nothing new has been saved to your library. If EmuWiz was scanning when it closed, scan again afterwards to pick up what that scan had not saved.";
pub(super) const UNSEEN: &str = "If another EmuWiz window is open, close it first.";
pub(super) const NO_ROOM_HEADING: &str = "Not enough free space to repair your library";
pub(super) const NO_ROOM_TO_UNDO_HEADING: &str = "Not enough free space to undo the repair";
pub(super) const COPY_DAMAGED_HEADING: &str = "The safety copy cannot be used";
pub(super) const LEFT_UNFINISHED_HEADING: &str = "Checking your library was cut off before";
pub(super) const CHECK_AGAIN: &str = "Check again";
pub(super) const UNTIL_DONE: &str = "You can undo the repair until you press Done. Until then EmuWiz adds nothing to your library by itself; if you change something in it yourself, the repair can no longer be undone.";
pub(super) const COPY_FAILED_HEADING: &str = "Your library could not be repaired automatically";
pub(super) const COPY_FAILED: &str = "EmuWiz tried the repair on a copy of your library, and the copy did not pass its check. So EmuWiz has not repaired your library, and nothing in it was changed. Your games and saves are not affected.";
pub(super) const REPAIR: &str = "Repair my library";
pub(super) const FINISH_REPAIR_HEADING: &str = "Your library repair was interrupted";
pub(super) const FINISH_REPAIR: &str = "A repair of your library started but did not finish. Finishing it completes the same repair from the safety copy that was already made and checked. Your game files are not touched.";
pub(super) const FINISH_REPAIR_ACTION: &str = "Finish the repair";
pub(super) const FINISH_UNDO_HEADING: &str = "Undoing the repair was interrupted";
pub(super) const FINISH_UNDO: &str = "EmuWiz was putting your library back as it was before a repair, and that did not finish. Finishing it completes the undo from the safety copy. Your library as it was after the repair is kept too.";
pub(super) const FINISH_UNDO_ACTION: &str = "Finish undoing";
pub(super) const CHECKING: &str = "Checking your library…";
pub(super) const CHECKING_CUT_OFF: &str = "Checking your library: the last change to it was cut off. EmuWiz is trying a repair on a copy, which can take a minute. Nothing in your library is changed. You can keep using EmuWiz, or close it; it then checks again next time.";
pub(super) const WORKING_HEADING: &str = "Repairing your library";
pub(super) const WORKING_NOTE: &str =
    "You can keep using EmuWiz while this runs. Please do not close it.";
pub(super) const UNDO_WORKING_HEADING: &str = "Undoing the repair";
pub(super) const REPAIRED_HEADING: &str = "Your library has been repaired";
pub(super) const UNDO: &str = "Undo repair";
pub(super) const DONE: &str = "Done";
pub(super) const CONFIRM_UNDO_HEADING: &str = "Undo the repair?";
pub(super) const CONFIRM_UNDO: &str = "This puts your library back exactly as it was before the repair, including the half-finished change, so EmuWiz cannot open it again until it is repaired. Your library as it is now is saved in the repair folder first.";
pub(super) const STOPPED_HEADING: &str = "The repair could not be finished";
pub(super) const UNDO_REFUSED_HEADING: &str = "Undo was not done";
pub(super) const UNDO_REFUSED: &str = "Your library has changed since the repair, so Undo would lose those changes. Nothing was changed: your library is exactly as it is now, and the safety copy is still kept.";
pub(super) const HELD_HEADING: &str = "Your library is in use";
pub(super) const MANUAL: &str = "If this keeps happening, the manual recovery steps are in the EmuWiz documentation (DATABASE_RECOVERY.md).";

fn holder_sentence(holder: &Holder) -> String {
    match holder {
        Holder::ThisWindow => "This EmuWiz window is still finishing something with your library. Wait a moment, then try again.".into(),
        Holder::AnotherEmuWiz(pid) => format!(
            "Another EmuWiz on this computer (process {pid}) still has your library open, so EmuWiz cannot safely change it now. Close that EmuWiz, or wait for it to finish, then try again."
        ),
        Holder::OtherProgram { pid: 0, .. } => "Something on this computer is still saving to your library, so EmuWiz cannot safely change it now. Close any other EmuWiz windows, wait a moment, then try again.".into(),
        Holder::OtherProgram { pid, name } => format!(
            "Another program on this computer ({name}, process {pid}) has your library file open, so EmuWiz cannot safely change it now. Close it, then try again."
        ),
    }
}

/// The one thing to know beside a finished repair's two buttons.
const UNDO_UNTIL_DONE: &str =
    "You can undo the repair until you press Done or change your library.";

/// Heading and plain text for a phase. `None` for phases with no panel.
pub(super) fn words(phase: &Phase) -> Option<(&'static str, String)> {
    Some(match phase {
        Phase::Idle => return None,
        Phase::Checking(false) => (CHECKING, String::new()),
        Phase::Checking(true) => (CHECKING_CUT_OFF, String::new()),
        // The load-failure panel's own words (#770) cover a writer at work.
        Phase::StillSaving(_) => return None,
        Phase::Needed(Offer::Repair) => (NEEDED_HEADING, format!("{NEEDED}\n\n{SAFETY_FIRST}")),
        Phase::Needed(Offer::FinishRepair(_)) => (FINISH_REPAIR_HEADING, FINISH_REPAIR.into()),
        Phase::Needed(Offer::FinishUndo(_)) => (FINISH_UNDO_HEADING, FINISH_UNDO.into()),
        Phase::Working(Step::Undoing) => (UNDO_WORKING_HEADING, WORKING_NOTE.into()),
        Phase::Working(_) => (WORKING_HEADING, WORKING_NOTE.into()),
        Phase::Stopped(failure) => match &failure.holder {
            Some(holder) => (
                HELD_HEADING,
                format!("{} Nothing was changed.", holder_sentence(holder)),
            ),
            None if failure.changed_since_repair => {
                (UNDO_REFUSED_HEADING, undo_refused_text(failure))
            }
            None if needs_room(failure) => (NO_ROOM_HEADING, no_room_text(&failure.technical)),
            None if failure.technical.contains(archivefs_core::UNDO_NEEDS_ROOM) => {
                (NO_ROOM_TO_UNDO_HEADING, no_room_to_undo_text(failure))
            }
            None if failure
                .technical
                .contains(archivefs_core::UNDO_COPY_DAMAGED) =>
            {
                (COPY_DAMAGED_HEADING, copy_damaged_text(failure))
            }
            None if failure.copy_failed => (COPY_FAILED_HEADING, copy_failed_text(failure)),
            None => match &failure.left_unfinished {
                Some(left) => (LEFT_UNFINISHED_HEADING, left_unfinished_text(&left.folders)),
                None => (STOPPED_HEADING, stopped_text(failure)),
            },
        },
        Phase::Repaired(repaired) => (REPAIRED_HEADING, repaired_text(repaired)),
        // Only the question: its buttons must be in view with it.
        Phase::ConfirmUndo(_) => (CONFIRM_UNDO_HEADING, CONFIRM_UNDO.into()),
    })
}

/// Too little free space for the safety copy; nothing was copied.
fn needs_room(failure: &Failure) -> bool {
    failure
        .technical
        .contains(archivefs_core::RECOVERY_NEEDS_ROOM)
}

/// The needed and the free space a refusal names, in that order.
fn amounts(technical: &str) -> String {
    let mib: Vec<&str> = technical
        .split_whitespace()
        .filter(|word| word.chars().all(|c| c.is_ascii_digit()))
        .collect();
    match mib[..] {
        [needed, free, ..] => format!(" It needs about {needed} MB, and {free} MB is free."),
        _ => String::new(),
    }
}

/// Whether an undo was cut off, so that the library waits for its rest.
fn half_undone(failure: &Failure) -> bool {
    matches!(failure.next, Some(Offer::FinishUndo(_)))
}

fn no_room_to_undo_text(failure: &Failure) -> String {
    let amounts = amounts(&failure.technical);
    if half_undone(failure) {
        return format!(
            "Undoing the repair is not finished yet, and there is not enough free space for the rest on the drive your library is on.{amounts} EmuWiz cannot open your library until it is finished. Nothing was changed just now, and the safety copy is still kept. Free some space, then try again."
        );
    }
    format!(
        "Undoing the repair first keeps a copy of your library as it is now, and there is not enough free space for it on the drive your library is on.{amounts} Nothing was changed: your library is repaired and works. Free some space, then try again."
    )
}

fn copy_damaged_text(failure: &Failure) -> String {
    let mut text = String::from(if half_undone(failure) {
        "EmuWiz cannot finish undoing the repair, because a file of the safety copy is missing or has changed. Nothing was changed just now. Your library as it was after the repair is kept as well, and you can put that back by hand: the steps are in the EmuWiz documentation (DATABASE_RECOVERY.md, \"Put the repaired library back by hand\"). Press Try again when you have done that."
    } else {
        "EmuWiz cannot undo the repair, because a file of the safety copy is missing or has changed. Nothing was changed: your library is repaired and works."
    });
    if let Some(folder) = &failure.folder {
        text.push_str(&format!(" The repair folder is {}.", folder.display()));
    }
    text
}

fn left_unfinished_text(folders: &[PathBuf]) -> String {
    format!(
        "Your library needs a repair, and EmuWiz first tries it on a copy. That was cut off {} times, for example because EmuWiz was closed, and each time an unfinished copy was left behind. So that your drive does not fill up, EmuWiz has not started another copy by itself. Nothing in your library was changed.\n\nPress {CHECK_AGAIN} and leave EmuWiz open until it has finished. The unfinished copies are not needed for the repair, and EmuWiz does not delete them. Technical details says where they are.",
        folders.len()
    )
}

fn undo_refused_text(failure: &Failure) -> String {
    let mut text = String::from(UNDO_REFUSED);
    if let Some(folder) = &failure.folder {
        text.push_str(&format!(" It is in {}.", folder.display()));
    }
    text
}

fn no_room_text(technical: &str) -> String {
    let amounts = amounts(technical);
    format!(
        "Your library needs a quick repair, but there is not enough free space on the drive it is on for the safety copy EmuWiz makes first.{amounts} Nothing was copied or changed. Your games and saves are not affected. Free some space, then try again."
    )
}

fn copy_failed_text(failure: &Failure) -> String {
    let mut text = String::from(COPY_FAILED);
    if let Some(folder) = &failure.folder {
        text.push_str(&format!(
            " A safety copy of your library is kept in {}.",
            folder.display()
        ));
    }
    text.push_str(
        " Check again makes a new copy and tries once more. If that does not work either, the manual recovery steps are in the EmuWiz documentation (DATABASE_RECOVERY.md).",
    );
    text
}

fn stopped_text(failure: &Failure) -> String {
    let mut text = String::from(if failure.unchanged {
        "EmuWiz stopped before changing anything: your library is exactly as it was."
    } else if half_undone(failure) {
        "Undoing the repair stopped part-way. Press Try again: EmuWiz looks at your library again and finishes what is left."
    } else if matches!(failure.next, Some(Offer::FinishRepair(_))) {
        "The repair stopped part-way. Press Try again to finish it; it continues from the same checked safety copy."
    } else {
        "EmuWiz could not tell how far it got."
    });
    if let Some(folder) = &failure.folder {
        text.push_str(&format!(
            " The safety copy is untouched in {}.",
            folder.display()
        ));
    }
    text.push(' ');
    text.push_str(MANUAL);
    text
}

fn repaired_text(repaired: &Repaired) -> String {
    let receipt = &repaired.receipt;
    // No number: Home counts the games that are there now, not every entry
    // the library remembers, and two numbers would only raise a question.
    let mut text = if repaired.opens {
        "Your library opens again, and it passed its integrity check.".to_string()
    } else if !receipt.opens_as_current_library {
        "Your library is whole again and passed its integrity check. It was saved by an older EmuWiz, so it now needs the usual library upgrade.".to_string()
    } else {
        "Your library is whole again and passed its integrity check.".to_string()
    };
    text.push(' ');
    text.push_str(if receipt.journal_restored_content {
        "The half-finished change was undone, so anything it had not finished saving is not in your library. If EmuWiz was scanning when it closed, scan your game folders again."
    } else {
        "Nothing had to be undone: the half-finished change had not reached your library yet."
    });
    text.push_str(&format!(
        "\n\n{UNTIL_DONE} After Done the repair can no longer be undone from here; the safety copy of your library as it was before the repair stays in {}. EmuWiz never deletes it; you can delete it yourself when you no longer need it.",
        receipt.recovery_dir.display()
    ));
    text
}

fn undone_notice(receipt: &JournalRecoveryReceipt) -> String {
    let kept = receipt
        .undo
        .as_ref()
        .map(|undo| undo.set_aside_dir.display().to_string())
        .unwrap_or_else(|| receipt.recovery_dir.display().to_string());
    format!("The repair was undone. Your library as it was after the repair is kept in {kept}.")
}

fn technical_of(phase: &Phase) -> Option<String> {
    match phase {
        Phase::Stopped(failure) => {
            let mut lines = vec![failure.technical.to_string()];
            if let Some(left) = &failure.left_unfinished {
                lines.push("Unfinished copies:".into());
                lines.extend(left.folders.iter().map(|dir| dir.display().to_string()));
            }
            Some(lines.join("\n"))
        }
        Phase::Repaired(repaired) | Phase::ConfirmUndo(repaired) => {
            let receipt = &repaired.receipt;
            Some(format!(
                "Library database: {}\nRecovery folder: {}\nOriginal database SHA-256 {} ({} bytes), journal {} bytes\nRepaired database SHA-256 {}\nSchema {}",
                receipt.database_path.display(),
                receipt.recovery_dir.display(),
                receipt.database.sha256,
                receipt.database.bytes,
                receipt.journal.bytes,
                receipt.recovered.sha256,
                receipt.schema_version
            ))
        }
        _ => None,
    }
}

// ---- Panel -----------------------------------------------------------------

/// The one button on a stopped card. A refused Undo (the library changed
/// since the repair) is not retried: trying again would be refused again,
/// so it closes the card and the library stays as it is. A repair that did
/// not work on the copy, or a check that keeps being cut off, is only tried
/// again when the person says so. A person who asks for the repair with little
/// free space is not held to what the check by itself leaves free.
fn stopped_action(failure: &Failure) -> Option<(&'static str, Choice)> {
    if failure.changed_since_repair {
        Some((DONE, Choice::Dismiss))
    } else if failure.copy_failed || failure.left_unfinished.is_some() {
        Some((CHECK_AGAIN, Choice::CheckAgain))
    } else if needs_room(failure) {
        Some(("Try again", Choice::CheckAgain))
    } else {
        Some(("Try again", Choice::Retry))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Repair,
    CancelUndo,
    Retry,
    CheckAgain,
    AskUndo,
    ConfirmUndo,
    Dismiss,
}

impl App {
    pub(super) fn poll_library_repair(&mut self) {
        if self.library_repair.poll() == Some(Finished::Reload) {
            self.retry_library_load();
        }
        if let Some(notice) = self.library_repair.take_load_notice() {
            self.notice = Some(notice);
        }
    }

    /// The repair panel. Drawn in place of the load-failure panel while a
    /// repair is offered or running, and above the page to report one.
    /// `compact`: on the Library pages, which do not scroll, a finished repair
    /// takes only two lines, with its report under Details. The games and Retry
    /// stay in reach on a small window without Done, which ends Undo.
    pub(super) fn show_library_repair(&mut self, ui: &mut egui::Ui, compact: bool) {
        let phase = self.library_repair.phase().clone();
        let Some((heading, text)) = words(&phase) else {
            return;
        };
        let notice = self.library_repair.notice().map(str::to_string);
        let mut choice = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            if let Some(notice) = &notice {
                ui.label(notice);
                ui.add_space(6.0);
            }
            match &phase {
                Phase::Checking(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.add(egui::Label::new(heading).wrap());
                    });
                    return;
                }
                Phase::Working(step) => {
                    ui.heading(heading);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(step.label());
                    });
                    ui.label(&text);
                    return;
                }
                _ => {}
            }
            let compact = compact && matches!(phase, Phase::Repaired(_));
            if compact {
                ui.horizontal_wrapped(|ui| {
                    ui.strong(heading);
                    ui.label(UNDO_UNTIL_DONE);
                });
            } else {
                ui.heading(heading);
                ui.label(&text);
            }
            if self.library_repair.unseen_programs && matches!(phase, Phase::Needed(_)) {
                ui.label(UNSEEN);
            }
            ui.horizontal_wrapped(|ui| match &phase {
                Phase::Needed(offer) => {
                    let label = match offer {
                        Offer::Repair => REPAIR,
                        Offer::FinishRepair(_) => FINISH_REPAIR_ACTION,
                        Offer::FinishUndo(_) => FINISH_UNDO_ACTION,
                    };
                    if primary(ui, label) {
                        choice = Some(Choice::Repair);
                    }
                }
                Phase::Stopped(failure) => {
                    if let Some((label, chosen)) = stopped_action(failure)
                        && primary(ui, label)
                    {
                        choice = Some(chosen);
                    }
                }
                Phase::Repaired(_) => {
                    if primary(ui, DONE) {
                        choice = Some(Choice::Dismiss);
                    }
                    if ui.button(UNDO).clicked() {
                        choice = Some(Choice::AskUndo);
                    }
                }
                Phase::ConfirmUndo(_) => {
                    // The bright button is the one that changes nothing.
                    if primary(ui, "Cancel") {
                        choice = Some(Choice::CancelUndo);
                    }
                    if ui.button(UNDO).clicked() {
                        choice = Some(Choice::ConfirmUndo);
                    }
                }
                Phase::Idle | Phase::StillSaving(_) | Phase::Checking(_) | Phase::Working(_) => {}
            });
            if let Some(technical) = technical_of(&phase) {
                let title = if compact {
                    "Details"
                } else {
                    "Technical details"
                };
                egui::CollapsingHeader::new(title)
                    .id_salt("library_repair_details")
                    .show(ui, |ui| {
                        if compact {
                            ui.label(&text);
                        }
                        ui.label(technical);
                    });
            }
        });
        match choice {
            Some(Choice::Repair) => self.library_repair.repair(),
            Some(Choice::CancelUndo) => self.library_repair.cancel_undo(),
            Some(Choice::Retry) => {
                // A library that has become readable simply loads.
                let load = self.library_repair.retry();
                if load {
                    self.retry_library_load();
                }
            }
            Some(Choice::CheckAgain) => {
                let load = self.library_repair.check_again();
                if load {
                    self.retry_library_load();
                }
            }
            Some(Choice::AskUndo) => self.library_repair.ask_undo(),
            Some(Choice::ConfirmUndo) => self.library_repair.confirm_undo(),
            Some(Choice::Dismiss) => {
                let held = self.library_repair.dismiss();
                if held {
                    // Brings in what waited (newly installed games).
                    self.library_reload_wanted = true;
                }
            }
            None => {}
        }
    }
}

#[cfg(test)]
#[path = "library_repair_tests.rs"]
mod tests;
