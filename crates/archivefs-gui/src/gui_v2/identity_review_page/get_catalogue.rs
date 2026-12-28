//! The next step on Review identity for a game that was never compared with a
//! catalogue: get the catalogue where its provider allows a download, or open
//! the import for this game, then check this one game and show the answer on
//! the same page. The download, the import and the check are the existing
//! ones; Redump lists come only through the libretro mirror (never redump.org).
use super::super::{
    App,
    dat_auto_update::{CatalogueRun, WAITS_FOR_PAGE, production_catalogues},
    game_dat_check::{self, Finding, NotUsed, Stage, Target, Unused},
    identity_review::{Review, ReviewState},
    library::Game,
};
use archivefs_core::dat::auto_catalogues::eligible_lists;
use archivefs_core::dat::catalogue_support::platform_catalogue_support;
use archivefs_core::dat::library_verification::EXACT_NOT_WHOLE;
use eframe::egui;
use std::collections::BTreeSet;
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Default)]
pub(in crate::gui_v2) struct State {
    fetching: Option<(i64, Receiver<CatalogueRun>)>,
    /// Downloaded for this game, and on its way into the catalogue list.
    entering: Option<i64>,
    /// What the last step for this game said when it could not finish.
    note: Option<Said<String>>,
    /// The game whose check found no ready catalogue for its system. Before
    /// that a list of any other system can make this one look prepared.
    uncovered: Option<Said<Uncovered>>,
    /// The game whose list turned out to be in the catalogue list already.
    in_list_before: Option<i64>,
    /// The game whose list was downloaded before, but whose file is gone.
    file_gone: Option<Said<()>>,
}

/// Something said about a game as the system it had then: once it is moved to
/// another system, that no longer holds.
struct Said<T> {
    game: i64,
    platform: String,
    what: T,
}

impl<T> Said<T> {
    fn holds_for(&self, target: &Target) -> bool {
        self.game == target.archive_id && self.platform == target.platform
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Uncovered {
    /// There is no list of this system: one can be got.
    NoList,
    /// There is one that is not used; that is changed in DAT Catalogues.
    /// Another one can be got where that would be a different list.
    ListNotUsed { get_another: bool },
}

/// Whether a list that was asked for is new in the catalogue list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::gui_v2) enum InList {
    New,
    Before,
}

pub(in crate::gui_v2) fn get_label(platform: &str) -> String {
    let platform = archivefs_core::platform::display_name_for(platform);
    format!("Get the {platform} catalogue and check this game")
}

pub(in crate::gui_v2) fn import_label(platform: &str) -> String {
    let platform = archivefs_core::platform::display_name_for(platform);
    format!("Import a {platform} catalogue")
}

pub(in crate::gui_v2) const CHECK_NOW: &str = "Check this game now";

const OPEN_CATALOGUES: &str = "Open DAT Catalogues";

const NOT_COVERED: &str = "No catalogue that is ready covers this system, so nothing was checked.";

const CANNOT_BE_USED: &str = "The catalogue for this system is already in your list, but it cannot be used as it is, so nothing was checked. Look at it in DAT Catalogues.";

fn unused_note(unused: &Unused) -> String {
    let name = &unused.name;
    match &unused.why {
        NotUsed::SwitchedOff => format!(
            "“{name}” covers this system but is switched off, so nothing was checked. Switch it on in DAT Catalogues to use it."
        ),
        NotUsed::OtherSystem(system) => format!(
            "“{name}” covers this system and is already installed, but it is set to {system}, so nothing was checked. Change its system in DAT Catalogues to use it."
        ),
    }
}

const OTHER_CHECK_RUNS: &str =
    "Another game is being checked, so this one was not. Try again when that check has finished.";

/// What the check alone can tell: its answer is not a saved result the page
/// shows by itself.
fn unsaved_answer(finished: &game_dat_check::Finished) -> Option<String> {
    let because = match &finished.finding {
        Finding::NotChecked(reason) if reason == EXACT_NOT_WHOLE => {
            return Some(format!("{reason}."));
        }
        Finding::NotChecked(reason) => {
            return Some(format!("This game could not be checked: {reason}."));
        }
        _ if finished.totals.saved > 0 => return None,
        Finding::Verified => return None,
        Finding::NoMatch => "This game is not in the catalogue",
        Finding::Ambiguous => "The catalogue lists this file more than once",
    };
    Some(match &finished.totals.save_withheld {
        Some(why) => format!("{because}. {why}"),
        None => format!("{because}."),
    })
}

/// The provider whose list EmuWiz may download for this system, if any.
fn downloadable(platform: &str) -> Option<&'static str> {
    eligible_lists(&BTreeSet::from([platform.to_string()]))
        .first()
        .map(|(list, _)| list.folder.provider())
}

