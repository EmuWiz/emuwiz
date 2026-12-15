//! A ScummVM game whose files an old copy damaged by treating them as text:
//! what the game's page and the Doctor say, a healthy copy of the same game in
//! the library, and whether the player wants to try a repaired copy that is
//! partly a guess.
//!
//! The files are read on a thread and the answer is kept by `archivefs_core`
//! until a file changes; drawing only looks at what has arrived.

use super::{Finding, GameReadinessSummary, ReadinessPresentationState as State, diagnosis::Cause};
use crate::gui_v2::{App, Route, library::Game};
use crate::ui::theme;
use archivefs_core::PersistedArchive;
use archivefs_core::scummvm_detection::resolve_scummvm_executable;
use archivefs_core::text_damage::{self, Assessment, Grade, Outcome};
use eframe::egui;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

/// How long an answer is shown before it is asked for again. Asking again
/// only lists the folder while nothing in it changed.
const AGAIN: Duration = Duration::from_secs(10);
/// A slow drive must not collect threads.
const MOST_AT_ONCE: usize = 3;

#[derive(Clone)]
struct Answer {
    found: Assessment,
    healthy_copy: Option<PathBuf>,
}

type Reply = Result<Answer, String>;

#[derive(Default)]
struct Held {
    reply: Option<Reply>,
    asked: Option<Instant>,
    doing: Option<Receiver<Reply>>,
    /// Asked for by a page since the last frame, with the player's choice
    /// about an uncertain copy if one was made.
    wanted: bool,
    choice: Option<bool>,
    /// The choice the running check was started with. A choice made while a
    /// check runs stays in `choice` until a check is started with it.
    sent: Option<bool>,
}

impl Held {
    fn choosing(&self) -> bool {
        self.choice.is_some() || self.sent.is_some()
    }

    /// Keeps the reply of the check that ran. True when that check carried a
    /// choice; a choice made meanwhile waits for the next check.
    fn finish(&mut self, reply: Reply) -> bool {
        self.doing = None;
        self.reply = Some(reply);
        self.sent.take().is_some()
    }
}

thread_local! {
    static HELD: RefCell<HashMap<PathBuf, Held>> = RefCell::default();
}

fn look(folder: &Path, choice: Option<bool>, others: &[PathBuf]) -> Reply {
    let executable = resolve_scummvm_executable().ok_or("ScummVM is not installed")?;
    if let Some(allowed) = choice {
        text_damage::allow_uncertain(folder, &executable, allowed)?;
    }
    let found = text_damage::assess(folder, &executable)?;
    let healthy_copy = text_damage::healthy_copy(folder, &found.damaged, others);
    Ok(Answer {
        found,
        healthy_copy,
    })
}

/// Takes what arrived and starts what the pages asked for.
pub(in crate::gui_v2) fn poll(app: &mut App, context: &egui::Context) {
    let decided = HELD.with_borrow_mut(|held| {
        let mut decided = false;
        for held in held.values_mut() {
            let Some(receiver) = &held.doing else {
                continue;
            };
            let reply = match receiver.try_recv() {
                Ok(reply) => reply,
                Err(TryRecvError::Empty) => continue,
                Err(TryRecvError::Disconnected) => Err("the check stopped unexpectedly".into()),
            };
            decided |= held.finish(reply);
        }
        let mut doing = held.values().filter(|held| held.doing.is_some()).count();
        let mut others = None;
        for (folder, held) in held.iter_mut() {
            let wanted = std::mem::take(&mut held.wanted);
            let due = held.choice.is_some() || held.asked.is_none_or(|at| at.elapsed() > AGAIN);
            if !wanted || !due || held.doing.is_some() || doing >= MOST_AT_ONCE {
                continue;
            }
            let others = others.get_or_insert_with(|| scummvm_folders(app)).clone();
            let (sender, receiver) = channel();
            let choice = held.choice.take();
            held.sent = choice;
            let (folder, context) = (folder.clone(), context.clone());
            let started = std::thread::Builder::new()
                .name("text-damage".into())
                .spawn(move || {
                    drop(sender.send(look(&folder, choice, &others)));
                    context.request_repaint();
                });
            // A thread that could not start leaves the receiver disconnected.
            drop(started);
            held.asked = Some(Instant::now());
            held.doing = Some(receiver);
            doing += 1;
        }
        decided
    });
    if decided && let Some(workflows) = app.native_workflows.as_mut() {
        workflows.recheck_readiness_in_place(context);
    }
}

fn scummvm_folders(app: &App) -> Vec<PathBuf> {
    app.library
        .games
        .iter()
        .filter(|game| game.archive.archive_kind == "scummvm_directory")
        .map(|game| game.archive.absolute_path.clone())
        .collect()
}

