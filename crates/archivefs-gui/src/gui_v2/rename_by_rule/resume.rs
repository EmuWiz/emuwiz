//! Finishing a rename that stopped, instead of undoing it: Resume, Skip and
//! Continue and Retry Failed beside Undo, on the card at the top of Rename
//! Games. The work is core's ([`bulk_request`]) and runs on a worker; the
//! games then go through the very same parts as a new rename.
use super::{App, AppliedRow, RuleState, Run, apply_parts, games, rename_counts};
use archivefs_core::dat::rename_apply::gate_pause;
use archivefs_core::dat::rom_organisation::bulk_request::{self, OpenRequest, Problem, TakeUp};
use archivefs_core::dat::rom_organisation::name_sources::PreviewControl;
use archivefs_core::dat::rom_organisation::playlist_follow;
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};

/// What the person chose for a rename that is not finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::gui_v2) enum Choice {
    /// Finish it. A game that cannot be renamed now stops it before it
    /// starts, so the person decides about that game.
    Resume,
    /// Finish it without the games that cannot be renamed now.
    SkipAndContinue,
    /// Try the games that were left out once more.
    RetryFailed,
    /// Keep every name as it is now and stop offering the rest.
    LeaveAsItIs,
}

/// What the worker found before it renames anything.
pub(super) enum Found {
    /// These games cannot be renamed now; nothing was renamed.
    Asks(Vec<Problem>),
    /// The rename goes on: games to rename, and what to say with the result.
    GoesOn {
        counts: std::collections::HashMap<
            PathBuf,
            archivefs_core::dat::rom_organisation::game_rename::RenameCounts,
        >,
        account: String,
        already: usize,
    },
    /// Ended without renaming a game: what to say, and whether it went well.
    Ended(Result<String, String>),
}

#[derive(Default)]
pub(in crate::gui_v2) struct Resume {
    found: Option<Receiver<Found>>,
    /// Said before the result of the run it belongs to.
    account: Option<String>,
    /// Games that had their new names before this run; its Undo covers them.
    pub(super) already: usize,
    /// The games that kept a Resume from starting, by request.
    pub(in crate::gui_v2) asks: Option<(String, Vec<Problem>)>,
    id: String,
}

impl Resume {
    pub(super) fn busy(&self) -> bool {
        self.found.is_some()
    }

    pub(super) fn with_account(&mut self, message: String) -> String {
        match self.account.take() {
            Some(account) if !account.is_empty() => {
                archivefs_core::dat::rom_organisation::game_rename::summaries_first(&[
                    account, message,
                ])
            }
            _ => message,
        }
    }
}

/// The line of a stopped rename where Resume is on offer too: Undo is then one
/// choice, not the way out.
pub(super) fn without_undo_words(line: &str) -> String {
    line.replace(" Undo puts the names back.", "")
}

fn home() -> Option<PathBuf> {
    (!cfg!(test)).then(playlist_follow::home_folder).flatten()
}

impl RuleState {
    /// Takes an unfinished rename up again, on a worker.
    pub(in crate::gui_v2) fn start_resume(&mut self, id: &str, choice: Choice) {
        if self.busy() {
            return;
        }
        let (database, journal, saves) = match self.locations() {
            Ok(paths) => paths,
            Err(reason) => {
                self.message = Some(reason);
                return;
            }
        };
        let chunk = if self.apply_chunk == 0 {
            super::APPLY_CHUNK
        } else {
            self.apply_chunk
        };
        self.message = None;
        self.resume.asks = None;
        self.resume.account = None;
        self.resume.already = 0;
        self.resume.id = id.to_string();
        let control = std::sync::Arc::new(PreviewControl::default());
        self.apply_control = Some(control.clone());
        self.apply_total = 0;
        self.apply_follow = Default::default();
        let followed = self.apply_follow.clone();
        let gate = gate_pause::GatePause::told();
        self.apply_gate = Some(gate.clone());
        let (found, finding) = std::sync::mpsc::channel();
        let (sender, receiver) = std::sync::mpsc::channel();
        let id = id.to_string();
        std::thread::spawn(move || {
            let done = gate_pause::during(gate, || {
                let db = match archivefs_core::Database::open_existing(&database) {
                    Ok(db) => db,
                    Err(error) => {
                        let _ = found.send(Found::Ended(Err(format!(
                            "Could not open the library: {error}. Nothing was changed."
                        ))));
                        return None;
                    }
                };
                take_up(
                    &db, &journal, &id, choice, chunk, &saves, &control, &followed, &found,
                )
            });
            if let Some(done) = done {
                let _ = sender.send(done);
            }
        });
        self.resume.found = Some(finding);
        self.applying = Some(receiver);
    }

