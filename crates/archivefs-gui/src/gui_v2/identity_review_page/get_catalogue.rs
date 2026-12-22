//! The next step on Review identity for a game that was never compared with a
//! catalogue: get the catalogue where its provider allows a download, or open
//! the import for this game, then check this one game and show the answer on
//! the same page. The download, the import and the check are the existing
//! ones; Redump lists are never fetched.
use super::super::{
    App,
    dat_auto_update::{CatalogueRun, WAITS_FOR_PAGE, production_catalogues},
    game_dat_check::{self, Stage, Target},
    identity_review::{Review, ReviewState},
    library::Game,
};
use archivefs_core::dat::auto_catalogues::eligible_lists;
use archivefs_core::dat::catalogue_support::platform_catalogue_support;
use eframe::egui;
use std::collections::BTreeSet;
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Default)]
pub(in crate::gui_v2) struct State {
    fetching: Option<(i64, Receiver<CatalogueRun>)>,
    /// Downloaded for this game, and on its way into the catalogue list.
    entering: Option<i64>,
    /// What the last step for this game said when it could not finish.
    note: Option<(i64, String)>,
}

pub(in crate::gui_v2) fn get_label(platform: &str) -> String {
    format!("Get the {platform} catalogue and check this game")
}

pub(in crate::gui_v2) fn import_label(platform: &str) -> String {
    format!("Import a {platform} catalogue")
}

pub(in crate::gui_v2) const CHECK_NOW: &str = "Check this game now";

/// The provider whose list EmuWiz may download for this system, if any.
fn downloadable(platform: &str) -> Option<&'static str> {
    eligible_lists(&BTreeSet::from([platform.to_string()]))
        .first()
        .map(|(list, _)| list.folder.provider())
}

/// Why nothing was added, in one sentence.
fn failure(run: &CatalogueRun) -> String {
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

fn not_added(why: &str) -> String {
    format!("The catalogue was not added: {why}. Try again, or import one yourself.")
}

#[cfg(test)]
impl State {
    pub(in crate::gui_v2) fn working(&self) -> bool {
        self.fetching.is_some() || self.entering.is_some()
    }

    pub(in crate::gui_v2) fn said(&self, id: i64) -> Option<&str> {
        let (game, note) = self.note.as_ref()?;
        (*game == id).then_some(note.as_str())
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
        ui.add_space(8.0);
        if self.review.get_catalogue.works_for(id) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Getting the {platform} catalogue…"));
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
        if let Some((noted, note)) = &self.review.get_catalogue.note
            && *noted == id
        {
            ui.colored_label(crate::ui::theme::WARNING, note);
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
        if !missing {
            if bright(ui, CHECK_NOW.into()) {
                self.start_check_here(game);
            }
        } else if let Some(provider) = downloadable(platform) {
            if bright(ui, get_label(platform)) && !cfg!(test) {
                let platform = platform.to_string();
                self.start_get_catalogue(id, move || production_catalogues(Some(&platform)));
            }
            ui.small(format!(
                "Downloads the {provider} list from libretro-database (CC-BY-SA-4.0). Then only this game's file is read; it is never changed."
            ));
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
    }

    pub(in crate::gui_v2) fn start_get_catalogue(
        &mut self,
        id: i64,
        run: impl FnOnce() -> CatalogueRun + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        self.review.get_catalogue = State {
            fetching: Some((id, receiver)),
            entering: None,
            note: None,
        };
        super::super::backend::spawn_worker(move || {
            let _ = sender.send(run());
        });
    }

    fn start_check_here(&mut self, game: &Game) {
        self.review.get_catalogue.note = None;
        self.game_dat_check
            .check_by_itself(Target::of(game), game_dat_check::load_inputs);
    }

    /// The list this game's page asked for is in the catalogue list, or not:
    /// then the check it was asked for follows.
    pub(in crate::gui_v2) fn catalogue_entered(&mut self, id: i64, result: Result<(), String>) {
        self.review.get_catalogue.entering = None;
        match result {
            Ok(()) => {
                if let Some(game) = self.library.game(id).cloned() {
                    self.start_check_here(&game);
                }
            }
            Err(why) => self.review.get_catalogue.note = Some((id, not_added(&why))),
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
                run => self.review.get_catalogue.note = Some((id, failure(&run))),
            }
        }
        let Some(id) = self.game_dat_check.take_ended_by_itself() else {
            if self.game_dat_check.busy() {
                context.request_repaint_after(std::time::Duration::from_millis(200));
            }
            return;
        };
        self.review.get_catalogue.note = match &self.game_dat_check.stage {
            Stage::Failed(error) => Some((id, error.clone())),
            Stage::Choose => Some((
                id,
                "No catalogue that is ready covers this system, so nothing was checked.".into(),
            )),
            _ => None,
        };
        // The person asked for this system's catalogue and it proved itself
        // on this game: it is kept for the system, with all the refusals of
        // the ordinary assignment.
        if let Some((source, platform, _)) = self.game_dat_check.assignable.take() {
            let workflows = self.native_workflows.get_or_insert_with(|| {
                Box::new(super::super::native_workflows::NativeWorkflows::new(
                    context.clone(),
                ))
            });
            self.game_dat_check.assignment =
                Some(workflows.assign_catalogue_platform(&source, &platform));
        }
        // The page reads the answer that was just saved.
        self.review.invalidate();
    }
}

#[cfg(test)]
mod tests;
