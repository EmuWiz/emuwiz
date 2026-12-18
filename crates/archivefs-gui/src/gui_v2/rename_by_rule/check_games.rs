//! "Check these games": the games the catalogue rename cannot name yet (never
//! checked, or their saved check is out of date) are checked against their
//! catalogue right from the Rename page, only those games, on a worker. The
//! same engine as Identify Games does the work (first-time matching and the
//! re-check of out-of-date results; a match is only ever a hash match), and
//! when it finishes the rename preview is rebuilt with the selection intact.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use archivefs_core::dat::reaudit::{
    FirstMatchScope, FirstMatchWait, ReauditCatalogues, ReauditLimits, ReauditReport,
    plan_first_matching_in, plan_reaudit_for_game, run_reaudit,
};
use archivefs_core::dat::rom_organisation::name_sources::{NO_VERIFIED_NAME, RuleRow};
use eframe::egui;

use super::RuleState;
use crate::ui::page_kit;

/// What a finished check found, in counts and plain reasons.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Summary {
    pub asked: usize,
    pub verified: usize,
    pub not_in_catalogue: usize,
    pub need_choice: usize,
    /// Plain reasons a game could not be checked, with how many.
    pub waiting: Vec<(String, usize)>,
    pub stopped: bool,
    /// What the check found for each game that is still not named, so its row
    /// can say plainly which case it is.
    pub per_game: Vec<(PathBuf, GameOutcome)>,
}

/// Why a game is still without a catalogue name after a check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GameOutcome {
    /// Checked against its catalogue: no entry matches the file.
    NotInCatalogue,
    /// The file fits more than one catalogue entry; EmuWiz never guesses.
    FitsSeveral,
    /// Could not be checked, in plain words (a catalogue is missing, the
    /// drive is away, ...).
    Waiting(String),
}

impl GameOutcome {
    /// The row's plain sentence.
    pub fn row_text(&self) -> String {
        match self {
            Self::NotInCatalogue => {
                "Checked: no catalogue entry matches this file, so it is not renamed".into()
            }
            Self::FitsSeveral => {
                "Checked: the file fits more than one catalogue entry, so it is not renamed".into()
            }
            Self::Waiting(why) => format!("Could not be checked: {why}"),
        }
    }
}

impl Summary {
    /// One plain sentence for the page.
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        if self.verified > 0 {
            parts.push(format!("{} checked and named", games(self.verified)));
        }
        if self.not_in_catalogue > 0 {
            parts.push(format!(
                "{} not found in the catalogue",
                games(self.not_in_catalogue)
            ));
        }
        if self.need_choice > 0 {
            parts.push(format!(
                "{} fit more than one catalogue entry",
                games(self.need_choice)
            ));
        }
        for (why, n) in &self.waiting {
            parts.push(format!("{} could not be checked: {why}", games(*n)));
        }
        let head = if self.stopped { "Stopped. " } else { "" };
        if parts.is_empty() {
            format!("{head}Nothing new was found for these games.")
        } else {
            format!("{head}{}.", parts.join("; "))
        }
    }
}

fn games(n: usize) -> String {
    if n == 1 {
        "1 game".into()
    } else {
        format!("{n} games")
    }
}

#[derive(Default)]
pub(super) struct CheckGames {
    running: Option<Running>,
    pub summary: Option<Summary>,
}

struct Running {
    receiver: Receiver<Result<Summary, String>>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicUsize>,
    total: usize,
}

impl CheckGames {
    pub fn busy(&self) -> bool {
        self.running.is_some()
    }

    pub fn progress(&self) -> Option<(usize, usize)> {
        self.running
            .as_ref()
            .map(|r| (r.done.load(Ordering::Relaxed), r.total))
    }

    /// What the last check found for this game, if it was checked.
    pub fn outcome_of(&self, path: &Path) -> Option<&GameOutcome> {
        self.summary
            .as_ref()?
            .per_game
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, outcome)| outcome)
    }

    pub fn cancel(&self) {
        if let Some(r) = &self.running {
            r.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Starts the check for exactly `paths` on a worker.
    pub fn start(&mut self, database: PathBuf, paths: Vec<PathBuf>) {
        if self.running.is_some() || paths.is_empty() {
            return;
        }
        self.summary = None;
        let (sender, receiver) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicUsize::new(0));
        let total = paths.len();
        let (c, d) = (cancel.clone(), done.clone());
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(check_now(&database, &paths, &c, &d));
        });
        self.running = Some(Running {
            receiver,
            cancel,
            done,
            total,
        });
    }

    /// `Some(result)` once, when the worker has finished.
    pub fn poll(&mut self) -> Option<Result<Summary, String>> {
        let running = self.running.as_ref()?;
        let result = match running.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("The check stopped unexpectedly. Nothing new was confirmed.".into())
            }
        };
        self.running = None;
        if let Ok(summary) = &result {
            self.summary = Some(summary.clone());
        }
        Some(result)
    }
}

