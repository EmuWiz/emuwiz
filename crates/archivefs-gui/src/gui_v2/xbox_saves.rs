//! Saves page: an Original Xbox game's saves inside xemu's virtual hard
//! drives.
//!
//! The drives are read by the worker, only while the process scan proves no
//! xemu is running (`archivefs_core::save_library::xbox_drive`). A save is
//! this game's when the console's own folder for it is named after the
//! game's verified Xbox title ID. A copy of one save can be exported.
//!
//! A whole drive can be backed up and put back. Putting one back changes
//! every game's saves on it, so the confirmation lists each save that would
//! be lost, go back in time or come back, and only exactly that drive and
//! that backup are exchanged, behind a verified backup with Undo.

use crate::ui::theme;
use archivefs_core::save_library::xbox_drive::{self, DriveRestorePreview, DriveSaves, SaveChange};
use archivefs_core::save_snapshots::{SaveRestoreReceipt, SaveSnapshot};
use eframe::egui;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Said under the list: what this page does and does not do with a drive.
pub(super) const DRIVE_NOTE: &str = "Original Xbox saves live inside xemu's virtual hard drive. EmuWiz reads it only while xemu is closed. Export a copy keeps one save outside the drive. One save cannot be put back on its own yet: a drive goes back whole. These saves cannot be edited in the Save Editor yet.";

/// In the confirmation when the console identity changed since the backup.
pub(super) const CONSOLE_CHANGED: &str = "This xemu's console identity (its EEPROM file) has changed since this backup was made. Some games refuse saves made on a different console, so they may not load after the restore.";
/// In the confirmation when EmuWiz cannot tell.
pub(super) const CONSOLE_UNKNOWN: &str = "EmuWiz cannot tell whether this xemu's console identity (its EEPROM file) is the one this backup was made with.";

/// Above the list in the whole-drive restore confirmation.
pub(super) const WHOLE_DRIVE_WARNING: &str = "Every game's progress is affected. This restores the entire Xbox virtual drive: the saves of every game on it, not only this one, go back to how they were in this backup, and progress made since in any of them is replaced. Game data, caches and xemu's own snapshots on the drive go back too. The current drive is backed up first, and Undo puts it back as long as xemu has not been used since.";

/// The button that starts a whole-drive restore, and the confirmation's.
pub(super) const RESTORE_DRIVE_BUTTON: &str = "Restore entire Xbox virtual drive";

const PICK_SLOT: &str = "xbox_save_export";

/// The action that backs up every save of one game into EmuWiz.
pub(super) const GAME_BACKUP_BUTTON: &str = "Back up this game's saves";
/// Said with every single-game backup: it cannot be put back yet.
pub(super) const GAME_BACKUP_NOTE: &str = "A copy for safekeeping: EmuWiz cannot put it back by itself yet. It was checked file by file when it was made, and the drive was only read.";

#[derive(Default)]
pub(super) struct State {
    pub(super) job: Option<u64>,
    /// Every xemu drive and its saves, as the worker last read them. `None`
    /// until read; cleared when the saves are listed again.
    pub(super) drives: Option<Vec<DriveSaves>>,
    /// When the drives were last read: a drive that was open then is looked
    /// at again ten seconds later while the page is shown, so "open"
    /// does not stay after xemu has closed.
    read_at: Option<std::time::Instant>,
    /// The one Activity entry those quiet re-checks reuse, so they never
    /// push real steps out of Activity's history.
    pub(super) recheck_entry: Option<u64>,
    pub(super) feedback: Option<(bool, String)>,
    /// The save waiting for the person to choose where its copy goes:
    /// (drive, title ID, save ID).
    export: Option<(PathBuf, String, String)>,
    /// Per drive: its whole-drive backups and its restores, newest first.
    pub(super) history: BTreeMap<PathBuf, DriveHistory>,
    /// Why EmuWiz cannot tell which xemu Play starts, if so: then no drive
    /// is backed up or restored from here (Undo works from its own record).
    pub(super) play_undecided: Option<String>,
    /// The whole-drive restore waiting for the person's confirmation.
    confirm: Option<(SaveSnapshot, DriveRestorePreview)>,
    /// The drive backup the person asked to delete, waiting for their
    /// confirmation: (drive, backup).
    delete: Option<(PathBuf, SaveSnapshot)>,
    /// One game's backup, measured and waiting for the person to choose
    /// what goes in it. Shown only for that game on that drive.
    game_confirm: Option<(GameJob, xbox_drive::GameSizes)>,
    /// What the last single-game measure or backup said. Shown only where
    /// both its drive and its game are on the page, never in the shared
    /// feedback, so another game's page, or the same game's on another
    /// drive, never claims its saves are backed up.
    pub(super) game_feedback: Option<GameResult>,
    /// The single-game measure or backup under way.
    game_job: Option<GameJob>,
    /// Set to stop the single-game backup under way.
    game_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// The single-game backups of the game shown: (title ID, newest first).
    pub(super) game_backups: Option<(String, Vec<xbox_drive::GameBackup>)>,
    /// Title IDs read from the disc on the worker for games whose library
    /// record has none yet (a library scanned before EmuWiz recorded them),
    /// keyed by the exact file they were read from. Kept for this session;
    /// the next library scan records them (once the system is vouched for,
    /// even when nothing else in the folder changed).
    pub(super) title_ids: BTreeMap<TitleKey, Result<String, String>>,
    /// Title-ID reads under way, one per game, each on its own thread
    /// (never the shared worker, so a disc that stops answering holds
    /// nothing else up).
    title_reads: BTreeMap<TitleKey, TitleRead>,
    /// Reader threads still alive, those given up on included: a hung
    /// disc's thread counts until it really ends.
    title_threads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Games whose read could not start because the limit was reached,
    /// waiting for the person's Try again.
    title_waiting: std::collections::BTreeSet<TitleKey>,
}

/// One game on one drive: what a single-game measure or backup is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GameJob {
    pub(super) drive: PathBuf,
    pub(super) title_id: String,
    /// The game's name, as the page shows it.
    pub(super) name: String,
}

impl GameJob {
    /// Whether this is `title_id` on `drive`.
    fn is(&self, drive: &Path, title_id: &str) -> bool {
        self.drive == drive && self.title_id.eq_ignore_ascii_case(title_id)
    }
}

/// What a single-game measure or backup said, for that game on that drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GameResult {
    pub(super) game: GameJob,
    pub(super) ok: bool,
    pub(super) message: String,
}

/// A title-ID read on its own thread.
struct TitleRead {
    started: std::time::Instant,
    answer: std::sync::mpsc::Receiver<Result<String, String>>,
}

/// After this long a read that has not answered is shown as not answering,
/// with Try again; its thread is left to end by itself.
const TITLE_READ_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

/// At most this many reader threads at once, hung ones included, so
/// repeated Try again on a drive that does not answer (a USB drive is not
/// limited by the storage permits) cannot pile up threads.
pub(super) const TITLE_READ_LIMIT: usize = 2;

/// What the page shows for a title-ID read.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TitleReadState {
    Done(Result<String, String>),
    Reading,
    NotAnswering,
    /// Not started: other reads that have not ended fill the limit.
    WaitingForOtherReads,
}

