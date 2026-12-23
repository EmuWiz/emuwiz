//! Reset, Use again, Keep and Remove for what a linked DOS game has saved.
//!
//! Each runs on a worker, as for the kept disks of the other systems: before
//! anything is moved EmuWiz looks at the saved files and at the running
//! programs, and removing a large copy takes time. While one runs, the page
//! offers neither Play nor a new check of that game, so nothing is started
//! on files that are being moved. Everything touched here is in EmuWiz's own
//! folder; the original game folder is not read.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::save_snapshots::tree_restore::safety::QuiescenceProvider;
use eframe::egui;

use super::{LinkedReady, freed, reset_linked_changes};

/// What the player asked for (and confirmed, where a question comes first).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum KeptAction {
    Reset,
    UseAgain(PathBuf),
    Tick(PathBuf, bool),
    RemoveEarlier(PathBuf),
    RemoveUnfinished(PathBuf),
    FinishRemoval(PathBuf),
}

impl KeptAction {
    fn working_words(&self) -> &'static str {
        match self {
            Self::Reset => "Moving this game's changes aside…",
            Self::UseAgain(_) => "Bringing those changes back…",
            Self::Tick(..) => "Noting your choice…",
            Self::RemoveEarlier(_) | Self::RemoveUnfinished(_) | Self::FinishRemoval(_) => {
                "Removing…"
            }
        }
    }
}

/// Does it and says what happened, in a sentence either way.
pub(super) fn carry_out(
    linked: &LinkedReady,
    action: &KeptAction,
    observer: &dyn QuiescenceProvider,
) -> String {
    let Some(changes) = &linked.changes else {
        return "This game has no kept changes.".into();
    };
    let outcome = match action {
        KeptAction::Reset => return reset_linked_changes(linked, observer),
        KeptAction::UseAgain(earlier) => {
            changes
                .use_again_when_closed(earlier, observer)
                .map(|aside| match aside {
                    Some(aside) => format!(
                        "Those changes are in use again. The ones they replaced were moved \
                         aside, not deleted: {}",
                        aside.display()
                    ),
                    None => "Those changes are in use again.".to_owned(),
                })
        }
        KeptAction::Tick(earlier, kept) => changes
            .set_kept_by_player(earlier, *kept)
            .map(|()| "Noted.".to_owned()),
        KeptAction::RemoveEarlier(path) => changes.remove_earlier(path, observer).map(freed),
        KeptAction::RemoveUnfinished(path) => changes.remove_unfinished(path).map(freed),
        KeptAction::FinishRemoval(path) => changes.finish_removal(path).map(freed),
    };
    outcome.unwrap_or_else(|reason| {
        if reason.contains(archivefs_core::launch::dosbox_overlay::PARTLY_REMOVED) {
            return format!(
                "The removal did not finish: {}. You can finish it on this game's page.",
                reason.trim_end_matches('.')
            );
        }
        format!(
            "That could not be done: {}. Nothing was deleted.",
            reason.trim_end_matches('.')
        )
    })
}

/// One action being carried out.
pub(super) struct KeptJob {
    /// The library row of the game it is for.
    game: PathBuf,
    words: &'static str,
    done: Receiver<String>,
}

impl KeptJob {
    pub(super) fn start(
        ctx: &egui::Context,
        game: PathBuf,
        linked: LinkedReady,
        action: KeptAction,
    ) -> Self {
        let words = action.working_words();
        Self::run(ctx, game, words, move || {
            carry_out(
                &linked,
                &action,
                &archivefs_core::save_snapshots::history::default_closure_observer(),
            )
        })
    }

    pub(super) fn run(
        ctx: &egui::Context,
        game: PathBuf,
        words: &'static str,
        work: impl FnOnce() -> String + Send + 'static,
    ) -> Self {
        let (sender, done) = mpsc::channel();
        let ctx = ctx.clone();
        // When no thread can be started the sender is dropped with the work,
        // and `finished` says that it stopped.
        let _ = std::thread::Builder::new()
            .name("kept-disk".into())
            .spawn(move || {
                let _ = sender.send(work());
                ctx.request_repaint();
            });
        Self { game, words, done }
    }

    pub(super) fn is_for(&self, game: &Path) -> bool {
        self.game == game
    }

    pub(super) fn game(&self) -> &Path {
        &self.game
    }

    pub(super) fn words(&self) -> &'static str {
        self.words
    }

    /// What happened, once the worker has ended.
    pub(super) fn finished(&self) -> Option<String> {
        match self.done.try_recv() {
            Ok(outcome) => Some(outcome),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some("That stopped unexpectedly. What is kept now is shown after the check.".into())
            }
        }
    }
}