/// The games on the page that only a check can name: the catalogue source
/// found no current check for them, and they are still part of the rename.
pub(super) fn unchecked_paths(
    rows: &[RuleRow],
    excluded: &std::collections::HashSet<PathBuf>,
) -> Vec<PathBuf> {
    rows.iter()
        .filter(|row| {
            !excluded.contains(&row.source)
                && row
                    .preview
                    .as_ref()
                    .err()
                    .is_some_and(|why| why == NO_VERIFIED_NAME)
        })
        .map(|row| row.source.clone())
        .collect()
}

/// A catalogue-less waiting reason in plain words.
fn waiting_text(wait: &FirstMatchWait) -> String {
    match wait {
        FirstMatchWait::SystemUnknown => "its system is not known".into(),
        FirstMatchWait::NoCatalogue => "no catalogue is set up for its system".into(),
        FirstMatchWait::NeedsChoice { .. } => {
            "more than one catalogue fits its system; choose one in Identify Games".into()
        }
        FirstMatchWait::CatalogueUnusable(_) => "its catalogue cannot be used right now".into(),
        FirstMatchWait::FileUnavailable => {
            "the file is missing or its drive is not connected".into()
        }
        FirstMatchWait::RemoteStorage => "it is on network storage".into(),
    }
}

fn add_report(summary: &mut Summary, report: &ReauditReport) {
    summary.verified += report.verified;
    summary.not_in_catalogue += report.no_match;
    summary.need_choice += report.ambiguous;
}

fn note_waiting(summary: &mut Summary, why: String) {
    match summary.waiting.iter_mut().find(|(w, _)| *w == why) {
        Some((_, n)) => *n += 1,
        None => summary.waiting.push((why, 1)),
    }
}

/// The worker: for each game, first-time matching and the re-check of out of
/// date saved results, through the ordinary engines. Reads the games, writes
/// only the saved check results, and stops between games when cancelled.
fn check_now(
    database: &Path,
    paths: &[PathBuf],
    cancel: &AtomicBool,
    done: &AtomicUsize,
) -> Result<Summary, String> {
    let catalogues = ReauditCatalogues::load_default()?;
    let configured = catalogues.configured();
    let trusted = archivefs_core::Config::load_default()
        .ok()
        .as_ref()
        .map(archivefs_core::safe_read::TrustedRoots::from_config)
        .unwrap_or_else(archivefs_core::safe_read::TrustedRoots::none);
    let ids: Vec<(PathBuf, Option<i64>)> = {
        let db = archivefs_core::Database::open_read_only(database)
            .map_err(|error| error.to_string())?;
        paths
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    db.find_archive_id_by_absolute_path(path).ok().flatten(),
                )
            })
            .collect()
    };
    let mut summary = Summary {
        asked: paths.len(),
        ..Default::default()
    };
    for (path, id) in &ids {
        if cancel.load(Ordering::Relaxed) {
            summary.stopped = true;
            break;
        }
        done.fetch_add(1, Ordering::Relaxed);
        let Some(id) = *id else {
            let why = "it is not in the library".to_owned();
            summary
                .per_game
                .push((path.clone(), GameOutcome::Waiting(why.clone())));
            note_waiting(&mut summary, why);
            continue;
        };
        let before = (
            summary.verified,
            summary.not_in_catalogue,
            summary.need_choice,
        );
        let first = plan_first_matching_in(
            database,
            &configured,
            &|platform| catalogues.for_platform(platform),
            &|source| catalogues.resolve(source),
            FirstMatchScope {
                game: Some(id),
                include_remote: true,
                ..Default::default()
            },
        )?;
        let again = plan_reaudit_for_game(database, &configured, id)?;
        let mut ran = false;
        for plan in [&first.plan, &again] {
            if plan.games() == 0 {
                continue;
            }
            ran = true;
            let report = run_reaudit(
                database,
                plan,
                &|source| catalogues.resolve(source),
                &trusted,
                cancel,
                ReauditLimits::default(),
                &|_| {},
            )?;
            add_report(&mut summary, &report);
        }
        if !ran
            && first.already_checked == 0
            && let Some(waiting) = first.waiting.first()
        {
            let why = waiting_text(&waiting.wait);
            summary
                .per_game
                .push((path.clone(), GameOutcome::Waiting(why.clone())));
            note_waiting(&mut summary, why);
        } else if summary.verified == before.0 {
            if summary.need_choice > before.2 {
                summary
                    .per_game
                    .push((path.clone(), GameOutcome::FitsSeveral));
            } else if summary.not_in_catalogue > before.1 {
                summary
                    .per_game
                    .push((path.clone(), GameOutcome::NotInCatalogue));
            }
        }
    }
    Ok(summary)
}