/// Counts one reader thread until it ends, also by panic.
struct ThreadCount(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for ThreadCount {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl State {
    /// Starts reading `key`'s title ID with `read` on a thread of its own.
    /// When the limit of live reader threads is reached nothing starts and
    /// the game waits for Try again.
    pub(super) fn start_title_read(
        &mut self,
        key: TitleKey,
        context: Option<egui::Context>,
        read: impl FnOnce() -> Result<String, String> + Send + 'static,
    ) {
        use std::sync::atomic::Ordering;
        if self.title_reads.contains_key(&key) || self.title_waiting.contains(&key) {
            return;
        }
        let counted = self
            .title_threads
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |live| {
                (live < TITLE_READ_LIMIT).then_some(live + 1)
            })
            .is_ok();
        if !counted {
            self.title_waiting.insert(key);
            return;
        }
        let count = ThreadCount(self.title_threads.clone());
        let (sender, answer) = std::sync::mpsc::channel();
        super::backend::spawn_worker(move || {
            let _count = count;
            let _ = sender.send(read());
            if let Some(context) = context {
                context.request_repaint();
            }
        });
        self.title_reads.insert(
            key,
            TitleRead {
                started: std::time::Instant::now(),
                answer,
            },
        );
    }

    /// What is known about `key`'s title ID now. Never waits.
    pub(super) fn title_read_state(&mut self, key: TitleKey) -> Option<TitleReadState> {
        let mut finished = Vec::new();
        for (done, read) in &self.title_reads {
            match read.answer.try_recv() {
                Ok(result) => finished.push((*done, result)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => finished.push((
                    *done,
                    Err("the read stopped unexpectedly; nothing was changed".into()),
                )),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        for (done, result) in finished {
            self.title_reads.remove(&done);
            self.title_ids.insert(done, result);
        }
        if let Some(read) = self.title_reads.get(&key) {
            return Some(if read.started.elapsed() >= TITLE_READ_PATIENCE {
                TitleReadState::NotAnswering
            } else {
                TitleReadState::Reading
            });
        }
        if self.title_waiting.contains(&key) {
            return Some(TitleReadState::WaitingForOtherReads);
        }
        self.title_ids.get(&key).cloned().map(TitleReadState::Done)
    }

    /// How long until `key`'s running read is shown as not answering.
    pub(super) fn title_read_time_left(&self, key: TitleKey) -> Option<std::time::Duration> {
        self.title_reads
            .get(&key)
            .map(|read| TITLE_READ_PATIENCE.saturating_sub(read.started.elapsed()))
    }

    /// Try again: forget this game's failed, unanswered or waiting read.
    /// An unanswered read's thread still counts until it ends.
    pub(super) fn retry_title_read(&mut self, key: TitleKey) {
        self.title_reads.remove(&key);
        self.title_waiting.remove(&key);
        if self.title_ids.get(&key).is_some_and(Result::is_err) {
            self.title_ids.remove(&key);
        }
    }

    /// Looking for saves again forgets every failed or waiting read, so a
    /// disc that is back (a drive plugged in again) is read again.
    pub(super) fn forget_failed_title_reads(&mut self) {
        self.title_ids.retain(|_, result| result.is_ok());
        self.title_waiting.clear();
    }
}

/// The exact library file a title ID was read from: (archive id, size,
/// modified time). A changed file is read again.
pub(super) type TitleKey = (i64, Option<u64>, Option<i64>);

fn title_key(archive: &archivefs_core::PersistedArchive) -> TitleKey {
    (
        archive.id,
        archive.size_bytes,
        archive.modified_time_unix_seconds,
    )
}

/// How this page can learn a game's Xbox title ID, the only key its saves
/// are matched by.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TitleRoute {
    /// The library recorded it at the last scan.
    Recorded(String),
    /// Not recorded yet, and the disc can be read directly: read it on the
    /// worker (bounded: the disc's root folder and the start of
    /// `default.xbe`).
    Read,
    /// The game's system was guessed from a name, which cannot vouch for an
    /// Xbox identity (Xbox and Xbox 360 discs look alike).
    Guessed,
    /// The game is inside a compressed or packed file. EmuWiz does not read
    /// through one for this.
    Packed,
}

pub(super) fn title_route(archive: &archivefs_core::PersistedArchive) -> TitleRoute {
    if let Some(id) = archive
        .identity_report
        .as_ref()
        .and_then(|report| report.verified_xbox_title_id())
    {
        return TitleRoute::Recorded(id.to_string());
    }
    let direct = archive.archive_kind == "direct_game_image"
        && archive
            .absolute_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["iso", "xiso", "xbe"].contains(&e.to_ascii_lowercase().as_str()));
    // Said first: confirming the system would not help a packed game.
    if !direct {
        return TitleRoute::Packed;
    }
    let trusted = archive
        .platform_source
        .as_deref()
        .is_some_and(archivefs_core::platform_source_vouches_for_disc_identity);
    if trusted {
        TitleRoute::Read
    } else {
        TitleRoute::Guessed
    }
}

/// Said when the system was guessed from a name.
pub(super) const TITLE_GUESSED: &str = "EmuWiz worked out this game's system from its folder or file name, and a name cannot say which saves on the drive are its. Confirm below that it is an Original Xbox game; EmuWiz then reads the game's title ID from the disc. Saves are never matched by name alone.";

/// The folder Detect Systems can confirm for this game, if any. Detect
/// Systems offers only folders whose system came from the folder's name
/// (`folder_alias`); a system the path detector guessed is not offered
/// there, so no folder button is shown for it (never a button that leads to
/// "No game folder is waiting").
pub(super) fn folder_to_offer(
    archive: &archivefs_core::PersistedArchive,
    system: &str,
) -> Option<PathBuf> {
    (archive.platform_source.as_deref() == Some("folder_alias"))
        .then(|| {
            archivefs_core::confirmed_folders::suggested_folder(&archive.absolute_path, system)
        })
        .flatten()
}

/// The two ways to confirm a guessed Xbox system, right where the player
/// reads why their saves cannot be shown: for this game (the existing
/// Choose system review) or for every game in its Xbox folder (the existing
/// Detect Systems preview, ticked for this folder). Both are the person's
/// choice, shown before anything changes, with Undo.
fn confirm_xbox_buttons(ui: &mut egui::Ui, app: &mut super::App, game: &super::library::Game) {
    let system = game
        .archive
        .platform
        .as_deref()
        .and_then(archivefs_core::canonical_platform_for_alias)
        .unwrap_or("Xbox");
    let folder = folder_to_offer(&game.archive, system);
    let mut open_folder = None;
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Confirm Xbox for this game…")
            .on_hover_text("Opens Choose system for this game. You see what changes before anything is saved, and you can undo it.")
            .clicked()
        {
            app.go(super::Route::ReviewIdentity(game.archive.id));
        }
        if let Some(folder) = folder {
            let name = folder.file_name().map_or_else(
                || folder.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            if ui
                .button(format!("Use Xbox for every game in \"{name}\"…"))
                .on_hover_text("Shows what confirming this folder would do before anything changes. Your choice, not identification; you can undo it. No file is moved, renamed or changed.")
                .clicked()
            {
                open_folder = Some((folder, system.to_string()));
            }
        }
    });
    if let Some(wanted) = open_folder {
        app.open_folder_systems(Some(wanted));
    }
}
/// Said when the game is inside a compressed file.
pub(super) const TITLE_PACKED: &str = "This game is not stored as a plain disc image (for example, it is in a .zip or .7z file). EmuWiz does not read through it just to find its title ID, so it cannot tell which saves on the drive are this game's. A plain disc image (.iso) can be matched.";

#[derive(Clone, Default)]
pub(super) struct DriveHistory {
    pub(super) backups: Vec<SaveSnapshot>,
    pub(super) restores: Vec<SaveRestoreReceipt>,
    /// The console identity file (EEPROM) the xemu using this drive names.
    pub(super) eeprom: Option<PathBuf>,
    /// Space taken by the drives restores replaced, kept for Undo.
    pub(super) undo_bytes: u64,
    /// Why this drive cannot be backed up, put back or undone (read on the
    /// worker), if so: then none of the three is offered.
    pub(super) backup_limit: Option<String>,
}

pub(super) enum Job {
    Read,
    Export {
        drive: PathBuf,
        title_id: String,
        save_id: String,
        destination: PathBuf,
    },
    Backup {
        drive: PathBuf,
        profile: String,
        eeprom: Option<PathBuf>,
    },
    Preview {
        snapshot: Box<SaveSnapshot>,
        drive: PathBuf,
        eeprom: Option<PathBuf>,
    },
    Restore {
        snapshot: Box<SaveSnapshot>,
        preview: Box<DriveRestorePreview>,
        profile: String,
        eeprom: Option<PathBuf>,
    },
    Undo(Box<SaveRestoreReceipt>),
    Delete {
        drive: PathBuf,
        snapshot: Box<SaveSnapshot>,
    },
    /// What backing up one game would copy (read while xemu is closed).
    /// Runs on its own thread, never the shared queue.
    MeasureGame(GameJob),
    /// Runs on its own thread, never the shared queue: it can read a large
    /// drive twice. `cancel` stops it, keeping nothing.
    BackupGame {
        game: GameJob,
        include_title_data: bool,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    },
    ListGameBackups(String),
}

pub(super) enum Outcome {
    /// The drives, their history, and why Play's xemu cannot be told
    /// (then nothing is backed up or restored from this page).
    Read(
        Vec<DriveSaves>,
        BTreeMap<PathBuf, DriveHistory>,
        Option<String>,
    ),
    Exported(Result<PathBuf, String>),
    BackedUp(Result<(), String>),
    Previewed(Result<(Box<SaveSnapshot>, Box<DriveRestorePreview>), String>),
    /// Ok(true) when xemu was found running again right after the swap.
    Restored(Result<bool, String>),
    Undone(Result<bool, xbox_drive::DriveUndoError>),
    Deleted(Result<(), String>),
    Measured(GameJob, Result<xbox_drive::GameSizes, String>),
    GameBackedUp(GameJob, Result<xbox_drive::GameBackup, String>),
    GameBackups(String, Vec<xbox_drive::GameBackup>),
}

/// The folders backups and restore copies go to, looked at afresh with a
/// time limit before a write (owner 2026-12-24): refused when one does not
/// answer or is disconnected.
fn backup_folders_answer(
    roots: (PathBuf, PathBuf, PathBuf),
) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    archivefs_core::bounded_paths::refuse_unless_answering(&roots.0)?;
    archivefs_core::bounded_paths::refuse_unless_answering(&roots.1)?;
    Ok(roots)
}

/// One fresh look at `place` with a time limit (owner 2026-12-24): refused
/// at once when its drive does not answer or is disconnected.
fn answering(place: &std::path::Path) -> Result<(), String> {
    archivefs_core::bounded_paths::refuse_unless_answering(place)
}

fn roots() -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let snapshots =
        archivefs_core::save_snapshots::default_snapshot_root().map_err(|e| e.to_string())?;
    let (backups, receipts) = archivefs_core::save_snapshots::default_single_file_restore_roots()
        .map_err(|e| e.to_string())?;
    Ok((snapshots, backups, receipts))
}

/// EmuWiz-owned record of which console each drive backup came from.
fn console_root(snapshots: &std::path::Path) -> PathBuf {
    snapshots
        .parent()
        .unwrap_or(snapshots)
        .join("xbox-drive-consoles")
}

