//! The kept-disk panel: one small panel, shared by every launcher that plays
//! a disk game from a working disk EmuWiz keeps for it (Atari800, Caprice32,
//! Amiberry floppies), and its two widgets (the Reset confirmation and the
//! "Earlier saved disks" list) shared with the DOS page.
//!
//! Owner instructions, 2026-12-05: a game must be able to save without its
//! original ever being changed (8, 10); a replaced original is the player's
//! choice (ruling on linked media); Reset asks first and keeps what it moves
//! aside, and that can be brought back (11, 13). Nothing here deletes.
//!
//! The kept disk is the game's kept copy in EmuWiz's kept copies
//! (`game_working_copy`), the one RetroArch plays too; what Reset moves aside
//! goes beside them (`game_working_earlier`). Reset, "Start again" and "Use
//! this one again" are refused while the game's emulator runs or cannot be
//! told to be closed: the check a backup or restore makes.
//!
//! Everything that touches a disk runs on a worker thread: telling a replaced
//! original from a touched one reads the original, which may be on slow or
//! remote storage.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::launch::dosbox_folder_copy::size_words;
use archivefs_core::launch::dosbox_overlay::{self, Counted};
use archivefs_core::launch::game_working_copy::{
    self as kept, RowKeptStatus, keep_saved_for_row, kept_status_for_row, play_folder_for_row,
};
use archivefs_core::launch::game_working_earlier::{self as earlier, Earlier, Reason};
use archivefs_core::save_snapshots::tree_restore::safety::QuiescenceProvider;
use eframe::egui;

use super::StandaloneLaunchState;

pub(crate) const KEPT_SENTENCE: &str =
    "Your saved disk for this game is kept by EmuWiz. The original is never changed.";
pub(crate) const KEEP_LABEL: &str = "Keep my saved disk";
pub(crate) const START_AGAIN_LABEL: &str = "Start again from the original";
pub(crate) const RESET_LABEL: &str = "Reset this game's changes";
pub(crate) const CHANGED_SENTENCE: &str = "The original disk is no longer the one your saved disk was made from, so the game was not started. Nothing was changed. Choose which to play:";
pub(crate) const RESET_BODY: &str = "The game will start again from the original. Your current saved disk is kept, not deleted: you can bring it back from Reset history.";
pub(crate) const EARLIER_TITLE: &str = "Earlier saved disks (Reset history)";
pub(crate) const USE_AGAIN_LABEL: &str = "Use this one again";

/// One line of the "Earlier saved disks" list, for a disk or for a DOS
/// game's changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EarlierRow {
    /// What "Use this one again" and the "Keep" tick are given.
    pub(crate) path: PathBuf,
    pub(crate) unix_seconds: u64,
    /// Why it was set aside, in words.
    pub(crate) why: &'static str,
    pub(crate) kept_by_player: bool,
    /// How much space it uses, when that was counted.
    pub(crate) bytes: Option<Counted>,
    /// Why it cannot be removed, when it cannot.
    pub(crate) locked: Option<&'static str>,
}

pub(crate) const LOCKED_BY_KEEP: &str = "You marked this one to keep. Untick Keep to remove it.";
pub(crate) const LOCKED_BY_UNDO: &str =
    "This one may still be needed to undo a restore, so it cannot be removed.";
pub(crate) const LOCKED_BY_UNREADABLE: &str = "A restore record for this game cannot be read, so \
     EmuWiz cannot tell whether an Undo still needs this one. It cannot be removed.";
pub(crate) const REMOVE_EARLIER_LABEL: &str = "Remove earlier saved disk";
pub(crate) const REMOVE_UNFINISHED_LABEL: &str = "Remove unfinished copy";

/// The title and body of "Remove earlier saved disk".
pub(crate) fn remove_earlier_question(
    game: &str,
    row: &EarlierRow,
    only_one: bool,
) -> (String, String) {
    let size = row
        .bytes
        .map(|counted| format!(" ({})", counted.words()))
        .unwrap_or_default();
    (
        format!("Remove this earlier saved disk of {game}?"),
        format!(
            "The earlier saved disk from {}{size} and the progress on it will be removed \
             permanently. This cannot be undone. The original game and your current saved disk \
             are not affected.{}",
            when(row.unix_seconds),
            if only_one {
                " It is the only earlier saved disk for this game."
            } else {
                ""
            }
        ),
    )
}

