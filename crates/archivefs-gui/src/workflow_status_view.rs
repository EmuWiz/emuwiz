//! Draws the one status of catalogues and identification. The catalogue page
//! and Activity both show exactly this, from the same facts.
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use archivefs_core::dat::catalogue_change::ChangeTally;
use archivefs_core::dat::catalogue_overview::ProblemKind;
use archivefs_core::dat::collection_counts::Buckets;
use archivefs_core::dat::workflow_status::{
    CountAt, GameCounts, GamePart, GameParts, HoldReason, Need, Step, SystemWithoutCatalogue,
    VerifiedNow, Work, WorkKind, WorkflowStatus, normal_list_from, number,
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
    /// `games` is the last known count; a newer one is on its way.
    pub(crate) updating: bool,
    /// How far that newer count is, once it runs.
    pub(crate) count_at: Option<CountAt>,
    /// The newer count waits until the running game has ended.
    pub(crate) waits_for_game: bool,
    /// `games` was counted before EmuWiz was started this time.
    pub(crate) last_known: bool,
    /// The catalogues changed since `systems_without_catalogue` was counted.
    pub(crate) lists_outdated: bool,
    /// The library was loaded again since then, or that was before this start.
    pub(crate) lists_last_known: bool,
    pub(crate) systems_without_catalogue: Vec<SystemWithoutCatalogue>,
    /// The parts of each system in the count of this run, once made. Without
    /// the systems that a list EmuWiz keeps up to date is used for.
    pub(crate) by_system: Option<Arc<BTreeMap<String, Buckets>>>,
    /// Every system of that count, as Identify Games shows it.
    pub(crate) tallies: Option<Arc<BTreeMap<String, crate::gui_v2::Tally>>>,
    pub(crate) unreadable: bool,
    pub(crate) change: Option<ChangeTally>,
    /// What the loaded library says about its verified games, as on Home.
    pub(crate) library: VerifiedNow,
}

/// What the person asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ask {
    Step(Step),
    Cancel,
    Pause,
    /// Show the catalogue with this id in the full list.
    FindCatalogue(String),
    /// Use this system for the catalogue set to the wrong one.
    UseSystem {
        id: String,
        system: String,
    },
    /// The file the person chose for this catalogue.
    FileChosen {
        id: String,
        path: PathBuf,
    },
    /// The folder the person chose for the one that is gone.
    FolderChosen {
        gone: PathBuf,
        chosen: PathBuf,
    },
    /// Put back what this removal took off the list.
    UndoRemoval(String),
    /// Stop using the pack that was just taken into use.
    UndoPack,
    /// Take back the systems that were set in one step just now.
    UndoNamedSystems,
}

/// Which list under the status is open.
#[derive(Debug, Default)]
pub(crate) struct StatusUi {
    pub(crate) open: Option<Step>,
    /// The list has changes that wait for Save: a button that saves the list
    /// itself cannot be pressed.
    pub(crate) unsaved: bool,
    /// The catalogues are being counted: the number on a button may be old.
    pub(crate) counting: bool,
    /// The page has its own button for updates, which also installs them.
    pub(crate) updates_on_page: bool,
    /// The old entries the person is asked about before they go.
    pub(crate) removing: Option<PathBuf>,
}

/// These open a list right here instead of leading elsewhere.
fn opens_here(step: &Step) -> bool {
    matches!(step, Step::ShowCatalogueProblems | Step::GetCatalogues)
}

/// Which part of the status a page shows here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusPart {
    /// All that is not under Details, in one card.
    Whole,
    /// The catalogue page has its catalogues between these two. An imported
    /// TOSEC pack is offered there, in the line of TOSEC.
    Top,
    Offers,
    Details,
    /// The same in Activity, away from the catalogue page.
    ActivityDetails,
}

/// The height of a button.
const HEADLINE_HEIGHT: f32 = 44.0;