    /// Collects what the worker found. `Some` when it ended without a run
    /// (the caller reads the library and History again).
    pub(super) fn poll_resume(&mut self) -> Option<Vec<PathBuf>> {
        let found = match self.resume.found.as_ref()?.try_recv() {
            Ok(found) => found,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Found::Ended(Err(
                "Resume stopped unexpectedly. Open History to see what was renamed.".into(),
            )),
        };
        self.resume.found = None;
        match found {
            Found::GoesOn {
                counts,
                account,
                already,
            } => {
                self.resume.already = already;
                self.apply_total = counts.len();
                self.apply_counts = counts;
                self.resume.account = Some(account);
                return None;
            }
            Found::Asks(problems) => {
                self.message = Some(format!(
                    "Nothing more was renamed yet: {} cannot be renamed now. The card above names {} and why. Skip and Continue renames the others.",
                    games(problems.len()),
                    if problems.len() == 1 { "it" } else { "them" },
                ));
                self.resume.asks = Some((self.resume.id.clone(), problems));
                self.apply_ended = (true, false);
            }
            Found::Ended(result) => {
                self.apply_ended = (result.is_err(), false);
                self.message = Some(match result {
                    Ok(said) | Err(said) => said,
                });
            }
        }
        self.applying = None;
        self.apply_control = None;
        self.apply_gate = None;
        Some(Vec::new())
    }
}