/// The title and body of "Remove unfinished copy".
pub(crate) fn remove_unfinished_question(game: &str, counted: Counted) -> (String, String) {
    (
        format!("Remove the unfinished copy of {game}?"),
        format!(
            // "Holds no progress" is a fact of the code, not a guess: an
            // unfinished copy is only ever written by the copy itself, a
            // game is only ever started from the folder named `copy`, and a
            // copy gets that name by one rename after its last file.
            "An unfinished copy of this game ({}) was left behind when a copy did not finish. \
             It holds no progress and is never played. Removing it cannot be undone. The \
             original game and your current saved disk are not affected.",
            counted.words()
        ),
    )
}

/// A removal's confirmation. `Some(true)`: the player pressed the button
/// named `verb`; `Some(false)`: Cancel (which has the focus); `None`: open.
pub(crate) fn confirm_removal(
    ctx: &egui::Context,
    question: &(String, String),
    verb: &str,
) -> Option<bool> {
    let mut answer = None;
    egui::Window::new(&question.0)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.label(&question.1);
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel");
                if !ui.memory(|memory| memory.focused().is_some()) {
                    cancel.request_focus();
                }
                if cancel.clicked() {
                    answer = Some(false);
                }
                if ui.button(verb).clicked() {
                    answer = Some(true);
                }
            });
        });
    answer
}

pub(crate) const FINISH_REMOVAL_LABEL: &str = "Finish removing";

pub(crate) fn finish_removal_question(game: &str, left: &Path, bytes: u64) -> (String, String) {
    (
        format!("Finish removing what is left for {game}?"),
        format!(
            "You asked EmuWiz to remove this before, and it did not finish. What is left{} \
             is in {}. It may be incomplete, and removing it cannot be undone. The original \
             game, your current saved disk and the other earlier ones are not affected.",
            dosbox_overlay::least_left(bytes)
                .map_or_else(String::new, |least| format!(" ({least})")),
            left.display()
        ),
    )
}

/// The removals that did not end; the one the player wants to finish.
pub(crate) fn show_removals(
    ui: &mut egui::Ui,
    removals: &[(PathBuf, u64)],
    enabled: bool,
) -> Option<PathBuf> {
    let mut asked = None;
    for (left, bytes) in removals {
        ui.horizontal(|ui| {
            ui.label(format!(
                "A removal you confirmed for this game did not finish. What is left still uses {}.",
                dosbox_overlay::least_left(*bytes).unwrap_or_else(|| "some space".into())
            ));
            if ui
                .add_enabled(enabled, egui::Button::new("Finish removing…"))
                .on_hover_text(left.display().to_string())
                .clicked()
            {
                asked = Some(left.clone());
            }
        });
    }
    asked
}

/// What is said when something asked for was not done, or not completely.
pub(crate) fn not_done(reason: &str) -> String {
    let reason = reason.trim_end_matches('.');
    if reason.contains(dosbox_overlay::PARTLY_REMOVED) {
        return format!(
            "The removal did not finish: {reason}. You can finish it on this game's page."
        );
    }
    format!("That could not be done: {reason}. Nothing was deleted.")
}

const BY_RESET: &str = "set aside by Reset";
const BY_START_AGAIN: &str = "set aside when you started again from a new original";
const BY_EARLIER: &str = "set aside when an earlier one was brought back";

impl From<&Earlier> for EarlierRow {
    fn from(earlier: &Earlier) -> Self {
        Self {
            path: earlier.entry.clone(),
            unix_seconds: earlier.record.moved_unix_seconds,
            why: match earlier.record.reason {
                Reason::Reset => BY_RESET,
                Reason::StartAgain => BY_START_AGAIN,
                Reason::ReplacedByEarlier => BY_EARLIER,
            },
            kept_by_player: earlier.record.kept_by_player,
            bytes: Some(Counted::exact(earlier.record.total_bytes)),
            locked: if earlier.record.kept_by_player {
                Some(LOCKED_BY_KEEP)
            } else {
                match earlier.undo_hold {
                    Some(earlier::UndoHold::Live) => Some(LOCKED_BY_UNDO),
                    Some(earlier::UndoHold::Unreadable(_)) => Some(LOCKED_BY_UNREADABLE),
                    None => None,
                }
            },
        }
    }
}