pub(crate) fn show(
    ui: &mut egui::Ui,
    status: &WorkflowStatus,
    state: &mut StatusUi,
    part: StatusPart,
    library: VerifiedNow,
) -> Option<Ask> {
    let mut ask = None;
    widgets::full_width_card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            // As high with a button as without: nothing below moves away from
            // under the pointer when work starts or ends.
            ui.set_min_height(HEADLINE_HEIGHT);
            ui.label(egui::RichText::new(&status.headline).size(20.0).strong());
            let Some(work) = status
                .work
                .as_ref()
                .filter(|work| work.can_cancel && !work.stopping)
            else {
                return;
            };
            let identifying = matches!(
                work.kind,
                WorkKind::IdentifyingGames | WorkKind::CheckingSavedResults
            );
            let (label, asked) = if identifying {
                ("Pause", Ask::Pause)
            } else {
                ("Cancel", Ask::Cancel)
            };
            if widgets::action_button(ui, label, widgets::ActionStyle::Secondary, true).clicked() {
                ask = Some(asked);
            }
        });
        // No bar: how far the work is stands in the sentence above.
        ui.label(egui::RichText::new(status.verified_line(library)).size(18.0));
        // Where the number comes from, said once under it. It is the number the
        // line above already holds; EmuWiz keeps more records than games.
        if let Some(games) = status
            .games
            .as_ref()
            .filter(|games| games.games > 0 && !status.games_updating)
        {
            ui.label(
                egui::RichText::new(format!(
                    "{} is the number of games in your library now. EmuWiz keeps more records than that (missing games, older versions, removed folders): Game Library \u{203a} How your library adds up counts every one.",
                    number(games.games)
                ))
                .size(13.0),
            );
        }
        // Why identification waits is the headline already: its button only.
        let said = |need: &&(usize, &Need)| status.headline.contains(&need.1.sentence);
        let needs: Vec<(usize, &Need)> = status
            .needs
            .iter()
            .enumerate()
            .filter(|(_, need)| !need.in_details())
            .collect();
        let next = status.next_step();
        let mut draw = |ui: &mut egui::Ui, (index, need): &(usize, &Need), said: bool| {
            ui.push_id(("status-need", *index), |ui| {
                if let Some(asked) = show_need(ui, status, state, need, next, said) {
                    ask = Some(asked);
                }
            });
        };
        for need in needs.iter().filter(said) {
            draw(ui, need, true);
        }
        // What needs the person comes first, before any number.
        for need in needs.iter().filter(|need| need.1.needed && !said(need)) {
            draw(ui, need, false);
        }
        // One press puts these to use, so on the catalogue page they are not
        // left below everything else.
        // They are offers, not counted in "N things need you", so they say so:
        // the number in the headline equals the lines above this one.
        if part == StatusPart::Top {
            let mut said_also = false;
            for need in needs
                .iter()
                .filter(|need| takes_into_use(&need.1.step) && !said(need))
            {
                if !need.1.needed && !said_also {
                    ui.weak("You can also");
                    said_also = true;
                }
                draw(ui, need, false);
            }
        }
        // Bad news is never left to a closed section.
        if status.change.is_some_and(|change| change.lost > 0)
            && let Some(line) = status.change_line()
        {
            ui.label(line);
        }
        if part == StatusPart::Whole && !offers(status, part).is_empty() {
            ui.separator();
            ask = ask.take().or(show_offers(ui, status, state, part));
        }
    });
    ask
}

/// What the person can do, though everything works without it.
fn offers(status: &WorkflowStatus, part: StatusPart) -> Vec<(usize, &Need)> {
    let needs = status.needs.iter().enumerate();
    needs
        .filter(|(_, need)| !need.needed && !need.in_details())
        .filter(|(_, need)| !status.headline.contains(&need.sentence))
        .filter(|(_, need)| {
            part == StatusPart::Whole
                || !(matches!(need.step, Step::UseImported { .. }) || takes_into_use(&need.step))
        })
        .collect()
}

/// Catalogues that are in the list already and only wait for a system.
fn takes_into_use(step: &Step) -> bool {
    matches!(
        step,
        Step::SetSystems { .. } | Step::ChooseSystems | Step::UseForNamedSystems { .. }
    )
}

pub(crate) fn show_offers(
    ui: &mut egui::Ui,
    status: &WorkflowStatus,
    state: &mut StatusUi,
    part: StatusPart,
) -> Option<Ask> {
    let offers = offers(status, part);
    if offers.is_empty() {
        return None;
    }
    let mut ask = None;
    ui.weak("You can also");
    for (index, need) in offers {
        ui.push_id(("status-need", index), |ui| {
            ask = ask
                .take()
                .or(show_need(ui, status, state, need, None, false));
        });
    }
    ask
}

