//! "Try it now": start a game from the row you are looking at, without leaving
//! the page, and say afterwards whether it really worked.
//!
//! This builds no launch route of its own. The window it opens is the game's
//! ordinary Launch page ([`App::launch`]): the same plan, the same list of
//! installed emulators and cores with the recommended one, the same readiness
//! reasons, Try anyway and Remember. What this adds is
//!
//! * one small control for any row ([`show`]), verified or not;
//! * the plain reason when the file is not at its place any more;
//! * "Did it work?", kept apart from catalogue verification and from the launch
//!   journal ([`archivefs_core::playability_record`]).
//!
//! A launch that starts never means "playable": only the person's answer is
//! recorded, with the emulator, core and version of that launch.

use super::App;
use archivefs_core::playability_record::{self, Playability, PlayabilityEntry};
use archivefs_core::save_continuity::session::{SessionRecord, read_recorded_sessions};
use eframe::egui;
use std::path::{Path, PathBuf};

/// What a row hands over. `verified` is for wording only: a launch result never
/// changes it.
#[derive(Debug, Clone, Copy)]
pub(super) struct TryItNow<'a> {
    pub(super) path: &'a Path,
    /// The recorded system, or the suspected one on a row that has none.
    pub(super) system: Option<&'a str>,
    pub(super) title: &'a str,
    pub(super) verified: bool,
    /// The library already knows the file is not at its place (its saved
    /// storage state); the row never touches the file system to find out.
    pub(super) file_gone: bool,
}

/// The one try that is open, if any: only one launch is active at a time.
#[derive(Debug)]
struct Open {
    path: PathBuf,
    title: String,
    verified: bool,
    opened_unix: i64,
    /// A launch was seen running since this window opened.
    saw_launch: bool,
    /// The launch this window's answer is about, once its emulator ended.
    session: Option<LaunchFacts>,
    said: Option<Result<String, String>>,
}

#[derive(Debug, Default)]
pub(super) struct TryItNowState {
    open: Option<Open>,
    /// The saved answers, read when a try opens or an answer is saved.
    answers: Vec<PlayabilityEntry>,
    answers_error: Option<String>,
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Why this row cannot be tried, in plain words. `None`: it can.
pub(super) fn why_not(game: &TryItNow<'_>) -> Option<&'static str> {
    game.file_gone.then_some(
        "The file is not at this place any more, so there is nothing to start. Search for games again or check that the drive is connected.",
    )
}

/// What a launch record says that an answer needs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LaunchFacts {
    session_id: String,
    path: Option<PathBuf>,
    requested_unix: i64,
    emulator: String,
    core: Option<String>,
    emulator_version: Option<String>,
}

impl From<&SessionRecord> for LaunchFacts {
    fn from(record: &SessionRecord) -> Self {
        Self {
            session_id: record.session_id.clone(),
            path: record.game.content_path.clone(),
            requested_unix: record.requested_unix,
            emulator: record.launch.emulator.clone(),
            core: record.launch.core.clone(),
            emulator_version: record.launch.emulator_version.clone(),
        }
    }
}

/// The newest launch of `path` made since `since_unix` (`sessions` newest first).
fn pick_session(sessions: &[LaunchFacts], path: &Path, since_unix: i64) -> Option<LaunchFacts> {
    sessions
        .iter()
        .filter(|one| one.path.as_deref() == Some(path))
        .find(|one| one.requested_unix + 5 >= since_unix)
        .cloned()
}

/// The answer to save for `outcome`, from the launch it is about.
fn answer(
    path: &Path,
    session: Option<&LaunchFacts>,
    outcome: Playability,
    at: i64,
) -> PlayabilityEntry {
    PlayabilityEntry {
        path: path.to_path_buf(),
        session_id: session.map(|one| one.session_id.clone()),
        emulator: session.map_or_else(|| "no emulator started".into(), |one| one.emulator.clone()),
        core: session.and_then(|one| one.core.clone()),
        emulator_version: session.and_then(|one| one.emulator_version.clone()),
        outcome,
        recorded_unix: at,
    }
}

/// The control in a row. Draw it inside the row frame; `state` is the same for
/// the whole list.
pub(super) fn show(ui: &mut egui::Ui, game: &TryItNow<'_>, state: &mut TryItNowState) {
    if let Some(reason) = why_not(game) {
        ui.label(egui::RichText::new(reason).weak());
        return;
    }
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Try it now")
            .on_hover_text(
                "Start this game here to see whether it runs. Nothing is renamed or changed.",
            )
            .clicked()
        {
            match playability_record::default_dir()
                .ok_or_else(|| "EmuWiz could not find where to keep answers".to_string())
                .and_then(|dir| playability_record::load(&dir))
            {
                Ok(answers) => {
                    state.answers = answers;
                    state.answers_error = None;
                }
                Err(error) => {
                    state.answers.clear();
                    state.answers_error = Some(error);
                }
            }
            state.open = Some(Open {
                path: game.path.to_path_buf(),
                title: game.title.to_string(),
                verified: game.verified,
                opened_unix: now_unix(),
                saw_launch: false,
                session: None,
                said: None,
            });
        }
        if let Some(last) = playability_record::latest_for(&state.answers, game.path) {
            ui.weak(format!(
                "Last try: {} with {}.",
                last.outcome.words(),
                last.emulator_words()
            ));
        }
    });
}