impl From<&dosbox_overlay::SetAside> for EarlierRow {
    fn from(aside: &dosbox_overlay::SetAside) -> Self {
        Self {
            path: aside.path.clone(),
            unix_seconds: aside.unix_seconds,
            why: match aside.reason {
                dosbox_overlay::SetAsideReason::Reset => BY_RESET,
                dosbox_overlay::SetAsideReason::StartAgain => BY_START_AGAIN,
                dosbox_overlay::SetAsideReason::ReplacedByEarlier => BY_EARLIER,
            },
            kept_by_player: aside.kept_by_player,
            bytes: None,
            locked: aside.kept_by_player.then_some(LOCKED_BY_KEEP),
        }
    }
}

/// What the panel shows about one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shown {
    pub(crate) status: RowKeptStatus,
    pub(crate) earlier: Vec<Earlier>,
    /// The file the row links to, when it is a link.
    pub(crate) linked_to: Option<PathBuf>,
    /// Other library games that play the same saved disk.
    pub(crate) shared_with: Vec<PathBuf>,
    /// What is left of removals that did not end, with sizes.
    pub(crate) removals: Vec<(PathBuf, u64)>,
}

impl Shown {
    pub(super) fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            status: RowKeptStatus::Unavailable(reason.into()),
            earlier: Vec::new(),
            linked_to: None,
            shared_with: Vec::new(),
            removals: Vec::new(),
        }
    }
}

/// "A", "A, B", or three names and "and N more".
fn names_of(others: &[PathBuf]) -> String {
    let mut names: Vec<String> = others.iter().take(3).map(|path| game_name(path)).collect();
    if others.len() > 3 {
        names.push(format!("and {} more", others.len() - 3));
    }
    names.join(", ")
}

/// What the page says when other library games play the same saved disk.
pub(crate) fn shared_sentence(others: &[PathBuf]) -> Option<String> {
    (!others.is_empty()).then(|| {
        format!(
            "This saved disk is shared with: {}. These library games are the same file, so \
             they have one saved disk. Progress made in one appears in the others. Reset here \
             resets it for all of them.",
            names_of(others)
        )
    })
}

/// The extra line of the Reset confirmation for a shared saved disk.
pub(crate) fn shared_reset_line(others: &[PathBuf]) -> Option<String> {
    (!others.is_empty())
        .then(|| format!("This also resets the saved disk for {}.", names_of(others)))
}

/// What the player asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Keep,
    StartAgain,
    Reset,
    UseAgain(PathBuf),
    Tick(PathBuf, bool),
    /// The player's confirmed, permanent removal of one earlier saved disk.
    Remove(PathBuf),
    /// The rest of such a removal that did not end; confirmed again.
    FinishRemoval(PathBuf),
}

/// A choice made in the "Earlier saved disks" list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EarlierChoice {
    UseAgain(PathBuf),
    Tick(PathBuf, bool),
    /// Asked for; the caller confirms before anything is removed.
    Remove(PathBuf),
}

/// Where the kept disks are and how "is the emulator running" is answered.
pub(crate) struct Disks<'a> {
    /// The kept-copies root (`<data>/game-working`).
    pub(crate) root: &'a Path,
    pub(crate) observer: &'a dyn QuiescenceProvider,
    /// EmuWiz's Rename History, to find a renamed game's kept disk again.
    pub(crate) history: &'a dyn Fn(&Path) -> Result<Vec<PathBuf>, String>,
}

const MOVED_ASIDE: &str = "Your saved disk was moved aside, not deleted: it is in Earlier saved \
                           disks. The game starts from the original next time.";

/// The file the library row leads to: itself, or where its link leads by the
/// shared link gate.
fn real_file(row: &Path) -> Result<PathBuf, String> {
    match archivefs_core::launch::linked_content::linked_real_file(row) {
        Some(real) => real,
        None => Ok(row.to_path_buf()),
    }
}