/// The numbers behind the one sentence at the top.
fn show_numbers(ui: &mut egui::Ui, status: &WorkflowStatus) -> Option<Ask> {
    let [catalogues, _] = status.count_lines();
    if let Some(parts) = status.game_parts() {
        show_parts(ui, &parts);
    }
    // All that check no game are counted in this line; those without a system
    // are the ones that wait for it and the ones no game needs.
    let mut ask = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(catalogues);
        if status
            .needs
            .iter()
            .any(|need| need.step == Step::ShowUnused)
            && widgets::action_button(
                ui,
                "Show those without a system",
                widgets::ActionStyle::Secondary,
                true,
            )
            .clicked()
        {
            ask = Some(Ask::Step(Step::ShowUnused));
        }
    });
    if let Some(line) = status.change_line() {
        ui.label(line);
    }
    if let Some(games) = status.games.as_ref().filter(|games| games.checked_now > 0) {
        ui.label(format!(
            "Since EmuWiz was opened: {} checked, {} of them verified.",
            games.checked_now, games.verified_now
        ));
    }
    ask
}

/// All games, and next to it the parts they are made of.
fn show_parts(ui: &mut egui::Ui, parts: &GameParts) {
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(&parts.all).size(18.0).strong());
        if !parts.note.is_empty() {
            ui.weak(&parts.note);
        }
    });
    // All as wide as the widest needs: one that is given what is left of a
    // row breaks its words into single letters.
    const MARGIN: egui::Margin = egui::Margin::symmetric(14, 8);
    const GAP: f32 = 10.0;
    let body = egui::TextStyle::Body.resolve(ui.style());
    let large = egui::FontId::proportional(20.0);
    let measure = |text: &str, font: &egui::FontId| {
        let color = egui::Color32::PLACEHOLDER;
        let laid_out = ui
            .painter()
            .layout_no_wrap(text.to_string(), font.clone(), color);
        laid_out.size().x.ceil() + 1.0
    };
    let widest = parts.parts.iter().fold(0.0_f32, |widest, part| {
        widest
            .max(measure(&part.games, &large))
            .max(measure(part.what, &body))
            .max(part.short.as_ref().map_or(0.0, |it| measure(it, &body)))
    });
    let whole = widest + MARGIN.sum().x + 2.0;
    let in_a_row = (((ui.available_width() + GAP) / (whole + GAP)) as usize).max(1);
    for row in parts.parts.chunks(in_a_row) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for part in row {
                show_part(ui, part, widest, MARGIN);
            }
        });
    }
    ui.add_space(4.0);
}

fn show_part(ui: &mut egui::Ui, part: &GamePart, width: f32, margin: egui::Margin) {
    let tone = match part.what {
        "Verified" => widgets::StatusTone::Success,
        "For you to choose" => widgets::StatusTone::Warning,
        _ => widgets::StatusTone::Pending,
    };
    egui::Frame::new()
        .stroke(egui::Stroke::new(1.0_f32, tone.color(ui)))
        .corner_radius(8)
        .inner_margin(margin)
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.set_width(width);
                ui.label(egui::RichText::new(&part.games).size(20.0).strong());
                ui.label(part.what);
                // Also without words, so that all are equally high.
                ui.weak(part.short.as_deref().unwrap_or_default());
            });
        })
        .response
        .on_hover_text(&part.why);
}

/// The numbers, and what nobody has to do anything about, at the top of
/// Details.
pub(crate) fn show_details(
    ui: &mut egui::Ui,
    status: &WorkflowStatus,
    state: &mut StatusUi,
) -> Option<Ask> {
    let mut ask = show_numbers(ui, status);
    for (index, need) in status.needs.iter().enumerate() {
        if !need.in_details() || need.step == Step::ShowUnused {
            continue;
        }
        if need.step == Step::CheckForUpdates && state.updates_on_page {
            ui.label(&need.sentence);
            continue;
        }
        ui.push_id(("status-detail", index), |ui| {
            ui.separator();
            if let Some(asked) = show_need(ui, status, state, need, None, false) {
                ask = Some(asked);
            }
        });
    }
    ui.separator();
    ask
}

/// What follows when catalogues are taken into use, as identification is now.
fn then_checked(hold: Option<&HoldReason>) -> &'static str {
    match hold {
        Some(HoldReason::SwitchedOff) => {
            "The games of these systems are checked with them when you ask, because automatic identification is switched off."
        }
        Some(HoldReason::PausedByYou) => {
            "The games of these systems are checked with them once you resume identification."
        }
        // It carries on by itself.
        Some(
            HoldReason::GameRunning { .. }
            | HoldReason::OtherLibraryWork
            | HoldReason::TriesAgain { .. },
        )
        | None => "EmuWiz then checks the games of these systems with them by itself.",
    }
}