/// The worker: settles and checks, says what it found, and renames. `None`
/// when no game was to be renamed.
#[allow(clippy::too_many_arguments)]
pub(super) fn take_up(
    db: &archivefs_core::Database,
    journal: &Path,
    id: &str,
    choice: Choice,
    chunk: usize,
    saves: &archivefs_core::dat::rom_organisation::game_rename::RetroArchSaveLocations,
    control: &PreviewControl,
    followed: &std::sync::OnceLock<String>,
    found: &std::sync::mpsc::Sender<Found>,
) -> Option<Vec<AppliedRow>> {
    let say = |what: Found| {
        let _ = found.send(what);
    };
    let _running = match archivefs_core::dat::rename_apply::mark_transaction_live(journal, id) {
        Ok(guard) => guard,
        Err(why) => {
            say(Found::Ended(Err(why)));
            return None;
        }
    };
    if choice == Choice::LeaveAsItIs {
        say(Found::Ended(
            bulk_request::leave_as_it_is(db, journal, id, saves, home().as_deref()).map(|ready| {
                let named = ready.renamed + ready.named_otherwise;
                format!(
                    "Left as it is: {} the new {}, and every other game of this rename keeps its old name. Undo stays available in History.{}",
                    if named == 1 {
                        "1 game has".to_string()
                    } else {
                        format!("{named} games have")
                    },
                    if named == 1 { "name" } else { "names" },
                    ready
                        .followed
                        .map(|line| format!(" {line}"))
                        .unwrap_or_default()
                )
            }),
        ));
        return None;
    }
    let take = match choice {
        Choice::RetryFailed => TakeUp::LeftOutToo,
        _ => TakeUp::Waiting,
    };
    let mut ready =
        match bulk_request::settle_and_check(db, journal, id, saves, home().as_deref(), take) {
            Ok(ready) => ready,
            Err(why) => {
                say(Found::Ended(Err(why)));
                return None;
            }
        };
    if !ready.problems.is_empty() {
        if choice == Choice::Resume {
            say(Found::Asks(ready.problems));
            return None;
        }
        // Each keeps its old name and its reason, so Retry Failed can name it.
        ready.request.leave_out(&ready.problems);
        if let Err(why) = ready.request.save(journal) {
            say(Found::Ended(Err(format!(
                "EmuWiz could not write down which games were left out ({why}), so no further game was renamed."
            ))));
            return None;
        }
    }
    let mut account = String::new();
    if ready.renamed > 0 {
        account.push_str(&format!(
            "{} already had {} new {}.",
            games(ready.renamed),
            if ready.renamed == 1 { "its" } else { "their" },
            if ready.renamed == 1 { "name" } else { "names" },
        ));
    }
    if ready.named_otherwise > 0 {
        if !account.is_empty() {
            account.push(' ');
        }
        account.push_str(&otherwise_words(ready.named_otherwise));
    }
    if !ready.problems.is_empty() {
        account.push_str(&format!(
            "{}{} left out and {} the old {}; Retry Failed on the card tries again.",
            if account.is_empty() { "" } else { " " },
            if ready.problems.len() == 1 {
                "1 game was".to_string()
            } else {
                format!("{} games were", ready.problems.len())
            },
            if ready.problems.len() == 1 {
                "keeps"
            } else {
                "keep"
            },
            if ready.problems.len() == 1 {
                "name"
            } else {
                "names"
            },
        ));
    }
    if ready.previews.is_empty() {
        if let Some(line) = &ready.followed {
            account.push_str(&format!(" {line}"));
        }
        bulk_request::run_ended(journal, id, &[]);
        let nothing = if ready.problems.is_empty() {
            "Nothing was left to rename: this rename is finished."
        } else {
            "No further game was renamed."
        };
        say(Found::Ended(Ok(format!("{nothing} {account}"))));
        return None;
    }
    say(Found::GoesOn {
        counts: rename_counts(ready.previews.iter()),
        account,
        already: ready.renamed,
    });
    let run = Run {
        id: id.to_string(),
        parts_before: ready.last_part,
        games: ready.request.games.len() + ready.request.unknown_games,
        with_swaps: false,
    };
    Some(apply_parts(
        db,
        ready.previews,
        &run,
        chunk,
        journal,
        saves,
        control,
        followed,
        super::Earlier::default(),
    ))
}

/// Whether the card offers Resume, Skip and Continue and Retry Failed. Off for
/// the r11 cut (window finding 2026-12-31: Resume undid the parts that had
/// run, the opposite of its label, with the card gone); Undo it, Leave it as
/// it is and History stay.
pub(in crate::gui_v2) const RESUME_ON_CARD: bool = false;

/// What the card says instead.
pub(in crate::gui_v2) const AGAIN_AFTER_UNDO: &str =
    "Undo puts the old names back; the rename can then be applied again from the preview.";

/// The refusal's "card at the top" pointer, only while a card is shown there.
pub(in crate::gui_v2) fn card_pointer(
    message: &str,
    card_shown: bool,
) -> std::borrow::Cow<'_, str> {
    const POINTER: &str = "Press Undo on the card at the top of Rename Games";
    if card_shown || !message.contains(POINTER) {
        return message.into();
    }
    message
        .replace(
            POINTER,
            "Open History and press Undo on the interrupted rename",
        )
        .into()
}

/// Games that got their new names some other way: Undo has no record of them.
fn otherwise_words(count: usize) -> String {
    format!(
        "{} the new {} already, but not from this rename: Undo leaves {} alone.",
        if count == 1 {
            "1 game had".to_string()
        } else {
            format!("{count} games had")
        },
        if count == 1 { "name" } else { "names" },
        if count == 1 { "it" } else { "them" },
    )
}