fn history_of(
    drives: &[DriveSaves],
    eeproms: &BTreeMap<PathBuf, PathBuf>,
) -> BTreeMap<PathBuf, DriveHistory> {
    let Ok((snapshots, backups, receipts)) = roots() else {
        return BTreeMap::new();
    };
    drives
        .iter()
        .map(|d| {
            (
                d.drive.clone(),
                DriveHistory {
                    backups: xbox_drive::drive_backups(&d.drive, &snapshots),
                    restores: xbox_drive::drive_restores(&d.drive, &backups, &receipts),
                    eeprom: eeproms.get(&d.drive).cloned(),
                    undo_bytes: 0,
                    backup_limit: xbox_drive::drive_change_limit(&d.drive),
                },
            )
        })
        .map(|(drive, mut history): (PathBuf, DriveHistory)| {
            history.undo_bytes = undo_copies_bytes(&drive, &history.restores);
            (drive, history)
        })
        .collect()
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Backend worker entry point.
pub(super) fn run(job: Job) -> Outcome {
    match job {
        Job::Read => {
            let (drives, eeproms, undecided) = read_drives();
            let history = history_of(&drives, &eeproms);
            Outcome::Read(drives, history, undecided)
        }
        Job::Backup {
            drive,
            profile,
            eeprom,
        } => Outcome::BackedUp(
            // One fresh look at the drive file first (owner 2026-12-24).
            archivefs_core::bounded_paths::refuse_unless_answering(&drive)
                .and_then(|()| roots())
                .and_then(backup_folders_answer)
                .and_then(|(snapshots, backups, _)| {
                    let consoles = console_root(&snapshots);
                    let context = xbox_drive::DriveContext {
                        drive: &drive,
                        profile: &profile,
                        eeprom: eeprom.as_deref(),
                        snapshot_root: &snapshots,
                        console_root: &consoles,
                        restore_backups: &backups,
                    };
                    xbox_drive::backup_drive(&context, &observer()).map(|_| ())
                }),
        ),
        Job::Preview {
            snapshot,
            drive,
            eeprom,
        } => Outcome::Previewed(
            // A1 follow-up (A4): the drive and the backup folders are looked at
            // afresh with a time limit first; a silent one refuses at once.
            answering(&drive)
                .and_then(|()| roots())
                .and_then(backup_folders_answer)
                .and_then(|(snapshots, backups, _)| {
                    let consoles = console_root(&snapshots);
                    let context = xbox_drive::DriveContext {
                        drive: &drive,
                        profile: "",
                        eeprom: eeprom.as_deref(),
                        snapshot_root: &snapshots,
                        console_root: &consoles,
                        restore_backups: &backups,
                    };
                    xbox_drive::preview_drive_restore(&snapshot, &context, &observer())
                        .map(|preview| (snapshot, Box::new(preview)))
                }),
        ),
        Job::Restore {
            snapshot,
            preview,
            profile,
            eeprom,
        } => Outcome::Restored(
            archivefs_core::bounded_paths::refuse_unless_answering(&preview.drive)
                .and_then(|()| roots())
                .and_then(backup_folders_answer)
                .and_then(|(snapshots, backups, receipts)| {
                    let consoles = console_root(&snapshots);
                    let context = xbox_drive::DriveContext {
                        drive: &preview.drive,
                        profile: &profile,
                        eeprom: eeprom.as_deref(),
                        snapshot_root: &snapshots,
                        console_root: &consoles,
                        restore_backups: &backups,
                    };
                    xbox_drive::restore_drive(
                        &snapshot,
                        &preview,
                        &context,
                        &backups,
                        &receipts,
                        &observer(),
                        now(),
                    )
                    .map(|done| done.opened_during)
                }),
        ),
        Job::Delete { drive, snapshot } => {
            Outcome::Deleted(roots().and_then(|(snapshots, _, _)| {
                xbox_drive::delete_drive_backup(
                    &snapshot,
                    &drive,
                    &snapshots,
                    &console_root(&snapshots),
                )
            }))
        }
        Job::MeasureGame(game) => {
            let observer = observer();
            let result = answering(&game.drive)
                .and_then(|()| xbox_drive::DriveClosed::prove(&observer, &game.drive))
                .and_then(|held| {
                let sizes = held
                    .guard(|| xbox_drive::measure_game(&game.drive, &game.title_id))
                    .map_err(|e| e.to_string())?;
                if held.still_closed() {
                    Ok(sizes)
                } else {
                    Err("xemu or another program opened the drive while it was being read. Close it and try again.".into())
                }
            });
            Outcome::Measured(game, result)
        }
        Job::BackupGame {
            game,
            include_title_data,
            cancel,
        } => {
            let result = answering(&game.drive)
                .and_then(|()| roots())
                .and_then(|roots| answering(&roots.0).map(|()| roots))
                .and_then(|(snapshots, _, _)| {
                    xbox_drive::backup_game_cancellable(
                        &game.drive,
                        &game.title_id,
                        include_title_data,
                        &xbox_drive::game_backup_root_beside(&snapshots),
                        now(),
                        &observer(),
                        &cancel,
                    )
                });
            Outcome::GameBackedUp(game, result)
        }
        Job::ListGameBackups(title_id) => {
            let found = roots()
                .map(|(snapshots, _, _)| {
                    xbox_drive::game_backups(
                        &xbox_drive::game_backup_root_beside(&snapshots),
                        &title_id,
                    )
                })
                .unwrap_or_default();
            Outcome::GameBackups(title_id, found)
        }
        Job::Undo(receipt) => Outcome::Undone(
            undo_places_answer(&receipt)
                .map_err(xbox_drive::DriveUndoError::Refused)
                .and_then(|()| xbox_drive::undo_drive_restore(&receipt, &observer()))
                .map(|done| done.opened_during),
        ),
        Job::Export {
            drive,
            title_id,
            save_id,
            destination,
        } => {
            let observer = observer();
            Outcome::Exported(
                answering(&drive)
                    .and_then(|()| answering(&destination))
                    .and_then(|()| xbox_drive::DriveClosed::prove(&observer, &drive))
                    .and_then(|held| {
                let folder = xbox_drive::export_save(&drive, &title_id, &save_id, &destination)
                    .map_err(|e| e.to_string())?;
                if held.still_closed() {
                    Ok(folder)
                } else {
                    Err(format!("xemu or another program opened the drive while the save was being copied, so the copy in {} may not match. Close it and export again.", folder.display()))
                }
            }))
        }
    }
}

/// Undo reads the drive and the copy it puts back: both are looked at
/// afresh first, so a silent one refuses at once.
fn undo_places_answer(receipt: &SaveRestoreReceipt) -> Result<(), String> {
    answering(&receipt.target_binding.target_path)?;
    if let Some(copy) = &receipt.backup_snapshot_path {
        answering(copy)?;
    }
    Ok(())
}

fn observer() -> impl archivefs_core::save_snapshots::tree_restore::safety::QuiescenceProvider {
    archivefs_core::save_snapshots::history::default_closure_observer()
}

/// Every xemu that could be started, each with the drive its own settings
/// name, Play's first. Settings files are only read.
/// The verified Xbox title ID of a disc image the library vouches is an
/// Original Xbox game, or why it could not be read.
pub(super) fn read_title_id(
    path: &std::path::Path,
    platform: Option<&str>,
) -> Result<String, String> {
    use archivefs_core::game_identity::IdentityKind;
    // Counted against the storage's reader budget; storage that is not
    // answering is not read.
    let _permit = crate::storage_gate::permit_waiting(path, 0)
        .map_err(|refused| refused.sentence().trim_end_matches('.').to_lowercase())?;
    let report = archivefs_core::game_identity::inspect_library_game_identity(path, platform);
    if let Some(id) = report.verified_xbox_title_id() {
        return Ok(id.to_string());
    }
    Err(report
        .evidence
        .iter()
        .find(|item| item.kind == IdentityKind::XbeTitleId && !item.diagnostic.is_empty())
        .or_else(|| {
            report
                .evidence
                .iter()
                .find(|item| !item.diagnostic.is_empty())
        })
        .map_or_else(
            || "the disc did not show a title ID".to_string(),
            |item| item.diagnostic.clone(),
        ))
}

fn read_drives() -> (Vec<DriveSaves>, BTreeMap<PathBuf, PathBuf>, Option<String>) {
    #[cfg(test)]
    return (Vec::new(), BTreeMap::new(), None);
    #[cfg(not(test))]
    {
        // Play's own inputs, so the drive marked is the one Play starts.
        let inputs = crate::emulator_setup::play_copy::XemuPlayInputs::load();
        let Some(roots) = inputs.roots() else {
            return (Vec::new(), BTreeMap::new(), None);
        };
        let (play, undecided) = play_profile(inputs.play_uses(&roots));
        let installs = archivefs_core::launch::xemu_installs(&roots, play.as_deref());
        let mut eeproms = BTreeMap::new();
        for install in &installs {
            if let (Some(drive), Some(eeprom)) = (&install.drive, &install.eeprom) {
                eeproms
                    .entry(drive.clone())
                    .or_insert_with(|| eeprom.clone());
            }
        }
        let drives: Vec<(String, PathBuf)> = installs
            .into_iter()
            .filter_map(|install| Some((install.profile_id, install.drive?)))
            .collect();
        let found = xbox_drive::saves_on_drives(
            &drives,
            play.as_deref(),
            &archivefs_core::save_snapshots::history::default_closure_observer(),
        );
        (found, eeproms, undecided)
    }
}

/// The settings folder of the xemu Play starts, or why that cannot be said.
fn play_profile(
    answer: archivefs_core::launch::play_installation::PlayInstallation,
) -> (Option<String>, Option<String>) {
    use archivefs_core::launch::play_installation::PlayInstallation;
    match answer {
        PlayInstallation::Exact(facts) => (Some(facts.profile_id), None),
        PlayInstallation::Ambiguous { reason, .. } => (None, Some(reason)),
        PlayInstallation::Gone { what, .. } => (None, Some(what)),
        PlayInstallation::NotYetShared { .. } => (None, None),
    }
}

/// Said instead of restore while Play's xemu is undecided. Backing up only
/// reads a drive, so it stays offered (owner 2026-12-22: never disable a
/// backup merely because a restore would be unsafe).
fn play_undecided_text(why: &str) -> String {
    format!(
        "EmuWiz cannot tell which xemu Play starts ({why}), so it restores no drive here until that is settled in Emulator Setup. Saves are still shown, drives can still be backed up, and Undo still works."
    )
}

/// Said in a restore confirmation for a drive Play's xemu does not use.
/// The restore stays offered: it is the player's drive.
const NOT_PLAYS_COPY: &str = "Play doesn't use this copy. The restore changes this drive only; Play won't show these saves until you choose this copy in Emulator Setup.";

/// One xemu copy as the player would recognise it, from its profile id
/// (`xemu:<settings folder>`).
fn copy_name(profile_id: &str) -> String {
    let folder = profile_id.strip_prefix("xemu:").unwrap_or(profile_id);
    if folder.contains("/.var/app/app.xemu.xemu/") {
        "the Flatpak xemu".into()
    } else {
        format!("the xemu with its settings in {folder}")
    }
}

/// Which copy of xemu uses a drive, and whether Play does: shown with each
/// drive, so a restore never lands on a copy the player did not mean.
fn drive_copy_line(drive: &DriveSaves, undecided: bool) -> String {
    let names = if drive.used_by.is_empty() {
        "an xemu".to_owned()
    } else {
        drive
            .used_by
            .iter()
            .map(String::as_str)
            .map(copy_name)
            .collect::<Vec<_>>()
            .join(" and ")
    };
    if undecided {
        format!("Used by {names}.")
    } else if drive.in_use_by_play {
        format!("Used by {names}: the copy Play uses.")
    } else {
        format!("Used by {names}. Play doesn't use this copy.")
    }
}

pub(super) fn receive(app: &mut super::App, id: u64, outcome: Outcome) -> (String, bool) {
    let state = &mut app.saves_states.xbox;
    if state.job == Some(id) {
        state.job = None;
    }
    match outcome {
        Outcome::Read(drives, history, undecided) => {
            state.drives = Some(drives);
            state.play_undecided = undecided;
            state.read_at = Some(std::time::Instant::now());
            state.history = history;
            ("Xbox drives checked. No files were changed.".into(), true)
        }
        Outcome::BackedUp(result) => {
            state.drives = None;
            settle(
                state,
                result.map(|()| "The whole drive is backed up. The drive was not changed.".into()),
                "The drive was not backed up. The drive was not changed.",
            )
        }
        Outcome::Previewed(Ok((snapshot, preview))) => {
            state.confirm = Some((*snapshot, *preview));
            // An earlier refusal says nothing about this confirmation.
            state.feedback = None;
            (
                "Checked what restoring the entire Xbox virtual drive would change. Nothing was changed yet.".into(),
                true,
            )
        }
        Outcome::Previewed(Err(why)) => settle(
            state,
            Err(why),
            "The entire Xbox virtual drive cannot be restored from this backup. Nothing was changed.",
        ),
        Outcome::Restored(result) => {
            state.drives = None;
            settle(state, result.map(restored_text), RESTORE_FAILED)
        }
        Outcome::Deleted(result) => {
            state.drives = None;
            settle(
                state,
                result.map(|()| "The drive backup was deleted. The drive was not changed.".into()),
                "The drive backup was not deleted.",
            )
        }
        Outcome::Undone(result) => {
            state.drives = None;
            undo_settled(state, result)
        }
        Outcome::Measured(game, result) => game_measured(state, game, result),
        Outcome::GameBackedUp(game, result) => game_backed_up(state, game, result),
        Outcome::GameBackups(title_id, found) => {
            state.game_backups = Some((title_id, found));
            (
                "Listed this game's Xbox save backups. No files were changed.".into(),
                true,
            )
        }
        Outcome::Exported(Ok(folder)) => {
            let message = format!(
                "A copy of the save is in {}. The drive was not changed.",
                folder.display()
            );
            state.feedback = Some((true, message.clone()));
            (message, true)
        }
        Outcome::Exported(Err(why)) => {
            let message = format!("The save was not exported. The drive was not changed. {why}");
            state.feedback = Some((false, message.clone()));
            (message, false)
        }
    }
}

const RESTORE_FAILED: &str = "The restore did not finish.";
/// Undo's own result text (what is on the drive, what to do) follows.
const UNDO_FAILED: &str = "Undo ran into a problem.";
/// An Undo EmuWiz declined before touching anything; the reason follows.
const UNDO_REFUSED: &str = "Undo was not done, and EmuWiz changed nothing on the drive.";

/// What a finished restore says, `opened` when a program opened the drive
/// while it was replaced.
fn restored_text(opened: bool) -> String {
    if opened {
        "The drive is back as it was in the backup, but a program (probably xemu) opened the drive while it was being replaced. EmuWiz reversed nothing, so as not to pull the drive away from it. Close xemu; if it changed the drive, Undo will say so, and the drive as it was before the restore is kept as a backup either way.".into()
    } else {
        "The drive is back as it was in the backup. Undo puts the previous drive back.".into()
    }
}

/// What an Undo says: done, declined before anything was touched, or
/// started and not finished as asked.
fn undo_settled(
    state: &mut State,
    result: Result<bool, xbox_drive::DriveUndoError>,
) -> (String, bool) {
    match result {
        Err(xbox_drive::DriveUndoError::Refused(why)) => settle(state, Err(why), UNDO_REFUSED),
        result => settle(
            state,
            result.map(undone_text).map_err(|failed| failed.to_string()),
            UNDO_FAILED,
        ),
    }
}

/// What a finished Undo says.
fn undone_text(opened: bool) -> String {
    if opened {
        "The previous drive is back, but a program (probably xemu) opened the drive while it was being put back. EmuWiz reversed nothing. Close xemu before changing anything else.".into()
    } else {
        "The previous drive is back.".into()
    }
}

/// What a step that stopped unexpectedly (the worker ended) says.
fn stopped_text(error: &str) -> String {
    format!(
        "The step stopped unexpectedly ({error}). EmuWiz cannot be sure whether the drive was changed, so do not start xemu yet. The drive as it was before is kept under Whole drive backups (\"Kept before the restore\"), if the step got that far; putting that backup back returns the drive to it."
    )
}

fn settle(state: &mut State, result: Result<String, String>, failed: &str) -> (String, bool) {
    let (ok, message) = match result {
        Ok(done) => (true, done),
        Err(why) => (false, format!("{failed} {why}")),
    };
    state.feedback = Some((ok, message.clone()));
    (message, ok)
}

pub(super) fn job_failed(app: &mut super::App, error: &str) {
    let state = &mut app.saves_states.xbox;
    state.job = None;
    state.game_cancel = None;
    match state.game_job.take() {
        // Measuring and backing up one game only ever read the drive.
        Some(game) => {
            let message = game_stopped_text(&game, now(), error);
            state.game_feedback = Some(GameResult {
                game,
                ok: false,
                message,
            });
        }
        None => state.feedback = Some((false, stopped_text(error))),
    }
}

/// "Halo's saves on /path/xbox_hdd.qcow2".
fn game_on_drive(game: &GameJob) -> String {
    format!("{}'s saves on {}", game.name, game.drive.display())
}

/// What a single-game measure or backup that stopped unexpectedly says: it
/// only read the drive, so the drive is as it was.
fn game_stopped_text(game: &GameJob, at: u64, error: &str) -> String {
    format!(
        "Backing up {} stopped unexpectedly at {} ({error}). The drive was only read, so it was not changed, and no backup was kept from this attempt.",
        game_on_drive(game),
        super::history_view::format_time(at)
    )
}

/// What a single-game measure or backup that did not finish says.
fn game_failed_text(game: &GameJob, at: u64, why: &str) -> String {
    format!(
        "Backing up {} failed at {}. Nothing was kept, and the drive was not changed. {why}",
        game_on_drive(game),
        super::history_view::format_time(at)
    )
}

/// A measure for one game: its confirmation (that game on that drive only).
fn game_measured(
    state: &mut State,
    game: GameJob,
    result: Result<xbox_drive::GameSizes, String>,
) -> (String, bool) {
    state.game_job = None;
    match result {
        Ok(sizes) => {
            let message = format!(
                "Measured {}. Nothing was copied or changed yet.",
                game_on_drive(&game)
            );
            state.game_confirm = Some((game, sizes));
            state.game_feedback = None;
            (message, true)
        }
        Err(why) => {
            let message = game_failed_text(&game, now(), &why);
            state.game_feedback = Some(GameResult {
                game,
                ok: false,
                message: message.clone(),
            });
            (message, false)
        }
    }
}

/// A finished single-game backup, said for that game on that drive only.
fn game_backed_up(
    state: &mut State,
    game: GameJob,
    result: Result<xbox_drive::GameBackup, String>,
) -> (String, bool) {
    state.game_job = None;
    state.game_cancel = None;
    // Listed again with the new backup.
    state.game_backups = None;
    let (ok, message) = match result {
        Ok(made) => {
            let files = made.manifest.items.iter().filter(|i| !i.folder).count();
            (
                true,
                format!(
                    "{} were backed up at {} ({files} file(s), {}), each checked after copying. The drive was not changed.",
                    game_on_drive(&game),
                    super::history_view::format_time(made.manifest.created_unix_seconds),
                    size_text(made.size_bytes())
                ),
            )
        }
        Err(why) if why == xbox_drive::GAME_BACKUP_CANCELLED => (
            false,
            format!(
                "Backing up {} was cancelled at {}. No backup was kept, and the drive was not changed.",
                game_on_drive(&game),
                super::history_view::format_time(now())
            ),
        ),
        Err(why) => (false, game_failed_text(&game, now(), &why)),
    };
    state.game_feedback = Some(GameResult {
        game,
        ok,
        message: message.clone(),
    });
    (message, ok)
}

/// The measured backup waiting for confirmation, if it is `title_id` on
/// `drive`.
fn game_confirm_for<'a>(
    state: &'a State,
    drive: &Path,
    title_id: &str,
) -> Option<&'a (GameJob, xbox_drive::GameSizes)> {
    state
        .game_confirm
        .as_ref()
        .filter(|(game, _)| game.is(drive, title_id))
}