/// One need with its buttons, and its list while that is open.
fn show_need(
    ui: &mut egui::Ui,
    status: &WorkflowStatus,
    state: &mut StatusUi,
    need: &Need,
    next: Option<&Step>,
    said: bool,
) -> Option<Ask> {
    let mut ask = None;
    ui.horizontal_wrapped(|ui| {
        if !said {
            ui.label(&need.sentence);
        }
        for step in std::iter::once(&need.step).chain(&need.or) {
            let open = state.open.as_ref() == Some(step);
            // One button stands out, the next thing that is needed.
            let style = if next == Some(step) {
                widgets::ActionStyle::Primary
            } else {
                widgets::ActionStyle::Secondary
            };
            let label = if open {
                "Close the list".to_string()
            } else {
                step.label()
            };
            let can = !((state.unsaved || state.counting)
                && matches!(step, Step::UseForNamedSystems { .. }));
            let clicked = widgets::action_button(ui, label, style, can)
                .on_disabled_hover_text(if state.unsaved {
                    "Save or discard the other changes first."
                } else {
                    "EmuWiz is counting your catalogues again."
                })
                .clicked();
            match step {
                Step::FindFile { id, name } => {
                    if let Some(path) = crate::ui::picker::Dialog::new()
                        .set_title(format!("Choose the file of {name}"))
                        .of(id)
                        .pick_file_if(ui.ctx(), clicked)
                    {
                        ask = Some(Ask::FileChosen {
                            id: id.clone(),
                            path,
                        });
                    }
                }
                Step::ChooseFolderAgain { folder } => {
                    if let Some(chosen) = crate::ui::picker::Dialog::new()
                        .set_title("Choose where this folder is now")
                        .of(folder)
                        .pick_folder_if(ui.ctx(), clicked)
                    {
                        ask = Some(Ask::FolderChosen {
                            gone: folder.clone(),
                            chosen,
                        });
                    }
                }
                Step::RemoveOldEntries { folder, .. } if clicked => {
                    state.removing = Some(folder.clone());
                }
                _ if clicked && opens_here(step) => {
                    state.open = (!open).then(|| step.clone());
                }
                _ if clicked => ask = Some(Ask::Step(step.clone())),
                _ => {}
            }
        }
    });
    if matches!(need.step, Step::UseForNamedSystems { .. }) {
        ui.weak(format!(
            "They mostly name updates, demos or rare discs, so they verify few ordinary games. Each is used for the system it names; \u{201c}Review these lists\u{201d} shows which. {} No game is moved, renamed or changed, and Undo takes it back.",
            then_checked(status.hold.as_ref())
        ));
    }
    if let Step::RemoveOldEntries { folder, .. } = &need.step
        && state.removing.as_ref() == Some(folder)
    {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                "Only the list changes; no file is touched. You can put them back later in History & Undo.",
            );
            if widgets::action_button(ui, "Remove", widgets::ActionStyle::Secondary, true).clicked()
            {
                state.removing = None;
                ask = Some(Ask::Step(need.step.clone()));
            }
            if widgets::action_button(ui, "Keep", widgets::ActionStyle::Quiet, true).clicked() {
                state.removing = None;
            }
        });
    }
    if state.open.as_ref() == Some(&need.step)
        && let Some(asked) = show_list(ui, status, &need.step)
    {
        ask = Some(asked);
    }
    ask
}

/// What the last change of the list did, with the way back.
pub(crate) fn show_way_back(
    ui: &mut egui::Ui,
    said: Option<&str>,
    removed: Option<(String, usize)>,
    undo: Option<Ask>,
    outcome: Option<&str>,
) -> Option<Ask> {
    let mut ask = None;
    if said.is_none() && removed.is_none() {
        return None;
    }
    ui.horizontal_wrapped(|ui| {
        if let Some(said) = said {
            ui.label(said);
        }
        if undo.is_some()
            && widgets::action_button(ui, "Undo", widgets::ActionStyle::Secondary, true).clicked()
        {
            ask = undo;
        }
        if let Some((batch, removed)) = removed {
            ui.label(if removed == 1 {
                "1 catalogue was taken off the list. No file was touched.".to_string()
            } else {
                format!("{removed} catalogues were taken off the list. No file was touched.")
            });
            if widgets::action_button(ui, "Undo", widgets::ActionStyle::Secondary, true).clicked() {
                ask = Some(Ask::UndoRemoval(batch));
            }
        }
    });
    if let Some(outcome) = outcome {
        ui.label(outcome);
    }
    ask
}