fn answer(folder: &Path) -> Option<Reply> {
    HELD.with_borrow_mut(|all| {
        let held = all.entry(folder.to_path_buf()).or_default();
        held.wanted = true;
        held.reply.clone()
    })
}

/// Adds the damage to the card of the ScummVM game folder `row`. The Doctor
/// reads the same card.
pub(crate) fn note(
    summary: &mut GameReadinessSummary,
    path: &Path,
    row: Option<&PersistedArchive>,
) {
    if row.is_none_or(|row| row.absolute_path != path) {
        return;
    }
    if let Some(Ok(answer)) = answer(path) {
        apply(summary, &answer.found, answer.healthy_copy.as_deref());
    }
}

fn apply(summary: &mut GameReadinessSummary, found: &Assessment, healthy: Option<&Path>) {
    if !found.is_damaged() || matches!(summary.status, State::Checking | State::NotAvailable) {
        return;
    }
    let mut technical = vec![format!("Damaged files: {}", found.damaged.join(", "))];
    technical.extend(found.rebuilt.iter().map(|(name, grade)| {
        format!(
            "{name}: {}",
            match grade {
                Grade::Exact => "rebuilt exactly; ScummVM's published checksum confirms it",
                Grade::Consistent =>
                    "rebuilt; it fits the rest of the game, which does not prove it is the original",
                Grade::Uncertain => "rebuilt, but more than one reading fits",
            }
        )
    }));
    summary.details.extend(technical.iter().cloned());
    if found.plays_repaired() {
        if matches!(summary.status, State::Ready | State::ReadyWithWarnings) {
            let line = if found.allowed {
                text_damage::PLAYS_GUESS
            } else {
                text_damage::PLAYS_REPAIRED
            };
            summary.warnings.insert(0, line.into());
        }
        return;
    }
    if found.recognised {
        summary.warnings.insert(
            0,
            "Some of this game's files were damaged by an old copy that treated them as text. ScummVM still recognises the game, but it may not start, or stop in places. A fresh copy of the game would put that right.".into(),
        );
        return;
    }
    let (title, why) = match found.outcome {
        Outcome::Illegitimate => (
            "This copy cannot be played",
            "These files were damaged by an old copy that treated them as text. Underneath the damage this is a pirated version that ScummVM refuses to run, so repairing it does not help. You need a proper copy of the game.",
        ),
        Outcome::CanTry => (
            "Some of this game's files are damaged",
            "These files were damaged by an old copy that treated them as text. EmuWiz can rebuild them, but part of the result is a guess. You can try it below: your own files stay as they are.",
        ),
        _ => (
            "This game's files are damaged",
            "These files were damaged by an old copy that treated them as text, and they cannot be rebuilt from what is left. The game needs to be replaced with a fresh copy.",
        ),
    };
    summary.status = State::Blocked;
    summary.headline = title.into();
    summary.explanation = why.into();
    if healthy.is_some() {
        summary
            .explanation
            .push_str(" Your library already has a healthy copy of this game.");
    }
    summary.primary_action = None;
    summary.warnings.clear();
    summary.findings = vec![Finding {
        cause: Cause::FormatUnsupported,
        title,
        why,
        fix: None,
        missing: None,
        technical,
    }];
}

/// Under the card: the healthy copy, and the choice about an uncertain one.
pub(in crate::gui_v2) fn show(app: &mut App, ui: &mut egui::Ui, game: &Game) {
    if game.archive.archive_kind != "scummvm_directory" {
        return;
    }
    let path = &game.archive.absolute_path;
    let Some(reply) = answer(path) else {
        return;
    };
    let waiting = HELD.with_borrow(|held| held.get(path).is_some_and(Held::choosing));
    let answer = match reply {
        Ok(answer) => answer,
        Err(why) => {
            ui.small(format!(
                "EmuWiz could not check this game's files for damage: {why}."
            ));
            return;
        }
    };
    let healthy = answer.healthy_copy.as_ref().and_then(|path| {
        app.library
            .games
            .iter()
            .find(|game| game.archive.absolute_path == *path)
            .map(|game| (game.archive.id, game.title.clone(), path.clone()))
    });
    let guess = answer.found.outcome == Outcome::CanTry;
    if answer.found.outcome == Outcome::CannotTell && !game.identified {
        ui.small("EmuWiz looked for damage from an old copy and cannot tell: these files hold too few line endings.");
    }
    if !answer.found.is_damaged() || (healthy.is_none() && !guess) {
        return;
    }
    ui.add_space(theme::SPACE_SM);
    if let Some((id, title, path)) = healthy {
        ui.strong("You have a healthy copy");
        ui.label(format!(
            "{title} in your library is the same game without the damage."
        ));
        ui.small(path.display().to_string());
        if ui.button("Open the healthy copy").clicked() {
            app.go(Route::Game(id));
        }
    }
    if guess {
        let allowed = answer.found.allowed;
        ui.strong(if allowed {
            "Play uses the repaired copy you chose to try"
        } else {
            "A repaired copy can be tried"
        });
        ui.label(format!(
            "Part of it is a guess: {}. The game may show a wrong word, or stop at some point. Your own files are never changed.",
            uncertain_files(&answer.found)
        ));
        let label = if allowed {
            "Stop using the repaired copy"
        } else {
            "Try the repaired copy"
        };
        if ui.add_enabled(!waiting, egui::Button::new(label)).clicked() {
            HELD.with_borrow_mut(|held| {
                held.entry(path.clone()).or_default().choice = Some(!allowed);
            });
            ui.ctx().request_repaint();
        }
    }
}