/// The last single-game result, if it is `title_id` on `drive`: (ok,
/// message).
fn game_feedback_for<'a>(
    state: &'a State,
    drive: &Path,
    title_id: &str,
) -> Option<(bool, &'a str)> {
    state
        .game_feedback
        .as_ref()
        .filter(|result| result.game.is(drive, title_id))
        .map(|result| (result.ok, result.message.as_str()))
}

/// Why the single-game buttons are greyed out while another Xbox step
/// runs, if they are.
fn game_busy_reason(state: &State, waiting: bool) -> Option<String> {
    state.job?;
    Some(match (&state.game_job, waiting) {
        (_, true) => {
            "Another Xbox step is waiting to start; this one can start when it has finished.".into()
        }
        (Some(game), false) => format!(
            "A backup of {} is running. This can start when it has finished.",
            game_on_drive(game)
        ),
        (None, false) => {
            "Another Xbox step is running. This can start when it has finished.".into()
        }
    })
}

/// Whether this game is an Original Xbox game (not Xbox 360).
pub(super) fn is_xbox_game(game: &super::library::Game) -> bool {
    super::cheat_finder_page::screens::is_xbox(&game.platform)
}

fn size_text(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// How soon a drive that was open is looked at again while the page shows.
const BUSY_DRIVE_RECHECK: std::time::Duration = std::time::Duration::from_secs(10);

impl State {
    /// Some drive was not read because it was open.
    fn waiting_for_a_drive(&self) -> bool {
        self.drives
            .as_ref()
            .is_some_and(|drives| drives.iter().any(|drive| drive.busy))
    }

    /// Time to look again at a drive that was open (only the process check
    /// runs until it is closed).
    fn look_again_when_closed(&self) -> bool {
        self.waiting_for_a_drive()
            && self
                .read_at
                .is_none_or(|at| at.elapsed() >= BUSY_DRIVE_RECHECK)
    }
}

/// The Xbox section of an Xbox game's Saves page.
pub(super) fn show(ui: &mut egui::Ui, app: &mut super::App, game: &super::library::Game) {
    ui.add_space(theme::SPACE_SM);
    ui.heading("Xbox saves");
    let busy = app.saves_states.xbox.job.is_some();
    // The list stays on screen while it is read again (no blinking), and
    // nothing is re-read under an open restore confirmation.
    if !busy
        && app.saves_states.xbox.confirm.is_none()
        && app.saves_states.xbox.look_again_when_closed()
    {
        app.start_xbox_recheck();
    } else if app.saves_states.xbox.waiting_for_a_drive() {
        ui.ctx().request_repaint_after(BUSY_DRIVE_RECHECK);
    }
    if app.saves_states.xbox.drives.is_none() && !busy {
        app.start_xbox_saves("Reading Xbox drives", Job::Read);
    }
    // Only a chosen folder consumes the waiting save; a cancelled pick
    // leaves nothing behind but the waiting choice, replaced by the next.
    if let Some(destination) = crate::ui::picker::take(ui.ctx(), egui::Id::new(PICK_SLOT))
        && let Some((drive, title_id, save_id)) = app.saves_states.xbox.export.take()
    {
        app.start_xbox_saves(
            "Exporting an Xbox save",
            Job::Export {
                drive,
                title_id,
                save_id,
                destination,
            },
        );
    }
    let Some(drives) = app.saves_states.xbox.drives.clone() else {
        ui.weak("Reading xemu's drives…");
        return;
    };
    if drives.is_empty() {
        ui.weak("No xemu with a virtual hard drive was found. Set up xemu in Emulator Setup to play Original Xbox games and keep their saves.");
        return;
    }
    for drive in &drives {
        if let Err(why) = &drive.listing {
            ui.colored_label(
                theme::warning(ui),
                format!("{}: {why}", drive.drive.display()),
            );
        }
    }
    let title_id = match title_route(&game.archive) {
        TitleRoute::Recorded(id) => Some(id),
        TitleRoute::Guessed => {
            ui.label(TITLE_GUESSED);
            confirm_xbox_buttons(ui, app, game);
            None
        }
        TitleRoute::Packed => {
            ui.label(TITLE_PACKED);
            None
        }
        TitleRoute::Read => {
            let key = title_key(&game.archive);
            let state = &mut app.saves_states.xbox;
            let mut retry = false;
            let id = match state.title_read_state(key) {
                Some(TitleReadState::Done(Ok(id))) => Some(id),
                Some(TitleReadState::Done(Err(why))) => {
                    ui.label(format!(
                        "EmuWiz could not read this game's Xbox title ID from the disc ({why}), so it cannot tell which saves on the drive are its. Nothing was changed. Saves are never matched by name alone."
                    ));
                    retry = ui.button("Try again").clicked();
                    None
                }
                Some(TitleReadState::NotAnswering) => {
                    ui.label("The disc is not answering, so EmuWiz cannot read this game's title ID now. Nothing was changed. Check that its drive is connected, then try again.");
                    retry = ui.button("Try again").clicked();
                    None
                }
                Some(TitleReadState::Reading) => {
                    ui.weak("Reading this game's title ID from the disc…");
                    // An idle window still turns to "not answering" on time.
                    if let Some(left) = state.title_read_time_left(key) {
                        ui.ctx().request_repaint_after(left);
                    }
                    None
                }
                Some(TitleReadState::WaitingForOtherReads) => {
                    ui.label(format!("EmuWiz is still waiting for discs that have not answered (it reads at most {TITLE_READ_LIMIT} at once), so it has not read this game's title ID yet. Nothing was changed. Check that your game drives are connected, then try again."));
                    retry = ui.button("Try again").clicked();
                    None
                }
                None => {
                    let path = game.archive.absolute_path.clone();
                    let platform = game.archive.platform.clone();
                    state.start_title_read(key, Some(ui.ctx().clone()), move || {
                        read_title_id(&path, platform.as_deref())
                    });
                    ui.weak("Reading this game's title ID from the disc…");
                    None
                }
            };
            if retry {
                state.retry_title_read(key);
            }
            id
        }
    };
    let Some(title_id) = title_id else {
        ui.weak(DRIVE_NOTE);
        return;
    };
    let saves = xbox_drive::saves_for_title(&drives, &title_id);
    if saves.is_empty() {
        if drives.iter().any(|d| d.listing.is_err()) {
            ui.weak("EmuWiz could not read every xemu drive (see above), so it cannot say whether this game has saves.");
        } else {
            ui.weak("No saves for this game on any xemu drive.");
        }
    }
    for (drive, save) in saves {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong(save.save_name.as_deref().unwrap_or("Unnamed save"));
                if let Some(title) = &save.title_name {
                    ui.label(format!("· {title}"));
                }
                match &save.too_large {
                    Some(why) => ui.label(format!(
                        "· too big for EmuWiz to read ({why}); it is kept in whole-drive backups"
                    )),
                    None => ui.label(format!(
                        "· {} · {} file(s)",
                        size_text(save.size_bytes),
                        save.files.len()
                    )),
                };
            });
            ui.weak(if app.saves_states.xbox.play_undecided.is_some() {
                format!("On an xemu drive ({})", drive.drive.display())
            } else if drive.in_use_by_play {
                format!("On the drive Play uses ({})", drive.drive.display())
            } else {
                format!(
                    "On another xemu's drive, not used by Play ({})",
                    drive.drive.display()
                )
            });
            ui.label(
                egui::RichText::new(format!(
                    "Matched by the console's own folder for title ID {}: not a confirmed identity.",
                    save.title_id
                ))
                .color(theme::muted(ui)),
            );
            if ui
                .add_enabled(!busy, egui::Button::new("Export a copy…"))
                .on_hover_text("Copies this save's files out of the drive into a folder you choose. The drive is only read.")
                .clicked()
            {
                app.saves_states.xbox.export = Some((
                    drive.drive.clone(),
                    save.title_id.clone(),
                    save.save_id.clone(),
                ));
                crate::ui::picker::request(
                    ui.ctx(),
                    egui::Id::new(PICK_SLOT),
                    crate::ui::picker::PickRequest::folder("Choose where to put the copy"),
                );
            }
        });
    }
    show_game_backups(
        ui,
        app,
        &title_id,
        &game.title,
        &saves_drives(&drives, &title_id),
        busy,
    );
    show_drives(ui, app, &drives, busy);
    if let Some((ok, message)) = &app.saves_states.xbox.feedback {
        let color = if *ok {
            theme::success(ui)
        } else {
            theme::warning(ui)
        };
        ui.colored_label(color, message);
    }
    ui.weak(DRIVE_NOTE);
}