/// Why nothing was added.
pub(in crate::gui_v2) fn failure(run: &CatalogueRun) -> String {
    if let Ok(report) = run
        && let Some(label) = report.gone.first()
    {
        return format!(
            "EmuWiz downloaded the {label} catalogue before, but that file is no longer on this computer. Import the catalogue yourself instead."
        );
    }
    let why = match run {
        Err(error) => error.clone(),
        Ok(report) => match (report.declined.first(), report.problems.first()) {
            (Some((label, why)), _) => format!("the {label} list does not fit: {why}"),
            (None, Some(problem)) => problem.clone(),
            (None, None) => "no list was found".into(),
        },
    };
    not_added(&why)
}

pub(in crate::gui_v2) fn not_added(why: &str) -> String {
    format!("The catalogue was not added: {why}. Try again, or import one yourself.")
}

#[cfg(test)]
impl State {
    pub(in crate::gui_v2) fn working(&self) -> bool {
        self.fetching.is_some() || self.entering.is_some()
    }

    pub(in crate::gui_v2) fn said(&self, id: i64) -> Option<&str> {
        let note = self.note.as_ref()?;
        (note.game == id).then_some(note.what.as_str())
    }
}

impl State {
    /// The game whose list is on its way into the catalogue list.
    pub(in crate::gui_v2) fn entering(&self) -> Option<i64> {
        self.entering
    }

    fn works_for(&self, id: i64) -> bool {
        self.entering == Some(id) || matches!(&self.fetching, Some((busy, _)) if *busy == id)
    }
}