fn uncertain_files(found: &Assessment) -> String {
    found
        .rebuilt
        .iter()
        .filter(|(_, grade)| *grade == Grade::Uncertain)
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(outcome: Outcome) -> Assessment {
        Assessment {
            outcome,
            damaged: vec!["LOGDIR".into(), "OBJECT".into()],
            rebuilt: vec![
                ("LOGDIR".into(), Grade::Exact),
                ("OBJECT".into(), Grade::Uncertain),
            ],
            recognised: false,
            game: None,
            allowed: false,
        }
    }

    fn card(status: State, found: &Assessment, healthy: bool) -> GameReadinessSummary {
        let mut summary = GameReadinessSummary {
            status,
            primary_action: Some(super::super::ReadinessAction::Play),
            ..super::super::not_started_summary()
        };
        apply(&mut summary, found, healthy.then_some(Path::new("/g/x")));
        summary
    }

    #[test]
    fn a_repaired_game_keeps_play_and_says_so_once() {
        let summary = card(State::Ready, &found(Outcome::Repaired), false);
        assert!(summary.primary_action.is_some());
        assert_eq!(summary.warnings, [text_damage::PLAYS_REPAIRED]);
        let mut tried = found(Outcome::CanTry);
        tried.allowed = true;
        assert!(card(State::Ready, &tried, false).primary_action.is_some());
    }

    #[test]
    fn a_game_that_cannot_start_says_why_and_offers_no_play() {
        for (outcome, says) in [
            (Outcome::Illegitimate, "proper copy"),
            (Outcome::CanTry, "a guess"),
            (Outcome::OnlyReplace, "cannot be rebuilt"),
        ] {
            let summary = card(State::NeedsIdentityReview, &found(outcome), false);
            assert_eq!(summary.status, State::Blocked);
            assert_eq!(summary.primary_action, None);
            assert!(summary.explanation.contains(says), "{outcome:?}");
            assert!(!summary.explanation.contains("healthy copy"));
            let twin = card(State::NeedsIdentityReview, &found(outcome), true);
            assert!(twin.explanation.contains("already has a healthy copy"));
        }
    }

    #[test]
    fn a_recognised_game_with_a_damaged_extra_file_still_plays() {
        let mut extra = found(Outcome::OnlyReplace);
        extra.recognised = true;
        let summary = card(State::Ready, &extra, false);
        assert!(summary.primary_action.is_some());
        assert_eq!(summary.warnings.len(), 1);
    }

    #[test]
    fn a_choice_made_while_a_check_runs_is_kept_for_the_next_check() {
        // A periodic check runs without a choice; the player then clicks.
        let mut held = Held {
            choice: Some(true),
            ..Held::default()
        };
        assert!(!held.finish(Err("checked".into())));
        assert_eq!(held.choice, Some(true));
        assert!(held.choosing());
        // The next check carries the choice and acknowledges only it.
        held.sent = held.choice.take();
        held.choice = Some(false);
        assert!(held.finish(Err("checked".into())));
        assert_eq!(held.choice, Some(false));
        assert_eq!(held.sent, None);
    }

    #[test]
    fn no_damage_or_no_answer_yet_changes_nothing() {
        for outcome in [Outcome::NotDamaged, Outcome::CannotTell] {
            let before = card(
                State::Ready,
                &Assessment {
                    damaged: vec![],
                    ..found(outcome)
                },
                false,
            );
            assert!(before.warnings.is_empty() && before.primary_action.is_some());
        }
        let checking = card(State::Checking, &found(Outcome::OnlyReplace), false);
        assert_eq!(checking.status, State::Checking);
    }
}