/// The drives holding saves of `title_id`, each once, in the listed order.
fn saves_drives(drives: &[DriveSaves], title_id: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for (drive, _) in xbox_drive::saves_for_title(drives, title_id) {
        if !out.contains(&drive.drive) {
            out.push(drive.drive.clone());
        }
    }
    out
}

/// What a measured game backup would hold, in plain words.
pub(super) fn game_backup_plan(sizes: &xbox_drive::GameSizes) -> (String, GameDataOffer) {
    let saves = format!(
        "Every save of {}: {} file(s), {}.",
        sizes.title_name.as_deref().unwrap_or(&sizes.title_id),
        sizes.saves_files,
        size_text(sizes.saves_bytes)
    );
    match &sizes.title_data {
        None => (saves, GameDataOffer::None),
        Some(data) if data.damaged.is_some() => (
            format!(
                "{saves} The game's own data on the drive could not be read ({}), so only the saves are backed up.",
                data.damaged.as_deref().unwrap_or_default()
            ),
            GameDataOffer::Damaged,
        ),
        Some(data) if data.too_large.is_some() => (
            format!(
                "{saves} The game's own data on the drive ({}) is more than EmuWiz copies, so only the saves are backed up; it stays in whole-drive backups.",
                size_text(data.bytes)
            ),
            GameDataOffer::TooLarge,
        ),
        Some(data) if data.is_large() => (
            format!(
                "{saves} The game also keeps {} of its own data on the drive (downloaded content or caches). Include it only if you want a copy of that too.",
                size_text(data.bytes)
            ),
            GameDataOffer::Choose(data.bytes),
        ),
        Some(data) => (
            format!(
                "{saves} The game's own data on the drive ({}) is included.",
                size_text(data.bytes)
            ),
            GameDataOffer::Included,
        ),
    }
}

/// Whether the game's own data folder is offered with its saves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GameDataOffer {
    /// The drive has none for this game.
    None,
    /// Small: included without asking.
    Included,
    /// Large (bytes): the person chooses.
    Choose(u64),
    /// More than EmuWiz copies: saves only.
    TooLarge,
    /// Damaged, so it cannot be read: saves only.
    Damaged,
}

/// "Back up this game's saves", its confirmation, and the game's backups.
/// Everything here is this game's (`title_id`) only, and each drive's
/// measure, backup and result are shown with that drive only.
fn show_game_backups(
    ui: &mut egui::Ui,
    app: &mut super::App,
    title_id: &str,
    name: &str,
    drives: &[PathBuf],
    busy: bool,
) {
    let listed = app
        .saves_states
        .xbox
        .game_backups
        .as_ref()
        .is_some_and(|(id, _)| id.eq_ignore_ascii_case(title_id));
    if !listed && !busy {
        app.start_xbox_saves(
            "Listing this game's Xbox save backups",
            Job::ListGameBackups(title_id.to_string()),
        );
    }
    // Still in the shared queue, not yet started.
    let waiting = app
        .saves_states
        .xbox
        .job
        .and_then(|id| app.activity.jobs.get(&id))
        .is_some_and(|job| job.phase == super::activity::Phase::Queued);
    let busy_reason = game_busy_reason(&app.saves_states.xbox, waiting);
    for drive in drives {
        let game = GameJob {
            drive: drive.clone(),
            title_id: title_id.to_ascii_uppercase(),
            name: name.to_string(),
        };
        show_game_backup_for_drive(
            ui,
            app,
            &game,
            drives.len() > 1,
            busy,
            waiting,
            busy_reason.as_deref(),
        );
        if let Some((ok, message)) = game_feedback_for(&app.saves_states.xbox, drive, title_id) {
            let color = if ok {
                theme::success(ui)
            } else {
                theme::warning(ui)
            };
            ui.colored_label(color, message);
        }
    }
    let backups = match &app.saves_states.xbox.game_backups {
        Some((id, found)) if id.eq_ignore_ascii_case(title_id) && !found.is_empty() => {
            found.clone()
        }
        _ => return,
    };
    ui.collapsing(
        format!("Backups of this game's saves ({})", backups.len()),
        |ui| {
            for backup in &backups {
                ui.label(game_backup_line(backup));
                ui.weak(format!("From {}", backup.manifest.drive.display()));
            }
            ui.weak(GAME_BACKUP_NOTE);
        },
    );
}

/// One drive's part of [`show_game_backups`]: the measure or backup under
/// way (with Cancel), the confirmation, or the button.
fn show_game_backup_for_drive(
    ui: &mut egui::Ui,
    app: &mut super::App,
    game: &GameJob,
    several_drives: bool,
    busy: bool,
    waiting: bool,
    busy_reason: Option<&str>,
) {
    let name = &game.name;
    let xbox = &app.saves_states.xbox;
    let another_game_running = xbox.game_job.is_some();
    if xbox
        .game_job
        .as_ref()
        .is_some_and(|running| running.is(&game.drive, &game.title_id))
    {
        let cancel = xbox.game_cancel.clone();
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            match &cancel {
                _ if waiting => {
                    ui.label(format!(
                        "Backing up {}: waiting to start…",
                        game_on_drive(game)
                    ));
                }
                Some(cancel) if cancel.load(std::sync::atomic::Ordering::Relaxed) => {
                    ui.label(format!("Stopping the backup of {}…", game_on_drive(game)));
                }
                Some(cancel) => {
                    ui.label(format!(
                        "Backing up {}. The drive is only read.",
                        game_on_drive(game)
                    ));
                    if ui
                        .button("Cancel")
                        .on_hover_text(
                            "Stops the backup. Nothing is kept, and the drive is not changed.",
                        )
                        .clicked()
                    {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                None => {
                    ui.label(format!(
                        "Measuring {}. The drive is only read.",
                        game_on_drive(game)
                    ));
                }
            }
        });
        return;
    }
    if let Some((confirm, sizes)) = game_confirm_for(xbox, &game.drive, &game.title_id).cloned() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong(format!("Back up {name}'s saves from {}?", confirm.drive.display()));
            let (plan, offer) = game_backup_plan(&sizes);
            ui.label(plan);
            ui.weak("EmuWiz only reads the drive, while xemu is closed, and checks every file after copying it.");
            let mut start = None;
            let reason = busy_reason.unwrap_or_default();
            ui.horizontal_wrapped(|ui| {
                let mut offer_button = |ui: &mut egui::Ui, label: String, include: bool| {
                    if ui
                        .add_enabled(!busy, egui::Button::new(label))
                        .on_disabled_hover_text(reason)
                        .clicked()
                    {
                        start = Some(include);
                    }
                };
                match offer {
                    GameDataOffer::Choose(bytes) => {
                        offer_button(ui, "Back up saves only".into(), false);
                        offer_button(
                            ui,
                            format!("Back up saves and game data ({})", size_text(bytes)),
                            true,
                        );
                    }
                    GameDataOffer::Included => offer_button(ui, "Back up".into(), true),
                    GameDataOffer::Damaged => offer_button(ui, "Back up saves only".into(), false),
                    GameDataOffer::None | GameDataOffer::TooLarge => {
                        offer_button(ui, "Back up".into(), false);
                    }
                }
                if ui.button("Cancel").clicked() {
                    app.saves_states.xbox.game_confirm = None;
                }
            });
            if let Some(include_title_data) = start {
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let xbox = &mut app.saves_states.xbox;
                xbox.game_confirm = None;
                xbox.game_feedback = None;
                xbox.game_job = Some(confirm.clone());
                xbox.game_cancel = Some(cancel.clone());
                app.start_xbox_saves(
                    "Backing up one Xbox game's saves",
                    Job::BackupGame {
                        game: confirm,
                        include_title_data,
                        cancel,
                    },
                );
                if app.saves_states.xbox.job.is_none() {
                    // It did not start: nothing is under way.
                    app.saves_states.xbox.game_job = None;
                    app.saves_states.xbox.game_cancel = None;
                }
            }
        });
        return;
    }
    let label = if several_drives {
        format!("{GAME_BACKUP_BUTTON} ({})", game.drive.display())
    } else {
        GAME_BACKUP_BUTTON.to_string()
    };
    if ui
        .add_enabled(!busy, egui::Button::new(label))
        .on_hover_text("Keeps a checked copy of every save of this game inside EmuWiz. The drive is only read.")
        .on_disabled_hover_text(busy_reason.unwrap_or_default())
        .clicked()
    {
        let xbox = &mut app.saves_states.xbox;
        xbox.game_feedback = None;
        xbox.game_job = Some(game.clone());
        app.start_xbox_saves(
            "Measuring one Xbox game's saves",
            Job::MeasureGame(game.clone()),
        );
        if app.saves_states.xbox.job.is_none() {
            app.saves_states.xbox.game_job = None;
        }
    }
    // Greyed out by another game's backup: said in words, not only on hover.
    if busy
        && another_game_running
        && let Some(reason) = busy_reason
    {
        ui.weak(reason);
    }
}

/// One single-game backup in the list.
pub(super) fn game_backup_line(backup: &xbox_drive::GameBackup) -> String {
    let what = match backup.manifest.title_data {
        xbox_drive::TitleDataChoice::Included => "saves and game data",
        xbox_drive::TitleDataChoice::NotIncluded | xbox_drive::TitleDataChoice::NoneOnDrive => {
            "saves"
        }
    };
    format!(
        "{} · {} save(s) · {} · {what}",
        super::history_view::format_time(backup.manifest.created_unix_seconds),
        backup.save_count(),
        size_text(backup.size_bytes()),
    )
}

fn change_text(change: SaveChange) -> &'static str {
    match change {
        SaveChange::Lost => "would be lost: it is not in the backup",
        SaveChange::GoesBack => "goes back to how it was in the backup",
        SaveChange::ComesBack => "comes back from the backup",
        SaveChange::Unchanged => "stays the same",
    }
}