impl App {
    pub(super) fn show_catalogue_step(&mut self, ui: &mut egui::Ui, game: &Game, review: &Review) {
        let id = game.archive.id;
        let missing = match &review.state {
            ReviewState::NoData {
                reference_source_exists,
            } if *reference_source_exists => true,
            ReviewState::NotCompared => false,
            _ => return,
        };
        let Some(platform) = archivefs_core::canonical_platform_for_alias(&game.platform) else {
            return;
        };
        let target = Target::of(game);
        let uncovered = match &self.review.get_catalogue.uncovered {
            Some(found) if found.holds_for(&target) => Some(found.what),
            _ => None,
        };
        ui.add_space(8.0);
        if self.review.get_catalogue.works_for(id) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!(
                    "Getting the {} catalogue…",
                    archivefs_core::platform::display_name_for(platform)
                ));
            });
            if self.review.get_catalogue.entering.is_some() && !self.catalogue_page_is_free() {
                ui.label(WAITS_FOR_PAGE);
            }
            return;
        }
        if self.game_dat_check.checks_by_itself(id) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(match &self.game_dat_check.stage {
                    Stage::Running(progress) => format!("Checking this game… {progress}"),
                    _ => "Checking this game…".to_string(),
                });
                if ui.button("Cancel check").clicked() {
                    self.game_dat_check.cancel();
                }
            });
            return;
        }
        if let Some(note) = &self.review.get_catalogue.note
            && note.holds_for(&target)
        {
            ui.colored_label(crate::ui::theme::WARNING, &note.what);
        }
        // One step at a time: another game's download or check ends first.
        let free = self.review.get_catalogue.fetching.is_none()
            && self.review.get_catalogue.entering.is_none()
            && !matches!(self.game_dat_check.stage, Stage::Running(_));
        let bright = |ui: &mut egui::Ui, text: String| {
            ui.add_enabled(
                free,
                egui::Button::new(egui::RichText::new(text).strong())
                    .fill(crate::ui::theme::primary_action_fill(ui))
                    .min_size(egui::vec2(180.0, 44.0)),
            )
            .clicked()
        };
        let file_gone =
            matches!(&self.review.get_catalogue.file_gone, Some(gone) if gone.holds_for(&target));
        let provider = downloadable(platform);
        let terms = |ui: &mut egui::Ui, provider: &str| {
            ui.small(format!(
                "Downloads the {provider} list from libretro-database (CC-BY-SA-4.0). Then only this game's file is read; it is never changed. If the list verifies it, EmuWiz uses it for {platform} from now on."
            ));
        };
        let mut get = false;
        if let Some(Uncovered::ListNotUsed { get_another }) = uncovered {
            if bright(ui, OPEN_CATALOGUES.into()) {
                self.open_identification_data(id, &game.platform);
            }
            if let Some(provider) = provider.filter(|_| get_another && !file_gone) {
                let button = egui::Button::new(get_label(platform));
                get = ui.add_enabled(free, button).clicked();
                terms(ui, provider);
            }
        } else if !missing && uncovered.is_none() {
            if bright(ui, CHECK_NOW.into()) {
                self.start_check_here(game);
            }
            ui.small(format!(
                "Only this game's file is read; it is never changed. If a catalogue verifies it and names {platform} itself, EmuWiz uses it for {platform} from now on, unless you took it off that system before."
            ));
        } else if let Some(provider) = provider {
            if !file_gone {
                get = bright(ui, get_label(platform));
                terms(ui, provider);
            }
            if ui.button(import_label(platform)).clicked() {
                self.open_identification_data(id, &game.platform);
            }
        } else {
            let support =
                platform_catalogue_support(platform, &Default::default(), &BTreeSet::new());
            ui.label(&support.explanation);
            if bright(ui, import_label(platform)) {
                self.open_identification_data(id, &game.platform);
            }
            if let Some(link) = support.source_link {
                ui.hyperlink_to("Open the provider's download page", link);
            }
        }
        if get && !cfg!(test) {
            let platform = platform.to_string();
            self.start_get_catalogue(id, move || production_catalogues(Some(&platform)));
        }
        // A catalogue may have been added or changed since.
        if uncovered.is_some() && ui.add_enabled(free, egui::Button::new(CHECK_NOW)).clicked() {
            self.start_check_here(game);
        }
    }

    pub(in crate::gui_v2) fn start_get_catalogue(
        &mut self,
        id: i64,
        run: impl FnOnce() -> CatalogueRun + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        let state = &mut self.review.get_catalogue;
        state.fetching = Some((id, receiver));
        state.entering = None;
        state.note = None;
        super::super::backend::spawn_worker(move || {
            let _ = sender.send(run());
        });
    }

    fn start_check_here(&mut self, game: &Game) {
        self.review.get_catalogue.note = None;
        self.review.get_catalogue.uncovered = None;
        self.review.get_catalogue.in_list_before = None;
        let started = self
            .game_dat_check
            .check_by_itself(Target::of(game), game_dat_check::load_inputs);
        if !started {
            self.say_about(game.archive.id, OTHER_CHECK_RUNS.into());
        }
    }

    fn say_about(&mut self, id: i64, what: String) {
        self.review.get_catalogue.note = Some(self.said_now(id, what));
    }

    /// `what`, about game `id` as the system it has now.
    fn said_now<T>(&self, id: i64, what: T) -> Said<T> {
        let platform = self
            .library
            .game(id)
            .map(|game| Target::of(game).platform)
            .unwrap_or_default();
        Said {
            game: id,
            platform,
            what,
        }
    }

    /// The list this game's page asked for is in the catalogue list, or not:
    /// then the check it was asked for follows.
    pub(in crate::gui_v2) fn catalogue_entered(&mut self, id: i64, result: Result<InList, String>) {
        self.review.get_catalogue.entering = None;
        match result {
            Ok(added) => {
                if let Some(game) = self.library.game(id).cloned() {
                    self.start_check_here(&game);
                    if added == InList::Before {
                        self.review.get_catalogue.in_list_before = Some(id);
                    }
                }
            }
            Err(why) => self.say_about(id, not_added(&why)),
        }
    }

    /// Every frame, whatever page is open: a finished download goes into the
    /// catalogue list.
    pub(in crate::gui_v2) fn poll_get_catalogue(&mut self, context: &egui::Context) {
        if let Some((id, receiver)) = &self.review.get_catalogue.fetching {
            let id = *id;
            let run = match receiver.try_recv() {
                Ok(run) => run,
                Err(TryRecvError::Empty) => {
                    context.request_repaint_after(std::time::Duration::from_millis(200));
                    return;
                }
                Err(TryRecvError::Disconnected) => Err("the download stopped unexpectedly".into()),
            };
            self.review.get_catalogue.fetching = None;
            match run {
                Ok(report) if !report.added.is_empty() => {
                    self.review.get_catalogue.entering = Some(id);
                    self.enter_catalogues_for_game(id, report.added);
                    context.request_repaint();
                }
                run => {
                    if matches!(&run, Ok(report) if !report.gone.is_empty()) {
                        self.review.get_catalogue.file_gone = Some(self.said_now(id, ()));
                    }
                    self.say_about(id, failure(&run));
                }
            }
        }
        let Some(id) = self.game_dat_check.take_ended_by_itself() else {
            if self.game_dat_check.busy() {
                context.request_repaint_after(std::time::Duration::from_millis(200));
            }
            return;
        };
        let system = self
            .game_dat_check
            .target
            .as_ref()
            .map(|target| target.platform.clone())
            .unwrap_or_default();
        let about = |what: String| Said {
            game: id,
            platform: system.clone(),
            what,
        };
        let state = &mut self.review.get_catalogue;
        let was_in_list = state.in_list_before.take_if(|game| *game == id).is_some();
        let said = match &self.game_dat_check.stage {
            Stage::Failed(error) => Some(about(error.clone())),
            Stage::Choose => {
                let (what, text) = match &self.game_dat_check.unused {
                    Some(unused) => (
                        Uncovered::ListNotUsed {
                            get_another: !unused.downloaded && !was_in_list,
                        },
                        unused_note(unused),
                    ),
                    None if was_in_list => (
                        Uncovered::ListNotUsed { get_another: false },
                        CANNOT_BE_USED.into(),
                    ),
                    None => (Uncovered::NoList, NOT_COVERED.into()),
                };
                state.uncovered = Some(Said {
                    game: id,
                    platform: system.clone(),
                    what,
                });
                Some(about(text))
            }
            Stage::Finished(finished) => unsaved_answer(finished).map(about),
            _ => None,
        };
        // What was said about another game stays until that game is checked.
        if said.is_some() || matches!(&state.note, Some(note) if note.game == id) {
            state.note = said;
        }
        // The person asked for this system's catalogue and it proved itself
        // on this game: a worker saves the system its header names, as EmuWiz's
        // own finding. Where the person took that system off before, the
        // game's check page still asks.
        if let Some((source, platform, name)) = self.game_dat_check.assignable.clone() {
            self.use_catalogue_for(source, platform, name);
            context.request_repaint();
        }
        // The page reads the answer that was just saved.
        self.review.invalidate();
    }
}

#[cfg(test)]
mod tests;