/// What an unfinished rename is and what each button does, before the press.
pub(in crate::gui_v2) fn offer_words(open: &OpenRequest) -> String {
    let mut text = String::new();
    let finished = open.renamed + open.named_otherwise;
    if open.left > 0 {
        text.push_str(&format!(
            "{} of the {} {} finished and {} still to do. Resume keeps the finished ones, checks the others again and renames them. {}",
            finished,
            games(open.total),
            if finished == 1 { "is" } else { "are" },
            if open.left == 1 {
                "1 is".to_string()
            } else {
                format!("{} are", open.left)
            },
            if open.named_otherwise == 0 {
                "One Undo still covers them all.".to_string()
            } else {
                otherwise_words(open.named_otherwise)
            },
        ));
    }
    if open.left == 0 && open.unsettled {
        text.push_str("Every game of this rename has been dealt with, but EmuWiz stopped before it could finish the record. Resume finishes it; Undo stays available in History.");
    }
    if !open.left_out.is_empty() {
        text.push_str(&format!(
            "{}{} left out of this rename and {} the old {}. Retry Failed checks {} again.",
            if text.is_empty() { "" } else { " " },
            if open.left_out.len() == 1 {
                "1 game was".to_string()
            } else {
                format!("{} games were", open.left_out.len())
            },
            if open.left_out.len() == 1 {
                "keeps"
            } else {
                "keep"
            },
            if open.left_out.len() == 1 {
                "name"
            } else {
                "names"
            },
            if open.left_out.len() == 1 {
                "it"
            } else {
                "them"
            },
        ));
    }
    if open.unknown_games > 0 {
        text.push_str(&format!(
            " It was started by an earlier EmuWiz that did not write down the whole list, so {} of it cannot be named here: preview them again afterwards.",
            games(open.unknown_games)
        ));
    }
    text
}

/// The first few games by name with why, then a count.
fn problem_lines<'a>(problems: impl ExactSizeIterator<Item = (&'a Path, &'a str)>) -> Vec<String> {
    const SHOWN: usize = 5;
    let count = problems.len();
    let mut lines: Vec<String> = problems
        .take(SHOWN)
        .map(|(game, why)| {
            let name = game.file_name().map_or_else(
                || game.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            let why = why
                .split(" Technical details:")
                .next()
                .unwrap_or(why)
                .trim_end_matches(" Nothing was changed.");
            format!("{name}: {why}")
        })
        .collect();
    if count > SHOWN {
        lines.push(format!("And {} more.", count - SHOWN));
    }
    lines
}

impl App {
    /// "Undo it" on the card.
    pub(super) fn undo_interrupted_rename(&mut self, transaction_id: &str) {
        self.rename_rule.last_transaction = vec![transaction_id.to_string()];
        self.rename_rule.last_rename_words = "the interrupted rename you chose".into();
        self.interrupted_renames.clear();
        self.interrupted_rename_shown = 0;
        self.interrupted_rename_undoing = true;
        self.rename_rule.start_undo();
    }