/// Whole-drive backup, restore and Undo, one group per drive.
fn show_drives(ui: &mut egui::Ui, app: &mut super::App, drives: &[DriveSaves], busy: bool) {
    if let Some((snapshot, preview)) = app.saves_states.xbox.confirm.clone() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong(format!(
                "Restore the entire Xbox virtual drive from {}?",
                super::history_view::format_time(snapshot.manifest.snapshot_unix_seconds)
            ));
            ui.colored_label(theme::warning(ui), WHOLE_DRIVE_WARNING);
            match preview.console {
                xbox_drive::ConsoleMatch::Same => {}
                xbox_drive::ConsoleMatch::Different => {
                    ui.colored_label(theme::warning(ui), CONSOLE_CHANGED);
                }
                xbox_drive::ConsoleMatch::Unknown => {
                    ui.weak(CONSOLE_UNKNOWN);
                }
            }
            let mut unchanged = 0;
            for line in &preview.lines {
                if line.change == SaveChange::Unchanged {
                    unchanged += 1;
                    continue;
                }
                ui.label(format!(
                    "• {} – {}: {}",
                    line.save
                        .title_name
                        .as_deref()
                        .unwrap_or(&line.save.title_id),
                    line.save.save_name.as_deref().unwrap_or("Unnamed save"),
                    change_text(line.change)
                ));
            }
            if unchanged > 0 {
                ui.weak(format!("{unchanged} other save(s) stay the same."));
            }
            if let Some(count) = preview.emulator_snapshots.filter(|count| *count > 0) {
                ui.colored_label(
                    theme::warning(ui),
                    format!("xemu keeps {count} snapshot(s) of its own inside this drive. They go back to how they were in the backup too."),
                );
            }
            if preview
                .lines
                .iter()
                .all(|l| l.change == SaveChange::Unchanged)
            {
                ui.weak("No save would change.");
            }
            let space = &preview.space;
            let free = |bytes: Option<u64>| bytes.map_or_else(|| "unknown".to_string(), size_text);
            for disk in &space.disks {
                ui.weak(format!(
                    "Needs {} free on the disk of {} ({} free).",
                    size_text(disk.needed),
                    disk.folder.display(),
                    free(disk.free),
                ));
            }
            ui.weak("The drive as it is now is kept as a backup first.");
            let enough = space.enough();
            if !enough {
                ui.colored_label(
                    theme::warning(ui),
                    "Not enough free space. Free some space, or delete an old drive backup below, then try again.",
                );
            }
            // A look after the confirmation opened may find Play's xemu
            // undecided: then this restore is not offered either.
            let decided = app.saves_states.xbox.play_undecided.is_none();
            if let Some(drive) = app
                .saves_states
                .xbox
                .drives
                .iter()
                .flatten()
                .find(|d| d.drive == preview.drive)
            {
                ui.weak(drive_copy_line(drive, !decided));
                if decided && !drive.in_use_by_play {
                    ui.colored_label(theme::warning(ui), NOT_PLAYS_COPY);
                }
            }
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !busy && enough && decided,
                        egui::Button::new(RESTORE_DRIVE_BUTTON),
                    )
                    .clicked()
                {
                    app.saves_states.xbox.confirm = None;
                    let eeprom = app
                        .saves_states
                        .xbox
                        .history
                        .get(&preview.drive)
                        .and_then(|h| h.eeprom.clone());
                    let profile = app
                        .saves_states
                        .xbox
                        .drives
                        .iter()
                        .flatten()
                        .find(|d| d.drive == preview.drive)
                        .and_then(|d| d.used_by.first().cloned())
                        .unwrap_or_default();
                    app.start_xbox_saves(
                        "Restoring the entire Xbox virtual drive",
                        Job::Restore {
                            snapshot: Box::new(snapshot.clone()),
                            preview: Box::new(preview.clone()),
                            profile,
                            eeprom,
                        },
                    );
                }
                if ui.button("Cancel").clicked() {
                    app.saves_states.xbox.confirm = None;
                }
            });
        });
        return;
    }
    if let Some((drive, snapshot)) = app.saves_states.xbox.delete.clone() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.strong(format!(
                "Delete the drive backup from {}?",
                super::history_view::format_time(snapshot.manifest.snapshot_unix_seconds)
            ));
            ui.label(format!(
                "This frees {}. The backup cannot be brought back. The drive itself is not changed.",
                size_text(snapshot.manifest.source_size_bytes)
            ));
            let only_one = app
                .saves_states
                .xbox
                .history
                .get(&drive)
                .is_some_and(|h| h.backups.len() <= 1);
            if only_one {
                ui.colored_label(
                    theme::warning(ui),
                    "This is the only backup of this drive. After deleting it there is no copy to go back to.",
                );
            }
            let restored_after = app
                .saves_states
                .xbox
                .history
                .get(&drive)
                .and_then(|h| h.restores.first())
                .is_some_and(|last| last.applied_unix_seconds >= snapshot.manifest.snapshot_unix_seconds);
            if snapshot
                .manifest
                .snapshot_id
                .ends_with(xbox_drive::BEFORE_RESTORE_SUFFIX)
                && restored_after
            {
                ui.colored_label(
                    theme::warning(ui),
                    "This is the copy kept before the last restore. If Undo cannot put the drive back, this copy is the way back.",
                );
            }
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new("Delete this backup"))
                    .clicked()
                {
                    app.saves_states.xbox.delete = None;
                    app.start_xbox_saves(
                        "Deleting an Xbox drive backup",
                        Job::Delete {
                            drive: drive.clone(),
                            snapshot: Box::new(snapshot.clone()),
                        },
                    );
                }
                if ui.button("Keep it").clicked() {
                    app.saves_states.xbox.delete = None;
                }
            });
        });
        return;
    }
    let undecided = app.saves_states.xbox.play_undecided.clone();
    if let Some(why) = &undecided {
        ui.colored_label(theme::warning(ui), play_undecided_text(why));
        if ui
            .button(crate::emulator_setup::play_copy::OPEN_SETUP)
            .clicked()
        {
            app.go(super::routes::Route::Section(
                super::routes::Section::Emulators,
            ));
        }
    }
    ui.collapsing("Whole drive backups", |ui| {
        for drive in drives {
            let history = app
                .saves_states
                .xbox
                .history
                .get(&drive.drive)
                .cloned()
                .unwrap_or_default();
            ui.strong(drive.drive.display().to_string());
            ui.weak(drive_copy_line(drive, undecided.is_some()));
            ui.horizontal_wrapped(|ui| {
                // A drive whose saves cannot all be read is still backed up
                // (the backup copies the file; it refuses only what is not
                // an Xbox drive at all, with the reason).
                if let Some(why) = &history.backup_limit {
                    ui.weak(why);
                } else if ui
                    .add_enabled(!busy, egui::Button::new("Back up whole drive"))
                    .on_hover_text("Keeps a full copy of this drive: every game's saves on it. The drive is only read.")
                    .clicked()
                {
                    app.start_xbox_saves(
                        "Backing up an Xbox drive",
                        Job::Backup {
                            drive: drive.drive.clone(),
                            profile: drive.used_by.first().cloned().unwrap_or_default(),
                            eeprom: history.eeprom.clone(),
                        },
                    );
                }
                if let Some(last) = history.restores.first()
                    && history.backup_limit.is_none()
                    && ui
                        .add_enabled(!busy, egui::Button::new("Undo last drive restore"))
                        .on_hover_text("Puts back the drive that the last restore replaced.")
                        .clicked()
                {
                    app.start_xbox_saves("Undoing an Xbox drive restore", Job::Undo(Box::new(last.clone())));
                }
            });
            if history.backups.is_empty() {
                ui.weak("No whole-drive backups yet.");
            } else {
                let used: u64 = history
                    .backups
                    .iter()
                    .map(|b| b.manifest.source_size_bytes)
                    .sum();
                ui.weak(format!(
                    "{} backup(s) of this drive use {}. EmuWiz never deletes them by itself.",
                    history.backups.len(),
                    size_text(used)
                ));
            }
            let undo_bytes = history.undo_bytes;
            if undo_bytes > 0 {
                ui.weak(format!(
                    "The copies Undo uses for {} restore(s) of this drive take {}.",
                    history.restores.len(),
                    size_text(undo_bytes)
                ));
            }
            for snapshot in &history.backups {
                ui.horizontal_wrapped(|ui| {
                    let kind = if snapshot
                        .manifest
                        .snapshot_id
                        .ends_with(xbox_drive::BEFORE_RESTORE_SUFFIX)
                    {
                        "Kept before the restore on"
                    } else {
                        "Backup from"
                    };
                    ui.label(format!(
                        "{kind} {} · {}",
                        super::history_view::format_time(snapshot.manifest.snapshot_unix_seconds),
                        size_text(snapshot.manifest.source_size_bytes)
                    ));
                    if ui
                        .add_enabled(!busy, egui::Button::new("Delete…"))
                        .clicked()
                    {
                        app.saves_states.xbox.delete =
                            Some((drive.drive.clone(), snapshot.clone()));
                    }
                    if history.backup_limit.is_none()
                        && undecided.is_none()
                        && ui
                        .add_enabled(
                            !busy,
                            egui::Button::new(format!("{RESTORE_DRIVE_BUTTON}…")),
                        )
                        .on_hover_text(
                            "Every Xbox game's saves on this drive go back to this backup. Shows each save that would change before anything happens.",
                        )
                        .clicked()
                    {
                        app.start_xbox_saves(
                            "Checking an Xbox drive backup",
                            Job::Preview {
                                snapshot: Box::new(snapshot.clone()),
                                drive: drive.drive.clone(),
                                eeprom: history.eeprom.clone(),
                            },
                        );
                    }
                });
            }
            ui.add_space(theme::SPACE_SM);
        }
    });
}