fn act(disks: &Disks<'_>, row: &Path, real: &Path, action: &Action) -> Result<String, String> {
    let current = || match kept_status_for_row(disks.root, row, real, disks.history) {
        RowKeptStatus::Kept { folder, .. } | RowKeptStatus::OriginalChanged { folder, .. } => {
            Ok(folder)
        }
        RowKeptStatus::NoCopyYet => Err("this game has no saved disk yet".to_owned()),
        RowKeptStatus::Unavailable(reason) => Err(reason),
    };
    match action {
        Action::Keep => keep_saved_for_row(disks.root, row, real, disks.history),
        Action::StartAgain => {
            earlier::reset(disks.root, &current()?, Reason::StartAgain, disks.observer)
                .map(|_| MOVED_ASIDE.to_owned())
        }
        Action::Reset => earlier::reset(disks.root, &current()?, Reason::Reset, disks.observer)
            .map(|_| MOVED_ASIDE.to_owned()),
        Action::UseAgain(entry) => {
            let used = earlier::use_again(disks.root, entry, disks.observer)?;
            play_folder_for_row(disks.root, &used.folder, row, real, disks.history)?;
            Ok(match used.replaced {
                Some(_) => "That saved disk is in use again. The one it replaced was moved \
                            aside, not deleted: it is in Earlier saved disks."
                    .to_owned(),
                None => "That saved disk is in use again.".to_owned(),
            })
        }
        Action::Remove(entry) => earlier::remove_earlier(disks.root, entry, disks.observer)
            .map(|removed| format!("Removed. {} was freed.", size_words(removed.bytes))),
        Action::FinishRemoval(left) => earlier::finish_removal(disks.root, left)
            .map(|removed| format!("Removed. {} was freed.", size_words(removed.bytes))),
        Action::Tick(entry, keep) => earlier::set_kept_by_player(entry, *keep).map(|()| {
            if *keep {
                "Marked to keep.".to_owned()
            } else {
                "No longer marked to keep.".to_owned()
            }
        }),
    }
}

/// Does what was asked (if anything), then reads what is there now. The
/// sentence says what happened. Nothing is deleted by any action.
pub(crate) fn perform(
    disks: &Disks<'_>,
    row: &Path,
    action: Option<&Action>,
) -> (Option<String>, Shown) {
    let real = match real_file(row) {
        Ok(real) => real,
        Err(reason) => {
            return (
                None,
                Shown {
                    earlier: earlier::earlier_of_row(disks.root, row),
                    ..Shown::unavailable(reason)
                },
            );
        }
    };
    let note = action
        .map(|action| act(disks, row, &real, action).unwrap_or_else(|reason| not_done(&reason)));
    // A refresh holds the original's digest for the unchanged file; after
    // an action the original is read again.
    let status = if action.is_some() {
        kept_status_for_row(disks.root, row, &real, disks.history)
    } else {
        kept::kept_status_for_row_held(disks.root, row, &real, disks.history)
    };
    let folder = match &status {
        RowKeptStatus::Kept { folder, .. } | RowKeptStatus::OriginalChanged { folder, .. } => {
            Some(folder.as_path())
        }
        _ => None,
    };
    // A shared saved disk's earlier ones are listed for every game that
    // plays it, whichever game moved them aside.
    let mut earlier = earlier::earlier_of_row(disks.root, row);
    let key = folder.and_then(|f| f.file_name()).and_then(|n| n.to_str());
    let removals = earlier::unfinished_removals(disks.root, row, key);
    if let Some(key) = key {
        for other in earlier::earlier(disks.root, key) {
            if !earlier.iter().any(|known| known.entry == other.entry) {
                earlier.push(other);
            }
        }
        earlier.sort_by(|a, b| {
            b.record
                .moved_unix_seconds
                .cmp(&a.record.moved_unix_seconds)
        });
    }
    let shown = Shown {
        shared_with: folder
            .map(|folder| kept::shared_with_rows(folder, row, &real))
            .unwrap_or_default(),
        linked_to: (real.as_path() != row).then(|| real.clone()),
        status,
        earlier,
        removals,
    };
    (note, shown)
}