/// Which catalogues of a pack were not added, and why.
pub(crate) fn show_not_added(ui: &mut egui::Ui, not_added: &[String]) {
    if not_added.is_empty() {
        return;
    }
    let row = ui.text_style_height(&egui::TextStyle::Body);
    egui::CollapsingHeader::new("Show the catalogues that were not added")
        .id_salt("pack-not-added")
        .show(ui, |ui| {
            egui::ScrollArea::both()
                .id_salt("pack-not-added-list")
                .max_height(200.0)
                .min_scrolled_height(200.0)
                .show_rows(ui, row, not_added.len(), |ui, rows| {
                    for line in &not_added[rows] {
                        ui.add(egui::Label::new(line).extend());
                    }
                });
        });
}

/// Where the normal game list of a system comes from.
fn show_way_to_a_list(ui: &mut egui::Ui, system: &SystemWithoutCatalogue) {
    if system.has_normal_list {
        ui.label("The game list in use does not name this kind of file.");
        return;
    }
    let Some((who, link)) = normal_list_from(&system.system) else {
        ui.label("EmuWiz does not know who publishes a normal game list for it.");
        return;
    };
    ui.label(format!("Its normal game list comes from {who}."));
    if ui
        .push_id(("list-for", &system.system), |ui| {
            ui.button("Open its download page")
        })
        .inner
        .clicked()
    {
        ui.ctx().open_url(egui::OpenUrl::new_tab(link));
    }
}

/// The list behind a step, drawn row by row as far as it can be seen.
fn show_list(ui: &mut egui::Ui, status: &WorkflowStatus, step: &Step) -> Option<Ask> {
    let catalogues = status.catalogues.as_ref();
    let mut ask = None;
    egui::ScrollArea::vertical()
        .id_salt("status-list")
        .max_height(280.0)
        // Without it the list is a strip of two lines, its buttons out of sight.
        .min_scrolled_height(280.0)
        .auto_shrink([false, true])
        .show(ui, |ui| match step {
            Step::ShowCatalogueProblems => {
                for problem in catalogues.iter().flat_map(|c| &c.problems) {
                    ui.horizontal_wrapped(|ui| {
                        // The file's place is on hover: a long path in the line
                        // ran across the page and showed private folders.
                        ui.strong(&problem.name)
                            .on_hover_text(problem.path.display().to_string());
                        ui.label(match problem.what {
                            ProblemKind::Missing => "Its file is not there.",
                            ProblemKind::Unusable => "Its file could not be read as a catalogue.",
                            ProblemKind::WrongSystem => {
                                "It names something else than the system set for it."
                            }
                        });
                        if problem.what == ProblemKind::Missing {
                            let clicked = ui.button("Find the file").clicked();
                            if let Some(path) = crate::ui::picker::Dialog::new()
                                .set_title(format!("Choose the file of {}", problem.name))
                                .of(&problem.id)
                                .pick_file_if(ui.ctx(), clicked)
                            {
                                ask = Some(Ask::FileChosen {
                                    id: problem.id.clone(),
                                    path,
                                });
                            }
                        } else {
                            if let Some(system) = &problem.names_system
                                && ui.button(format!("Use {system}")).clicked()
                            {
                                ask = Some(Ask::UseSystem {
                                    id: problem.id.clone(),
                                    system: system.clone(),
                                });
                            }
                            if ui.button("Open it").clicked() {
                                ask = Some(Ask::FindCatalogue(problem.id.clone()));
                            }
                        }
                    });
                }
            }
            Step::GetCatalogues => {
                for (index, system) in status.systems_without_catalogue.iter().enumerate() {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&system.system);
                        ui.label(if system.games == 1 {
                            "1 game".to_string()
                        } else {
                            format!("{} games", number(system.games))
                        });
                        let Some(step) = status.pack_for(&system.system) else {
                            show_way_to_a_list(ui, system);
                            return;
                        };
                        ui.label("The TOSEC pack that is ready has more catalogues for it.");
                        let used = ui
                            .push_id(("pack-for", index), |ui| ui.button(step.label()))
                            .inner;
                        if used.clicked() {
                            ask = Some(Ask::Step(step));
                        }
                    });
                }
                ui.label("When you have a list, \u{201c}Add catalogues\u{2026}\u{201d} on the DAT Catalogues page takes it. The games can be played without it; they are only not verified.");
            }
            _ => {}
        });
    ask
}
