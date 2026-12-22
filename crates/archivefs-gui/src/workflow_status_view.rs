//! Draws the one status of catalogues and identification. The catalogue page
//! and Activity both show exactly this, from the same facts.
use archivefs_core::dat::catalogue_overview::ProblemKind;
use archivefs_core::dat::workflow_status::{
    GameCounts, HoldReason, Step, SystemWithoutCatalogue, Work, WorkKind, WorkflowStatus,
};
use eframe::egui;

use crate::ui::components as widgets;

/// What automatic identification contributes to the status.
#[derive(Debug, Clone, Default)]
pub(crate) struct Identification {
    pub(crate) work: Option<Work>,
    pub(crate) hold: Option<HoldReason>,
    /// `None` until counted.
    pub(crate) games: Option<GameCounts>,
    pub(crate) systems_without_catalogue: Vec<SystemWithoutCatalogue>,
    pub(crate) unreadable: bool,
}

/// What the person asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ask {
    Step(Step),
    Cancel,
    Pause,
    /// Show this catalogue in the full list.
    FindCatalogue(String),
}

/// Which list under the status is open.
#[derive(Debug, Default)]
pub(crate) struct StatusUi {
    open: Option<Step>,
}

/// These open a list right here instead of leading elsewhere.
fn opens_here(step: &Step) -> bool {
    matches!(
        step,
        Step::ShowCatalogueProblems | Step::GetCatalogues | Step::ShowOldEntries
    )
}

pub(crate) fn show(
    ui: &mut egui::Ui,
    status: &WorkflowStatus,
    state: &mut StatusUi,
) -> Option<Ask> {
    let mut ask = None;
    widgets::full_width_card(ui, |ui| {
        ui.label(egui::RichText::new(&status.headline).size(20.0).strong());
        if let Some(work) = &status.work {
            if let Some(total) = work.total.filter(|total| *total > 0) {
                ui.add(egui::ProgressBar::new(work.done as f32 / total as f32));
            }
            if work.can_cancel && !work.stopping {
                let identifying = matches!(
                    work.kind,
                    WorkKind::IdentifyingGames | WorkKind::CheckingSavedResults
                );
                let (label, asked) = if identifying {
                    ("Pause", Ask::Pause)
                } else {
                    ("Cancel", Ask::Cancel)
                };
                if widgets::action_button(ui, label, widgets::ActionStyle::Secondary, true)
                    .clicked()
                {
                    ask = Some(asked);
                }
            }
        }
        ui.add_space(4.0);
        for line in status.count_lines() {
            ui.label(line);
        }
        if let Some(games) = status.games.as_ref().filter(|games| games.checked_now > 0) {
            ui.label(format!(
                "Since EmuWiz was opened: {} checked, {} newly verified.",
                games.checked_now, games.newly_verified
            ));
        }
        let next = status.next_step();
        for (index, need) in status.needs.iter().enumerate() {
            ui.push_id(("status-need", index), |ui| {
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    let open = state.open.as_ref() == Some(&need.step);
                    // One button stands out, the next thing that is needed.
                    let style = if next == Some(&need.step) {
                        widgets::ActionStyle::Primary
                    } else {
                        widgets::ActionStyle::Secondary
                    };
                    let label = if open {
                        "Close the list".to_string()
                    } else {
                        need.step.label()
                    };
                    ui.label(&need.sentence);
                    if widgets::action_button(ui, label, style, true).clicked() {
                        if opens_here(&need.step) {
                            state.open = (!open).then(|| need.step.clone());
                        } else {
                            ask = Some(Ask::Step(need.step.clone()));
                        }
                    }
                });
                if state.open.as_ref() == Some(&need.step)
                    && let Some(asked) = show_list(ui, status, &need.step)
                {
                    ask = Some(asked);
                }
            });
        }
    });
    ask
}

/// The list behind a step, drawn row by row as far as it can be seen.
fn show_list(ui: &mut egui::Ui, status: &WorkflowStatus, step: &Step) -> Option<Ask> {
    let catalogues = status.catalogues.as_ref();
    let mut ask = None;
    egui::ScrollArea::vertical()
        .id_salt("status-list")
        .max_height(280.0)
        .auto_shrink([false, true])
        .show(ui, |ui| match step {
            Step::ShowCatalogueProblems => {
                for problem in catalogues.iter().flat_map(|c| &c.problems) {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&problem.name);
                        ui.label(match problem.what {
                            ProblemKind::Missing => "Its file is not there.",
                            ProblemKind::Unusable => "Its file could not be read as a catalogue.",
                            ProblemKind::WrongSystem => {
                                "It names something else than the system set for it."
                            }
                        });
                        if ui.button("Open it").clicked() {
                            ask = Some(Ask::FindCatalogue(problem.name.clone()));
                        }
                    });
                }
            }
            Step::GetCatalogues => {
                for system in &status.systems_without_catalogue {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&system.system);
                        ui.label(if system.games == 1 {
                            "1 game".to_string()
                        } else {
                            format!("{} games", system.games)
                        });
                    });
                }
            }
            Step::ShowOldEntries => {
                for entry in catalogues.iter().flat_map(|c| &c.old_entries) {
                    ui.strong(&entry.name);
                    ui.label(format!(
                        "Its folder is no longer there: {}",
                        entry.missing_folder.display()
                    ))
                    .on_hover_text(entry.path.display().to_string());
                    if let Some(elsewhere) = &entry.elsewhere {
                        ui.label(format!("The same catalogue is {elsewhere}."));
                    }
                }
            }
            _ => {}
        });
    ask
}