/// What a worker found: what an action did (if one was asked for), and what
/// there is now.
type Found = (Option<String>, Shown);

/// [`perform`] on EmuWiz's own kept copies.
fn perform_here(row: &Path, action: Option<&Action>) -> Found {
    match kept::root() {
        Ok(root) => perform(
            &Disks {
                root: &root,
                observer: &archivefs_core::save_snapshots::history::default_closure_observer(),
                history: &kept::names_in_history,
            },
            row,
            action,
        ),
        Err(reason) => (
            action.map(|_| not_done(&reason)),
            Shown::unavailable(reason),
        ),
    }
}

/// Runs `work` on a worker and wakes the window when it has ended. When no
/// thread can be started the sender goes with the work, and the receiver
/// says so.
fn on_worker(
    ctx: &egui::Context,
    work: impl FnOnce() -> Found + Send + 'static,
) -> Receiver<Found> {
    let (sender, receiver) = mpsc::channel();
    let ctx = ctx.clone();
    let _ = std::thread::Builder::new()
        .name("kept-disk".into())
        .spawn(move || {
            let _ = sender.send(work());
            ctx.request_repaint();
        });
    receiver
}

impl Action {
    fn working_words(&self) -> &'static str {
        match self {
            Self::Keep | Self::Tick(..) => "Noting your choice…",
            Self::StartAgain | Self::Reset => "Moving the saved disk aside…",
            Self::UseAgain(_) => "Bringing that saved disk back…",
            Self::Remove(_) | Self::FinishRemoval(_) => "Removing…",
        }
    }
}

/// One action being carried out.
struct Acting {
    /// The library row of the game it is for.
    row: PathBuf,
    words: &'static str,
    done: Receiver<Found>,
}

/// Beside the choices while RetroArch may use the disk.
pub(crate) const RETROARCH_HOLDS: &str = "RetroArch is starting or running. Your saved disk can \
     be changed here again when it is closed.";
/// Beside the emulator while an action holds Play.
pub(crate) const PLAY_WAITS: &str =
    "Play is offered again when EmuWiz has finished with the saved disk.";
/// When Play was pressed elsewhere meanwhile.
pub(crate) const PLAY_REFUSED: &str = "Nothing was started: EmuWiz is still working on a saved \
     disk (a Reset, a saved disk brought back or a removal). Press Play again when that is done.";

/// The kept-disk part of the shared standalone launch state.
#[derive(Default)]
pub(crate) struct Panel {
    row: Option<PathBuf>,
    /// The look at the game on screen.
    job: Option<Receiver<Found>>,
    shown: Option<Shown>,
    note: Option<String>,
    confirm_reset: bool,
    /// The earlier saved disk whose removal is being confirmed.
    confirm_remove: Option<PathBuf>,
    /// The unfinished removal whose completion is being confirmed.
    confirm_finish: Option<PathBuf>,
    /// The game on screen is to be looked at: it is new here, an action has
    /// ended, or its storage was not yet known to answer.
    look: bool,
    /// The action being carried out. It goes on when another game is shown,
    /// and no game is looked at meanwhile: a disk that is being moved or
    /// removed would be reported as missing or unfinished, also for another
    /// game that shares it.
    acting: Option<Acting>,
    /// What an action did, by the game it was for, until that game is shown.
    outcomes: std::collections::BTreeMap<PathBuf, String>,
}

impl Panel {
    /// Looks at the game on screen.
    fn run(&mut self, ctx: &egui::Context) {
        let Some(row) = self.row.clone() else { return };
        // Counted against the shared reader budget: no worker is started
        // while the game's storage is not answering or already has as many
        // readers as it may (review F3 of #776).
        match crate::storage_gate::permit_for(&row, 0) {
            Ok(permit) => {
                self.look = false;
                self.job = Some(on_worker(ctx, move || {
                    let _permit = permit;
                    perform_here(&row, None)
                }));
            }
            // Asked again on the next frame (the window is woken when the
            // storage has answered).
            Err(archivefs_core::source_availability::Refused::Checking) => self.look = true,
            Err(refused) => {
                self.look = false;
                self.shown = Some(Shown::unavailable(refused.sentence()));
            }
        }
    }