/// What Mr Wizzy says when games wait for a check, in plain words.
pub(super) fn wizzy_line(unchecked: usize, platform: Option<&str>) -> String {
    let subject = match (unchecked, platform) {
        (1, _) => "This game isn't".to_owned(),
        (n, Some(platform)) => format!("These {n} {platform} games aren't"),
        (n, None) => format!("These {n} games aren't"),
    };
    format!(
        "{subject} checked against a catalogue yet, so I can't give {} their catalogue {}. Check {} now, then rename.",
        if unchecked == 1 { "it" } else { "them" },
        if unchecked == 1 { "name" } else { "names" },
        if unchecked == 1 { "it" } else { "them" },
    )
}

/// The same check as a compact button for the toolbar above the list, so the
/// action sits right where the "needs review" games are. Returns true when pressed.
pub(super) fn toolbar_button(
    ui: &mut egui::Ui,
    state: &RuleState,
    unchecked: usize,
    busy: bool,
) -> bool {
    if let Some((done, total)) = state.check_games.progress() {
        ui.spinner();
        ui.label(format!("Checking game {} of {total}...", done.max(1)));
        if ui.button("Stop").clicked() {
            state.check_games.cancel();
        }
        return false;
    }
    if unchecked == 0 {
        return false;
    }
    let label = if unchecked == 1 {
        "Check this game".to_owned()
    } else {
        format!("Check these {unchecked} games")
    };
    ui.add_enabled(!busy, egui::Button::new(label))
        .on_hover_text(
            "Compares only the games that have no catalogue name yet with your catalogue, here, then shows the new names. Nothing is renamed.",
        )
        .clicked()
}

/// The Check button and progress, drawn under Mr Wizzy's line. Returns true
/// when it was pressed.
pub(super) fn show(ui: &mut egui::Ui, state: &RuleState, unchecked: usize, busy: bool) -> bool {
    let mut pressed = false;
    if let Some((done, total)) = state.check_games.progress() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(format!("Checking game {} of {total}...", (done).max(1)));
            if ui.button("Stop").clicked() {
                state.check_games.cancel();
            }
        });
    } else if unchecked > 0 {
        let label = if unchecked == 1 {
            "Check this game".to_owned()
        } else {
            format!("Check these {unchecked} games")
        };
        if ui
            .add_enabled(!busy, egui::Button::new(label))
            .on_hover_text(
                "Reads only these games and compares them with your catalogue. Nothing is renamed.",
            )
            .clicked()
        {
            pressed = true;
        }
    }
    if let Some(summary) = &state.check_games.summary {
        ui.label(summary.line());
    }
    page_kit::advanced_section(ui, "check-games-details", |ui| {
        ui.label("The check uses the same catalogue matching as Identify Games. A game is named only when its content matches a catalogue entry exactly.");
    });
    pressed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_is_plain_words() {
        let summary = Summary {
            asked: 32,
            verified: 30,
            not_in_catalogue: 1,
            waiting: vec![("no catalogue is set up for its system".into(), 1)],
            ..Default::default()
        };
        let line = summary.line();
        assert!(line.contains("30 games checked and named"), "{line}");
        assert!(line.contains("1 game not found in the catalogue"), "{line}");
        assert!(line.contains("no catalogue is set up"), "{line}");
        assert_eq!(
            Summary::default().line(),
            "Nothing new was found for these games."
        );
    }

    #[test]
    fn each_checked_game_says_which_case_it_is() {
        let mut checks = CheckGames::default();
        let missing = PathBuf::from("/g/a.dsk");
        let none = PathBuf::from("/g/b.dsk");
        checks.summary = Some(Summary {
            per_game: vec![
                (
                    missing.clone(),
                    GameOutcome::Waiting("no catalogue is set up for its system".into()),
                ),
                (none.clone(), GameOutcome::NotInCatalogue),
            ],
            ..Default::default()
        });
        assert!(
            checks
                .outcome_of(&missing)
                .unwrap()
                .row_text()
                .contains("no catalogue is set up")
        );
        assert!(
            checks
                .outcome_of(&none)
                .unwrap()
                .row_text()
                .starts_with("Checked: no catalogue entry matches")
        );
        assert!(checks.outcome_of(Path::new("/g/other.dsk")).is_none());
    }

    #[test]
    fn wizzy_says_what_to_do() {
        let line = wizzy_line(32, Some("Dreamcast"));
        assert!(
            line.starts_with("These 32 Dreamcast games aren't checked"),
            "{line}"
        );
        assert!(line.contains("Check them now, then rename."), "{line}");
        assert!(wizzy_line(1, None).starts_with("This game isn't checked"));
    }
}