/// Space taken by the drives the restores replaced, kept for Undo. Read
/// from the metadata of the files only, on the worker.
fn undo_copies_bytes(drive: &std::path::Path, restores: &[SaveRestoreReceipt]) -> u64 {
    let Some(name) = drive.file_name() else {
        return 0;
    };
    restores
        .iter()
        .filter_map(|receipt| receipt.backup_snapshot_path.as_ref())
        .filter_map(|backup| std::fs::symlink_metadata(backup.join("files").join(name)).ok())
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.len())
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The owner's wording (2026-12-22): the restore is named for what it
    /// is, and its warning says every game's progress is affected.
    #[test]
    fn the_drive_restore_says_it_restores_the_entire_drive_for_every_game() {
        assert_eq!(RESTORE_DRIVE_BUTTON, "Restore entire Xbox virtual drive");
        assert!(WHOLE_DRIVE_WARNING.starts_with("Every game's progress is affected."));
        assert!(WHOLE_DRIVE_WARNING.contains("backed up first"));
        assert!(WHOLE_DRIVE_WARNING.contains("Undo"));
    }

    fn xbox_row(file: &str, kind: &str, source: &str) -> archivefs_core::PersistedArchive {
        archivefs_core::PersistedArchive {
            id: 7,
            source_folder_id: 1,
            relative_path: file.into(),
            absolute_path: format!("/fixture/{file}").into(),
            archive_kind: kind.into(),
            display_name: "Some Game".into(),
            normalized_name: "some game".into(),
            size_bytes: Some(1),
            modified_time_unix_seconds: Some(1),
            platform: Some("Xbox".into()),
            platform_source: Some(source.into()),
            last_known_health: "pending".into(),
            last_seen_at: "fixture".into(),
            last_verified_missing_at: None,
            identity_report: None,
        }
    }

    fn settle_read(state: &mut State, key: TitleKey) -> TitleReadState {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match state.title_read_state(key) {
                Some(TitleReadState::Reading) if std::time::Instant::now() < until => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Some(answer) => return answer,
                None => panic!("no read for {key:?}"),
            }
        }
    }

    /// A disc that never answers holds nothing else up: the read has its
    /// own thread, the page's shared job slot stays free, another drive job
    /// still finishes, and after the patience the page offers Try again.
    #[test]
    fn a_title_read_that_never_returns_holds_nothing_up() {
        let mut state = State::default();
        let key = (7, Some(1), Some(1));
        let (_never, hang) = std::sync::mpsc::channel::<()>();
        state.start_title_read(key, None, move || {
            let _ = hang.recv();
            Err("released".into())
        });
        assert_eq!(state.title_read_state(key), Some(TitleReadState::Reading));
        assert!(state.job.is_none(), "the shared job slot stays free");

        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(matches!(run(Job::Read), Outcome::Read(..)));
        });
        assert_eq!(
            finished.recv_timeout(std::time::Duration::from_secs(10)),
            Ok(true),
            "another drive job finishes while the read hangs"
        );

        state.title_reads.get_mut(&key).unwrap().started -= TITLE_READ_PATIENCE;
        assert_eq!(
            state.title_read_state(key),
            Some(TitleReadState::NotAnswering)
        );
        state.retry_title_read(key);
        assert_eq!(state.title_read_state(key), None, "Try again starts afresh");
        state.start_title_read(key, None, || Ok("4D530058".into()));
        assert_eq!(
            settle_read(&mut state, key),
            TitleReadState::Done(Ok("4D530058".into()))
        );
    }

    /// One game's disc hanging never stops another game's read; repeated
    /// Try again on a hung disc cannot pile up threads past the limit, and a
    /// game that cannot start then says so and offers Try again, never an
    /// endless "Reading".
    #[test]
    fn a_hung_disc_never_stops_another_games_title_read() {
        let mut state = State::default();
        let a = (1, Some(1), Some(1));
        let b = (2, Some(1), Some(1));
        let c = (3, Some(1), Some(1));
        let (release, hang) = std::sync::mpsc::channel::<()>();
        let hang = std::sync::Arc::new(std::sync::Mutex::new(hang));
        let hung = |hang: std::sync::Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>| {
            move || {
                let _ = hang.lock().unwrap().recv();
                Err("released".to_string())
            }
        };
        state.start_title_read(a, None, hung(hang.clone()));
        state.start_title_read(b, None, || Ok("4D530064".into()));
        assert_eq!(
            settle_read(&mut state, b),
            TitleReadState::Done(Ok("4D530064".into())),
            "B is read while A hangs"
        );

        // A is given up on and tried again: its first thread still counts.
        state.title_reads.get_mut(&a).unwrap().started -= TITLE_READ_PATIENCE;
        assert_eq!(
            state.title_read_state(a),
            Some(TitleReadState::NotAnswering)
        );
        state.retry_title_read(a);
        state.start_title_read(a, None, hung(hang.clone()));
        state.start_title_read(c, None, || Ok("4D530058".into()));
        assert_eq!(
            state.title_read_state(c),
            Some(TitleReadState::WaitingForOtherReads),
            "the limit is reached: C says so instead of reading forever"
        );

        // The hung reads end (the drive answers); Try again reads C.
        drop(release);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while state
            .title_threads
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
            && std::time::Instant::now() < until
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        state.retry_title_read(c);
        state.start_title_read(c, None, || Ok("4D530058".into()));
        assert_eq!(
            settle_read(&mut state, c),
            TitleReadState::Done(Ok("4D530058".into()))
        );
    }

    /// A read that failed while the drive was away is read again once the
    /// player looks for saves again, and the title ID is then shown.
    #[test]
    fn a_failed_title_read_is_tried_again_after_looking_again() {
        let mut state = State::default();
        let key = (7, Some(1), Some(1));
        state.start_title_read(key, None, || Err("the drive is not connected".into()));
        assert!(matches!(
            settle_read(&mut state, key),
            TitleReadState::Done(Err(_))
        ));
        // The failure is remembered until the player looks again.
        assert!(matches!(
            state.title_read_state(key),
            Some(TitleReadState::Done(Err(_)))
        ));
        let other = (8, Some(1), Some(1));
        state.title_ids.insert(other, Ok("4D530064".into()));
        state.forget_failed_title_reads();
        assert_eq!(state.title_read_state(key), None);
        assert_eq!(
            state.title_read_state(other),
            Some(TitleReadState::Done(Ok("4D530064".into()))),
            "a title ID that was read is kept"
        );
        state.start_title_read(key, None, || Ok("4D530058".into()));
        assert_eq!(
            settle_read(&mut state, key),
            TitleReadState::Done(Ok("4D530058".into()))
        );
    }

    /// A game's saves are matched only by a title ID EmuWiz can vouch for:
    /// a guessed system never reads one, a game inside a compressed file is
    /// never read through, and a confirmed loose disc is read on the worker.
    #[test]
    fn the_title_id_is_read_only_from_a_vouched_loose_disc() {
        let manual = archivefs_core::MANUAL_PLATFORM_SOURCE;
        assert_eq!(
            title_route(&xbox_row(
                "Game.iso",
                "direct_game_image",
                "heuristic-path-detector"
            )),
            TitleRoute::Guessed
        );
        assert_eq!(
            title_route(&xbox_row("Game.zip", "zip", manual)),
            TitleRoute::Packed
        );
        assert_eq!(
            title_route(&xbox_row("Game.7z", "direct_game_image", manual)),
            TitleRoute::Packed
        );
        assert_eq!(
            title_route(&xbox_row("Game.iso", "direct_game_image", manual)),
            TitleRoute::Read
        );
        assert!(
            TITLE_GUESSED.contains("Confirm")
                && TITLE_GUESSED.contains("folder")
                && TITLE_GUESSED.contains("name alone")
        );
        // The folder button confirms the game's own Xbox folder, and only
        // when Detect Systems can offer it.
        let mut named = xbox_row(
            "games/xbox/Some Game (USA)/Some Game (USA).iso",
            "direct_game_image",
            "folder_alias",
        );
        named.absolute_path = "/fixture/games/xbox/Some Game (USA)/Some Game (USA).iso".into();
        assert_eq!(
            folder_to_offer(&named, "Xbox"),
            Some(PathBuf::from("/fixture/games/xbox"))
        );
        named.platform_source = Some("heuristic-path-detector".into());
        assert_eq!(
            folder_to_offer(&named, "Xbox"),
            None,
            "Detect Systems does not offer a path-detector guess"
        );
        // A folder the person confirmed vouches like a choice for one game;
        // a folder-name guess never does.
        assert!(archivefs_core::platform_source_vouches_for_disc_identity(
            "confirmed_folder"
        ));
        assert!(!archivefs_core::platform_source_vouches_for_disc_identity(
            "heuristic-path-detector"
        ));
        assert!(TITLE_PACKED.contains("plain disc image") && TITLE_PACKED.contains(".iso"));
        // A packed game is told at once that it cannot be read, not first
        // asked to confirm its system.
        assert_eq!(
            title_route(&xbox_row("Game.zip", "zip", "heuristic-path-detector")),
            TitleRoute::Packed
        );
    }

    /// Every result the player reads says what happened to the drive and,
    /// when something needs doing, what to do.
    #[test]
    fn the_drive_messages_say_what_happened_and_what_to_do() {
        let restored = restored_text(false);
        assert!(restored.contains("back as it was") && restored.contains("Undo"));
        let opened = restored_text(true);
        assert!(opened.contains("opened the drive") && opened.contains("Close xemu"));
        assert!(!opened.contains("Nothing was changed"));
        assert_eq!(undone_text(false), "The previous drive is back.");
        let undo_opened = undone_text(true);
        assert!(undo_opened.contains("opened the drive") && undo_opened.contains("Close xemu"));
        let stopped = stopped_text("worker ended");
        assert!(
            stopped.contains("cannot be sure")
                && stopped.contains("do not start xemu")
                && stopped.contains("Kept before the restore")
                && !stopped.contains("open Saves again"),
            "{stopped}"
        );
        let mut state = State::default();
        let (message, ok) = settle(
            &mut state,
            Err("Nothing was changed: x.".into()),
            RESTORE_FAILED,
        );
        assert!(!ok);
        assert_eq!(
            message,
            "The restore did not finish. Nothing was changed: x."
        );
        let (message, _) = settle(&mut state, Err("The Undo WAS done: x.".into()), UNDO_FAILED);
        assert_eq!(message, "Undo ran into a problem. The Undo WAS done: x.");
    }

    /// The drive marked as Play's is the one Play's own answer names; when
    /// Play cannot tell (several copies, or its copy cannot start), no drive
    /// is marked and the reason is kept for the page; an emulator not wired
    /// yet keeps the page as it was.
    #[test]
    fn the_drive_marked_as_play_s_follows_play_s_own_answer() {
        use archivefs_core::launch::play_installation::PlayInstallation;
        let ambiguous = PlayInstallation::Ambiguous {
            emulator: "xemu".into(),
            reason: "there is more than one xemu here".into(),
        };
        assert_eq!(
            play_profile(ambiguous),
            (None, Some("there is more than one xemu here".into()))
        );
        let gone = PlayInstallation::Gone {
            emulator: "xemu".into(),
            what: "the xemu you chose to use cannot be started".into(),
        };
        assert_eq!(
            play_profile(gone),
            (
                None,
                Some("the xemu you chose to use cannot be started".into())
            ),
            "the reason is what turns restore off"
        );
        assert_eq!(
            play_profile(PlayInstallation::NotYetShared {
                emulator: "xemu".into()
            }),
            (None, None)
        );
        let text = play_undecided_text("there is more than one xemu here");
        assert!(text.contains("there is more than one xemu here"));
        assert!(text.contains("restores no drive"));
        assert!(text.contains("can still be backed up"));
        assert!(text.contains("Undo still works"));
    }

    /// Each drive names the xemu copy that uses it and whether Play does;
    /// a restore into a drive Play doesn't use stays offered and says so
    /// first. While Play's copy is undecided no copy is called Play's.
    #[test]
    fn each_drive_names_its_copy_and_a_restore_off_play_s_copy_says_so() {
        let drive = |used_by: &[&str], play| xbox_drive::DriveSaves {
            drive: "/d/xbox_hdd.qcow2".into(),
            used_by: used_by.iter().map(|id| (*id).to_owned()).collect(),
            in_use_by_play: play,
            listing: Err("not read".into()),
            busy: false,
        };
        let flatpak = "xemu:/home/p/.var/app/app.xemu.xemu/data/xemu/xemu";
        let native = "xemu:/home/p/.local/share/xemu/xemu";
        assert_eq!(
            drive_copy_line(&drive(&[native], true), false),
            "Used by the xemu with its settings in /home/p/.local/share/xemu/xemu: the copy Play uses."
        );
        let other = drive_copy_line(&drive(&[flatpak], false), false);
        assert_eq!(
            other,
            "Used by the Flatpak xemu. Play doesn't use this copy."
        );
        assert_eq!(
            drive_copy_line(&drive(&[flatpak], false), true),
            "Used by the Flatpak xemu."
        );
        assert_eq!(
            drive_copy_line(&drive(&[], false), true),
            "Used by an xemu."
        );
        assert!(NOT_PLAYS_COPY.starts_with("Play doesn't use this copy"));
        assert!(NOT_PLAYS_COPY.contains("Emulator Setup"));
    }

    /// A drive that was open when read is looked at again ten seconds later
    /// while the page shows, so "open" does not stay after xemu closes; a
    /// page whose drives were all read never reads them again by itself.
    #[test]
    fn a_drive_that_was_open_is_looked_at_again_after_a_while() {
        let drive = |busy| xbox_drive::DriveSaves {
            drive: "/d/xbox_hdd.qcow2".into(),
            used_by: vec!["xemu".into()],
            in_use_by_play: true,
            listing: Err("Another program has this drive open. Close it first.".into()),
            busy,
        };
        let mut state = State {
            drives: Some(vec![drive(true)]),
            read_at: Some(std::time::Instant::now()),
            ..State::default()
        };
        assert!(state.waiting_for_a_drive());
        assert!(!state.look_again_when_closed(), "not at once");
        state.read_at = std::time::Instant::now().checked_sub(BUSY_DRIVE_RECHECK);
        assert!(state.look_again_when_closed());
        state.drives = Some(vec![drive(false)]);
        assert!(!state.waiting_for_a_drive() && !state.look_again_when_closed());
    }

    /// A refused Undo (xemu used since, drive open, already undone) is not
    /// "a problem": it says the Undo was not done and the drive not changed.
    #[test]
    fn a_refused_undo_says_it_was_not_done_not_that_it_ran_into_a_problem() {
        let mut state = State::default();
        let (message, ok) = undo_settled(
            &mut state,
            Err(xbox_drive::DriveUndoError::Refused(
                "The drive has changed since this restore.".into(),
            )),
        );
        assert!(!ok);
        assert_eq!(
            message,
            "Undo was not done, and EmuWiz changed nothing on the drive. The drive has changed since this restore."
        );
        let (message, _) = undo_settled(
            &mut state,
            Err(xbox_drive::DriveUndoError::Failed(
                "The Undo WAS done: x.".into(),
            )),
        );
        assert!(message.starts_with("Undo ran into a problem."), "{message}");
    }

    #[test]
    fn a_game_backup_asks_only_about_large_game_data_and_never_offers_restore() {
        use xbox_drive::{GameSizes, TitleDataSize};
        let sizes = |title_data: Option<TitleDataSize>| GameSizes {
            title_id: "4D530004".into(),
            title_name: Some("Halo".into()),
            saves_bytes: 20_000,
            saves_files: 4,
            title_data,
        };
        let data = |bytes: u64, too_large: Option<String>| TitleDataSize {
            bytes,
            files: 1,
            too_large,
            damaged: None,
        };
        let (text, offer) = game_backup_plan(&sizes(None));
        assert!(text.starts_with("Every save of Halo: 4 file(s)"), "{text}");
        assert_eq!(offer, GameDataOffer::None);
        assert_eq!(
            game_backup_plan(&sizes(Some(data(4096, None)))).1,
            GameDataOffer::Included
        );
        let big = 300 * 1024 * 1024;
        let (text, offer) = game_backup_plan(&sizes(Some(data(big, None))));
        assert_eq!(offer, GameDataOffer::Choose(big));
        assert!(text.contains("300.0 MB"), "the size is shown first: {text}");
        let (text, offer) =
            game_backup_plan(&sizes(Some(data(big, Some("more than 4 GB".into())))));
        assert_eq!(offer, GameDataOffer::TooLarge);
        assert!(text.contains("only the saves are backed up"), "{text}");
        assert!(GAME_BACKUP_NOTE.contains("cannot put it back by itself yet"));
        assert!(!GAME_BACKUP_NOTE.to_lowercase().contains("restore"));
        let damaged = TitleDataSize {
            bytes: 0,
            files: 0,
            too_large: None,
            damaged: Some("a file name in the game's folder".into()),
        };
        let (text, offer) = game_backup_plan(&sizes(Some(damaged)));
        assert_eq!(offer, GameDataOffer::Damaged, "saves only, never blocked");
        assert!(
            text.contains("could not be read (a file name in the game's folder)")
                && text.contains("only the saves are backed up"),
            "{text}"
        );
    }

    fn halo_on(drive: &str) -> GameJob {
        GameJob {
            drive: drive.into(),
            title_id: "4D530004".into(),
            name: "Halo".into(),
        }
    }

    /// Review of #1235 (B1): backing up one game said so on every Xbox
    /// game's page, and its confirmation showed on another game's page. Both
    /// now belong to the game they were made for, on the drive they were
    /// made from, and name both.
    #[test]
    fn a_game_backup_is_only_shown_on_that_games_page() {
        use xbox_drive::{GameBackup, GameBackupManifest, GameSizes, TitleDataChoice};
        let (drive_a, drive_b) = ("/flatpak/xbox_hdd.qcow2", "/kvm/xbox_hdd.qcow2");
        let (halo, other) = ("4D530004", "41560017");
        let mut state = State::default();
        let sizes = GameSizes {
            title_id: halo.into(),
            title_name: Some("Halo".into()),
            saves_bytes: 20_000,
            saves_files: 4,
            title_data: None,
        };
        state.game_job = Some(halo_on(drive_a));
        let (message, ok) = game_measured(&mut state, halo_on(drive_a), Ok(sizes));
        assert!(
            ok && message.contains("Halo") && message.contains(drive_a),
            "{message}"
        );
        assert!(game_confirm_for(&state, Path::new(drive_a), halo).is_some());
        assert!(
            game_confirm_for(&state, Path::new(drive_a), other).is_none(),
            "Halo's confirmation is not on another game's page"
        );
        assert!(
            game_confirm_for(&state, Path::new(drive_b), halo).is_none(),
            "nor with Halo on the other drive"
        );
        let made = GameBackup {
            folder: "/backups/4D530004/1".into(),
            manifest: GameBackupManifest {
                kind: "emuwiz-xbox-game-backup".into(),
                format: 1,
                title_id: halo.into(),
                title_name: Some("Halo".into()),
                drive: drive_a.into(),
                drive_sha256: "0".repeat(64),
                drive_size_bytes: 1,
                created_unix_seconds: 1,
                title_data: TitleDataChoice::NotIncluded,
                items: Vec::new(),
            },
        };
        state.game_confirm = None;
        let (message, ok) = game_backed_up(&mut state, halo_on(drive_a), Ok(made));
        assert!(
            ok && message.starts_with(&format!("Halo's saves on {drive_a} were backed up at ")),
            "{message}"
        );
        assert_eq!(
            game_feedback_for(&state, Path::new(drive_a), "4d530004"),
            Some((true, message.as_str()))
        );
        assert!(
            game_feedback_for(&state, Path::new(drive_a), other).is_none(),
            "another game's page never says its saves are backed up"
        );
        assert!(
            game_feedback_for(&state, Path::new(drive_b), halo).is_none(),
            "Halo on the other drive is not said to be backed up"
        );
        assert!(
            state.feedback.is_none(),
            "not in the feedback every page shows"
        );
        assert!(state.game_job.is_none() && state.game_cancel.is_none());
    }

    /// Every outcome is said in the past tense, naming the game and the
    /// drive; a stopped worker says the drive was only read, never "do not
    /// start xemu".
    #[test]
    fn every_game_backup_outcome_names_the_drive_in_the_past_tense() {
        let drive = "/kvm/xbox_hdd.qcow2";
        let stopped = game_stopped_text(&halo_on(drive), 1, "worker ended");
        assert!(
            stopped.starts_with(&format!(
                "Backing up Halo's saves on {drive} stopped unexpectedly at "
            )) && stopped.contains("The drive was only read, so it was not changed")
                && stopped.contains("no backup was kept")
                && !stopped.contains("do not start xemu"),
            "{stopped}"
        );
        let mut state = State::default();
        let (failed, ok) = game_backed_up(&mut state, halo_on(drive), Err("No room.".into()));
        assert!(!ok);
        assert!(
            failed.starts_with(&format!("Backing up Halo's saves on {drive} failed at "))
                && failed.ends_with("the drive was not changed. No room."),
            "{failed}"
        );
        let (cancelled, ok) = game_backed_up(
            &mut state,
            halo_on(drive),
            Err(xbox_drive::GAME_BACKUP_CANCELLED.into()),
        );
        assert!(!ok);
        assert!(
            cancelled.starts_with(&format!(
                "Backing up Halo's saves on {drive} was cancelled at "
            )) && cancelled.contains("No backup was kept"),
            "{cancelled}"
        );
        assert!(game_feedback_for(&state, Path::new(drive), "4D530004").is_some());
        let (measure_failed, _) = game_measured(&mut state, halo_on(drive), Err("Damaged.".into()));
        assert!(measure_failed.contains("failed at"), "{measure_failed}");
    }

    /// (a) and (c): greyed-out buttons say why, naming the game whose backup
    /// is running, or that a step is still waiting to start.
    #[test]
    fn greyed_out_game_buttons_say_why() {
        let mut state = State::default();
        assert_eq!(game_busy_reason(&state, false), None);
        state.job = Some(7);
        state.game_job = Some(halo_on("/kvm/xbox_hdd.qcow2"));
        let reason = game_busy_reason(&state, false).unwrap();
        assert!(
            reason.starts_with("A backup of Halo's saves on /kvm/xbox_hdd.qcow2 is running."),
            "{reason}"
        );
        assert!(
            game_busy_reason(&state, true)
                .unwrap()
                .contains("waiting to start")
        );
        state.game_job = None;
        assert!(
            game_busy_reason(&state, false)
                .unwrap()
                .starts_with("Another Xbox step is running.")
        );
    }

    /// A4 (review of #1378): Preview, Undo, Export, Measure and Back up of a
    /// drive that does not answer are refused at once with a plain
    /// sentence, before anything on the drive (or EmuWiz's backup folders)
    /// is read; nothing waits on it.
    #[test]
    fn every_xbox_step_on_a_silent_drive_is_refused_at_once() {
        use archivefs_core::save_snapshots::{
            EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance,
            SaveQuiescenceRequirement, SaveSnapshotRequest, SaveTargetBinding, create_snapshot,
        };
        let dir = tempfile::tempdir().unwrap();
        let silent = dir.path().join("drive-place");
        std::fs::create_dir(&silent).unwrap();
        let drive = silent.join("xbox_hdd.qcow2");
        std::fs::write(&drive, b"drive").unwrap();
        let snapshot = create_snapshot(&SaveSnapshotRequest {
            location: SaveLocation {
                path: drive.clone(),
                emulator: Some("xemu".into()),
                profile: None,
                artifact_type: SaveArtifactType::PsMemoryCard,
                provenance: SaveProvenance::ConfiguredPath,
            },
            game_identity: None,
            platform: None,
            storage_root: dir.path().join("snapshots"),
            available_space_bytes: None,
            snapshot_id: Some("before".into()),
            now_unix_seconds: Some(1),
            emulator_use: EmulatorUseStatus::NotDetected,
        })
        .unwrap();
        let receipt = SaveRestoreReceipt {
            transaction_id: "t".into(),
            snapshot_id: snapshot.manifest.snapshot_id.clone(),
            snapshot_sha256: String::new(),
            target_binding: SaveTargetBinding::from_snapshot(&snapshot),
            pre_restore_target_sha256: None,
            backup_snapshot_id: None,
            backup_snapshot_path: None,
            post_restore_expected_sha256: String::new(),
            post_restore_actual_sha256: String::new(),
            quiescence: SaveQuiescenceRequirement::ConfirmedClosed,
            applied_unix_seconds: 1,
            target_was_missing: false,
            rollback_eligible: true,
            receipt_path: dir.path().join("receipt.json"),
            post_restore_identity: None,
        };
        let game = GameJob {
            drive: drive.clone(),
            title_id: "4d530004".into(),
            name: "Game".into(),
        };
        archivefs_core::bounded_paths::pretend_not_answering_for_tests(&silent);
        let refused = |why: &str| {
            assert!(
                why.contains("is not answering, so nothing was changed"),
                "{why}"
            );
        };
        match run(Job::Preview {
            snapshot: Box::new(snapshot),
            drive: drive.clone(),
            eeprom: None,
        }) {
            Outcome::Previewed(Err(why)) => refused(&why),
            _ => panic!("preview was not refused"),
        }
        match run(Job::Undo(Box::new(receipt))) {
            Outcome::Undone(Err(xbox_drive::DriveUndoError::Refused(why))) => refused(&why),
            _ => panic!("undo was not refused"),
        }
        match run(Job::Export {
            drive: drive.clone(),
            title_id: "4d530004".into(),
            save_id: "S".into(),
            destination: dir.path().join("export"),
        }) {
            Outcome::Exported(Err(why)) => refused(&why),
            _ => panic!("export was not refused"),
        }
        match run(Job::MeasureGame(game.clone())) {
            Outcome::Measured(_, Err(why)) => refused(&why),
            _ => panic!("measuring was not refused"),
        }
        match run(Job::BackupGame {
            game,
            include_title_data: false,
            cancel: std::sync::Arc::default(),
        }) {
            Outcome::GameBackedUp(_, Err(why)) => refused(&why),
            _ => panic!("game backup was not refused"),
        }
        // Nothing was written beside the drive.
        let mut left: Vec<_> = std::fs::read_dir(&silent)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, [std::ffi::OsString::from("xbox_hdd.qcow2")]);
        assert!(!dir.path().join("export").exists());
    }
}