    /// Carries `action` out for the game on screen.
    fn act(&mut self, ctx: &egui::Context, action: Action) {
        let Some(row) = self.row.clone() else { return };
        match crate::storage_gate::permit_for(&row, 0) {
            Ok(permit) => self.begin(ctx, row.clone(), action.working_words(), move || {
                let _permit = permit;
                perform_here(&row, Some(&action))
            }),
            Err(refused) => self.note = Some(not_done(refused.sentence())),
        }
    }

    pub(super) fn begin(
        &mut self,
        ctx: &egui::Context,
        row: PathBuf,
        words: &'static str,
        work: impl FnOnce() -> Found + Send + 'static,
    ) {
        self.note = None;
        self.acting = Some(Acting {
            row,
            words,
            done: on_worker(ctx, work),
        });
    }

    /// Whether an action is still being carried out, for whichever game. Two
    /// library games can have one saved disk, so no game that plays a kept
    /// disk starts meanwhile.
    pub(super) fn is_acting(&mut self) -> bool {
        self.settle();
        self.acting.is_some()
    }

    /// Takes in an action that has ended.
    fn settle(&mut self) {
        let Some(acting) = &self.acting else { return };
        let (note, shown) = match acting.done.try_recv() {
            Ok((note, shown)) => (note, Some(shown)),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => (
                Some(
                    "That stopped unexpectedly. What is kept now is shown after the check.".into(),
                ),
                None,
            ),
        };
        let Some(acting) = self.acting.take() else {
            return;
        };
        let on_screen = self.row.as_ref() == Some(&acting.row);
        if let Some(note) = note {
            self.outcomes.insert(acting.row, note);
        }
        self.shown = shown.filter(|_| on_screen);
        // Another game on screen may share the disk that was changed.
        self.look = self.shown.is_none();
    }

    fn poll(&mut self) {
        let Some(job) = &self.job else { return };
        match job.try_recv() {
            Ok((_, shown)) => {
                self.shown = Some(shown);
                self.job = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.job = None;
                self.shown = Some(Shown::unavailable("the check stopped unexpectedly"));
            }
        }
    }
}

/// "2026-12-05 14:03 UTC" for a moved-aside copy.
pub(crate) fn when(unix_seconds: u64) -> String {
    i64::try_from(unix_seconds)
        .ok()
        .and_then(|seconds| time::OffsetDateTime::from_unix_timestamp(seconds).ok())
        .map_or_else(
            || "unknown date".to_owned(),
            |at| {
                format!(
                    "{:04}-{:02}-{:02} {:02}:{:02} UTC",
                    at.year(),
                    u8::from(at.month()),
                    at.day(),
                    at.hour(),
                    at.minute()
                )
            },
        )
}