    /// The card at the top of Rename Games for a rename that is not finished
    /// (Resume is not offered on it, see [`RESUME_ON_CARD`]):
    /// what the journal says, Resume and its two companions, Undo, and
    /// History.
    pub(super) fn interrupted_rename_card(&mut self, ui: &mut egui::Ui, busy: bool) {
        let count = self.interrupted_renames.len();
        if count == 0 || busy {
            return;
        }
        let index = self.interrupted_rename_shown.min(count - 1);
        let shown = self.interrupted_renames[index].clone();
        let asks: Vec<Problem> = match (&self.rename_rule.resume.asks, &shown.open) {
            (Some((id, problems)), Some(open)) if *id == open.id => problems.clone(),
            _ => Vec::new(),
        };
        let mut choice = None;
        let (mut undo, mut leave_undo, mut history, mut next) = (false, false, false, false);
        ui.group(|ui| {
            if count > 1 {
                ui.label(
                    egui::RichText::new(format!("Unfinished rename {} of {count}", index + 1))
                        .strong(),
                );
            }
            if !shown.line.is_empty() {
                // With Resume on offer, Undo is one choice, not the way out.
                ui.label(match &shown.open {
                    Some(_) => without_undo_words(&shown.line),
                    None => shown.line.clone(),
                });
                ui.label(super::interrupted_choice_words(&shown));
            }
            if let Some(open) = shown.open.as_ref().filter(|_| RESUME_ON_CARD) {
                ui.label(offer_words(open));
                let lines = if asks.is_empty() {
                    problem_lines(
                        open.left_out
                            .iter()
                            .map(|(game, why)| (game.as_path(), why.as_str())),
                    )
                } else {
                    problem_lines(
                        asks.iter()
                            .map(|problem| (problem.game.as_path(), problem.why.as_str())),
                    )
                };
                for line in lines {
                    ui.label(format!("\u{2022} {line}"));
                }
            }
            if shown.open.is_some() && !RESUME_ON_CARD {
                ui.label(AGAIN_AFTER_UNDO);
            }
            ui.horizontal_wrapped(|ui| {
                if let Some(open) = shown.open.as_ref().filter(|_| RESUME_ON_CARD) {
                    if open.can_resume()
                        && ui
                            .button("Resume")
                            .on_hover_text("Finished games keep their new names; the rest are checked again and renamed.")
                            .clicked()
                    {
                        choice = Some(Choice::Resume);
                    }
                    if !asks.is_empty()
                        && ui
                            .button("Skip and Continue")
                            .on_hover_text("Leaves the games named here with their old names and renames the others.")
                            .clicked()
                    {
                        choice = Some(Choice::SkipAndContinue);
                    }
                    if !open.left_out.is_empty()
                        && ui
                            .button("Retry Failed")
                            .on_hover_text("Checks the games that were left out again and renames those that can be renamed now.")
                            .clicked()
                    {
                        choice = Some(Choice::RetryFailed);
                    }
                }
                undo = !shown.transaction_id.is_empty()
                    && ui
                        .button("Undo it")
                        .on_hover_text("The old names come back.")
                        .clicked();
                if shown.open.is_some()
                    && ui
                        .button("Leave it as it is")
                        .on_hover_text("Every game keeps the name it has now, and this is not offered again. Undo stays in History.")
                        .clicked()
                {
                    choice = Some(Choice::LeaveAsItIs);
                }
                leave_undo = shown.undo_stopped.is_some()
                    && ui
                        .button("Leave it as it is")
                        .on_hover_text("Every game keeps the name it has now, and this is not shown here again. Undo stays in History.")
                        .clicked();
                history = ui.button("Look at it in History").clicked();
                if count > 1 {
                    next = ui.button("Next unfinished rename").clicked();
                }
            });
        });
        if next {
            self.interrupted_rename_shown = (index + 1) % count;
        }
        if let (Some(choice), Some(open)) = (choice, &shown.open) {
            self.interrupted_rename_undoing = true;
            self.rename_rule.start_resume(&open.id, choice);
            self.track_rename_activity();
        }
        if leave_undo {
            let left = self.rename_rule.locations().and_then(|(_, journal, _)| {
                shown
                    .batches
                    .iter()
                    .try_for_each(|id| bulk_request::leave_undo(&journal, id))
                    .map_err(|why| why.to_string())
            });
            self.rename_rule.message = Some(match left {
                Ok(()) => {
                    self.interrupted_renames.remove(index);
                    self.interrupted_rename_shown = 0;
                    // The notice that sent the person here goes with it.
                    let rest = std::mem::take(&mut self.interrupted_renames);
                    self.interrupted_renames_read(rest);
                    "Left as it is. Undo stays available in History.".into()
                }
                Err(why) => format!("That could not be remembered ({why}); nothing was changed."),
            });
        }
        if undo {
            self.undo_interrupted_rename(&shown.transaction_id);
        }
        if history {
            self.go(super::super::Route::Section(super::super::Section::History));
        }
    }
}