impl App {
    /// The "Try it now" window, drawn once per frame wherever the person is.
    pub(super) fn show_try_it_now(&mut self, ctx: &egui::Context) {
        let Some(open) = self.try_it_now.open.as_ref() else {
            return;
        };
        let (path, title, verified) = (open.path.clone(), open.title.clone(), open.verified);
        let active = self
            .native_workflows
            .as_ref()
            .is_some_and(|workflows| workflows.launch_active());
        let mut keep = true;
        let mut saved: Option<Playability> = None;
        let game_id = self
            .library
            .games
            .iter()
            .find(|game| game.archive.absolute_path == path)
            .map(|game| game.archive.id);
        egui::Window::new(format!("Try it now: {title}"))
            .id(egui::Id::new("try-it-now-window"))
            .open(&mut keep)
            .default_width(560.0)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.label("Start the game, then tell EmuWiz what you saw. Starting is not proof that a game plays.");
                if verified {
                    ui.weak("Verified means the file matches the catalogue. It does not promise that the game runs.");
                }
                ui.separator();
                match game_id {
                    Some(id) => self.launch(ui, id),
                    None => {
                        ui.label("This file is not in the current library, so EmuWiz cannot check it for launch here. Add its folder and search again.");
                    }
                }
                let Some(open) = self.try_it_now.open.as_ref() else {
                    return;
                };
                ui.separator();
                if open.saw_launch && !active {
                    ui.strong("Did it work?");
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Yes, it worked").clicked() {
                            saved = Some(Playability::Worked);
                        }
                        if ui.button("It had problems").clicked() {
                            saved = Some(Playability::HadProblems);
                        }
                        if ui.button("It did not start").clicked() {
                            saved = Some(Playability::DidNotStart);
                        }
                    });
                } else if active {
                    ui.weak("The game is running. Close it, then answer here.");
                }
                match &open.said {
                    Some(Ok(said)) => {
                        ui.label(said);
                    }
                    Some(Err(error)) => {
                        ui.colored_label(egui::Color32::from_rgb(230, 170, 60), error);
                    }
                    None => {}
                }
            });
        if let Some(open) = self.try_it_now.open.as_mut() {
            if active {
                open.saw_launch = true;
            } else if open.saw_launch && open.session.is_none() {
                // The emulator just ended: find the launch the answer is about.
                if let Ok(root) = archivefs_core::save_continuity::default_root() {
                    let sessions: Vec<LaunchFacts> = read_recorded_sessions(&root, 20)
                        .iter()
                        .map(LaunchFacts::from)
                        .collect();
                    open.session = pick_session(&sessions, &open.path, open.opened_unix);
                }
            }
        }
        if let Some(outcome) = saved
            && let Some(open) = self.try_it_now.open.as_mut()
        {
            let entry = answer(&open.path, open.session.as_ref(), outcome, now_unix());
            let words = format!("{} with {}", outcome.words(), entry.emulator_words());
            let result = playability_record::default_dir()
                .ok_or_else(|| "EmuWiz could not find where to keep answers".to_string())
                .and_then(|dir| playability_record::record(&dir, entry.clone()));
            open.said = Some(match result {
                Ok(()) => {
                    self.try_it_now.answers.retain(|one| {
                        entry.session_id.is_none() || one.session_id != entry.session_id
                    });
                    self.try_it_now.answers.push(entry);
                    Ok(format!(
                        "Saved: {words}. This is your answer only; the game's catalogue status is unchanged."
                    ))
                }
                Err(error) => Err(format!("Your answer could not be saved: {error}.")),
            });
        }
        if !keep {
            self.try_it_now.open = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(id: &str, path: &str, requested: i64, emulator: &str) -> LaunchFacts {
        LaunchFacts {
            session_id: id.into(),
            path: Some(PathBuf::from(path)),
            requested_unix: requested,
            emulator: emulator.into(),
            core: Some("core".into()),
            emulator_version: Some("1.2".into()),
        }
    }

    #[test]
    fn a_file_that_is_gone_gets_a_reason_and_no_launch() {
        let row = |file_gone| TryItNow {
            path: Path::new("/no/such/place/game.sfc"),
            system: None,
            title: "Game",
            verified: false,
            file_gone,
        };
        assert!(why_not(&row(true)).is_some());
        assert!(why_not(&row(false)).is_none());
    }

    #[test]
    fn the_launch_is_the_newest_one_of_this_game_since_the_window_opened() {
        let sessions = [
            facts("new", "/g/a.sfc", 200, "RetroArch"),
            facts("other", "/g/b.sfc", 190, "Dolphin"),
            facts("old", "/g/a.sfc", 50, "RetroArch"),
        ];
        let picked = pick_session(&sessions, Path::new("/g/a.sfc"), 150).unwrap();
        assert_eq!(picked.session_id, "new");
        assert!(pick_session(&sessions, Path::new("/g/a.sfc"), 300).is_none());
        assert!(pick_session(&sessions, Path::new("/g/c.sfc"), 0).is_none());
    }

    #[test]
    fn the_answer_names_the_emulator_core_and_version_of_that_launch() {
        let session = facts("s1", "/g/a.sfc", 200, "RetroArch");
        let entry = answer(
            Path::new("/g/a.sfc"),
            Some(&session),
            Playability::Worked,
            300,
        );
        assert_eq!(entry.emulator_words(), "RetroArch (core) 1.2");
        assert_eq!(entry.session_id.as_deref(), Some("s1"));
        let none = answer(Path::new("/g/a.sfc"), None, Playability::DidNotStart, 300);
        assert_eq!(none.emulator, "no emulator started");
        assert_eq!(none.outcome, Playability::DidNotStart);
    }
}