/// The confirmation every Reset shows first. `Some(true)`: the player
/// pressed Reset; `Some(false)`: Cancel; `None`: still open.
pub(crate) fn confirm_reset(ctx: &egui::Context, game: &str, also: Option<&str>) -> Option<bool> {
    let mut answer = None;
    egui::Window::new(format!("Reset {game}'s changes?"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.label(RESET_BODY);
            if let Some(also) = also {
                ui.label(also);
            }
            ui.horizontal(|ui| {
                if ui.button("Reset").clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
    answer
}

/// The "Earlier saved disks" list. Shows nothing when there are none.
pub(crate) fn show_earlier(
    ui: &mut egui::Ui,
    earlier: &[EarlierRow],
    enabled: bool,
) -> Option<EarlierChoice> {
    if earlier.is_empty() {
        return None;
    }
    let mut choice = None;
    ui.add_space(4.0);
    ui.label(EARLIER_TITLE);
    let known: Vec<Counted> = earlier.iter().filter_map(|kept| kept.bytes).collect();
    if known.len() == earlier.len() {
        let all = Counted {
            bytes: known.iter().map(|counted| counted.bytes).sum(),
            whole: known.iter().all(|counted| counted.whole),
        };
        ui.small(if all.is_known() {
            format!(
                "They use {} in all. EmuWiz removes none of them by itself.",
                all.words()
            )
        } else {
            "EmuWiz removes none of them by itself.".to_owned()
        });
    }
    for kept in earlier {
        ui.horizontal(|ui| {
            ui.label(match kept.bytes {
                Some(counted) => format!(
                    "{}, {}, {}",
                    when(kept.unix_seconds),
                    kept.why,
                    counted.words()
                ),
                None => format!("{}, {}", when(kept.unix_seconds), kept.why),
            });
            let mut tick = kept.kept_by_player;
            if ui
                .add_enabled(enabled, egui::Checkbox::new(&mut tick, "Keep"))
                .on_hover_text("Marks this one as yours to keep. EmuWiz deletes none of them either way.")
                .changed()
            {
                choice = Some(EarlierChoice::Tick(kept.path.clone(), tick));
            }
            if ui
                .add_enabled(enabled, egui::Button::new(USE_AGAIN_LABEL))
                .on_hover_text("Your current saved disk is moved aside (not deleted) and this one takes its place.")
                .clicked()
            {
                choice = Some(EarlierChoice::UseAgain(kept.path.clone()));
            }
            if ui
                .add_enabled(
                    enabled && kept.locked.is_none(),
                    egui::Button::new("Remove…"),
                )
                .on_hover_text("You will be asked to confirm. Removing frees the space and cannot be undone.")
                .on_disabled_hover_text(kept.locked.unwrap_or("Not while the game is running."))
                .clicked()
            {
                choice = Some(EarlierChoice::Remove(kept.path.clone()));
            }
        });
    }
    choice
}

/// The game's name for the confirmation's title.
pub(crate) fn game_name(row: &Path) -> String {
    row.file_stem().map_or_else(
        || "this game".to_owned(),
        |stem| stem.to_string_lossy().into_owned(),
    )
}

/// The panel for the disk game at `row`. `manual_save` is the emulator's own
/// extra step when it has one (Caprice32), shown so it cannot be missed.
pub(crate) fn show(
    ui: &mut egui::Ui,
    state: &mut StandaloneLaunchState,
    row: &Path,
    manual_save: Option<&str>,
) {
    let retroarch = state.retroarch_busy;
    let active = state.is_active() || retroarch;
    let panel = &mut state.kept_disk;
    if panel.row.as_deref() != Some(row) {
        // An action for the game that was on screen goes on, and what it
        // did is kept for that game.
        *panel = Panel {
            row: Some(row.to_path_buf()),
            look: true,
            acting: panel.acting.take(),
            outcomes: std::mem::take(&mut panel.outcomes),
            ..Panel::default()
        };
    }
    panel.settle();
    ui.add_space(4.0);
    ui.label(KEPT_SENTENCE);
    if let Some(sentence) = manual_save {
        ui.label(egui::RichText::new(sentence).strong());
    }
    if let Some(acting) = &panel.acting {
        ui.horizontal(|ui| {
            ui.spinner();
            if acting.row == row {
                ui.label(acting.words);
            } else {
                ui.label(format!(
                    "EmuWiz is still working on the saved disk of {}. This game's saved disk is \
                     checked after that.",
                    game_name(&acting.row)
                ));
            }
        });
        return;
    }
    if panel.look {
        panel.run(ui.ctx());
    }
    panel.poll();
    if let Some(outcome) = panel.outcomes.remove(row) {
        panel.note = Some(outcome);
    }
    let idle = !active && panel.job.is_none();
    if retroarch {
        ui.small(RETROARCH_HOLDS);
    }
    let status = panel.shown.as_ref().map(|shown| shown.status.clone());
    let earlier: Vec<EarlierRow> = panel
        .shown
        .as_ref()
        .map(|shown| shown.earlier.iter().map(EarlierRow::from).collect())
        .unwrap_or_default();
    if let Some(shown) = &panel.shown {
        if let Some(real) = &shown.linked_to {
            ui.small(format!(
                "This game is a link to {}. Its saved disk belongs to that file. The original \
                 file is never changed.",
                real.display()
            ));
        }
        if let Some(shared) = shared_sentence(&shown.shared_with) {
            ui.label(shared);
        }
    }
    let mut action = None;
    match status {
        None => {
            ui.small("Checking this game's saved disk…");
        }
        Some(RowKeptStatus::NoCopyYet) => {
            ui.small("No saved disk yet: one is made from the original the first time you play.");
        }
        Some(RowKeptStatus::Kept { disk, .. }) => {
            ui.small(format!("Saved disk: {}", disk.display()));
            if ui
                .add_enabled(idle, egui::Button::new(RESET_LABEL))
                .on_hover_text("Asks first. Your saved disk is moved aside, never deleted.")
                .clicked()
            {
                panel.confirm_reset = true;
            }
        }
        Some(RowKeptStatus::OriginalChanged { disk, .. }) => {
            ui.label(egui::RichText::new(CHANGED_SENTENCE).strong());
            ui.small(format!("Saved disk: {}", disk.display()));
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(idle, egui::Button::new(KEEP_LABEL))
                    .on_hover_text("Keeps playing your saved disk. The new original is left as it is.")
                    .clicked()
                {
                    action = Some(Action::Keep);
                }
                if ui
                    .add_enabled(idle, egui::Button::new(START_AGAIN_LABEL))
                    .on_hover_text("Your saved disk is moved aside (not deleted; see Earlier saved disks) and a new one is made from the new original.")
                    .clicked()
                {
                    action = Some(Action::StartAgain);
                }
            });
        }
        Some(RowKeptStatus::Unavailable(reason)) => {
            ui.small(format!(
                "This game's saved disk cannot be checked: {}.",
                reason.trim_end_matches('.')
            ));
            if ui
                .add_enabled(idle, egui::Button::new("Check again"))
                .clicked()
            {
                crate::storage_gate::watch().forget(row);
                panel.run(ui.ctx());
            }
        }
    }
    if panel.confirm_reset {
        let also = panel
            .shown
            .as_ref()
            .and_then(|shown| shared_reset_line(&shown.shared_with));
        match confirm_reset(ui.ctx(), &game_name(row), also.as_deref()) {
            Some(true) => {
                panel.confirm_reset = false;
                action = Some(Action::Reset);
            }
            Some(false) => panel.confirm_reset = false,
            None => {}
        }
    }
    match show_earlier(ui, &earlier, idle) {
        Some(EarlierChoice::UseAgain(path)) => action = Some(Action::UseAgain(path)),
        Some(EarlierChoice::Tick(path, kept)) => action = Some(Action::Tick(path, kept)),
        Some(EarlierChoice::Remove(path)) => panel.confirm_remove = Some(path),
        None => {}
    }
    if let Some(entry) = panel.confirm_remove.clone() {
        match earlier.iter().find(|kept| kept.path == entry) {
            None => panel.confirm_remove = None,
            Some(kept) => {
                let question = remove_earlier_question(&game_name(row), kept, earlier.len() == 1);
                match confirm_removal(ui.ctx(), &question, REMOVE_EARLIER_LABEL) {
                    Some(true) => {
                        panel.confirm_remove = None;
                        action = Some(Action::Remove(entry));
                    }
                    Some(false) => panel.confirm_remove = None,
                    None => {}
                }
            }
        }
    }
    let removals = panel
        .shown
        .as_ref()
        .map(|shown| shown.removals.clone())
        .unwrap_or_default();
    if let Some(left) = show_removals(ui, &removals, idle) {
        panel.confirm_finish = Some(left);
    }
    if let Some(left) = panel.confirm_finish.clone() {
        match removals.iter().find(|(found, _)| *found == left) {
            None => panel.confirm_finish = None,
            Some((_, bytes)) => {
                let question = finish_removal_question(&game_name(row), &left, *bytes);
                match confirm_removal(ui.ctx(), &question, FINISH_REMOVAL_LABEL) {
                    Some(true) => {
                        panel.confirm_finish = None;
                        action = Some(Action::FinishRemoval(left));
                    }
                    Some(false) => panel.confirm_finish = None,
                    None => {}
                }
            }
        }
    }
    if let Some(note) = &panel.note {
        ui.label(note);
    }
    if let Some(action) = action
        && idle
    {
        panel.act(ui.ctx(), action);
    }
}

#[cfg(test)]
#[path = "kept_disk_tests.rs"]
mod tests;
