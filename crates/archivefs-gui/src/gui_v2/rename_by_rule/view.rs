//! How the one Rename Games page is drawn: the names to use, the filters, the
//! table of current and proposed names, one Rename button and one Undo, and
//! Mr Wizzy's advice from the real counts. Drawing only: nothing here reads a
//! file, and the workers are started by the caller.
use archivefs_core::dat::rom_organisation::name_sources::{
    CandidateName, CandidateStatus, NameSource, RuleRow,
};
use archivefs_core::plain_reason::{Reason, ReasonAction};
use archivefs_core::platform::display_name_for;
use eframe::egui;
use std::rc::Rc;

use super::permissions;
use super::{
    CardActions, CoverPainter, LIST_MIN_HEIGHT, RowFilter, RuleKind, RuleState, from_catalogue,
    keeps_name, list_height, needs_review, preview_details, unchanged,
};
use crate::ui::neon;
use crate::ui::page_kit::{self, Chip};
use crate::ui::theme::blue;

/// Below this width the side panel folds into the filter line.
const SIDE_PANEL_FROM: f32 = 1100.0;
const SIDE_PANEL_WIDTH: f32 = 236.0;
/// What Mr Wizzy's panel needs below the list, beyond [`list_height`]'s footer.
fn advice_room(context: &egui::Context) -> f32 {
    (neon::wiz_height(context) - 42.0).max(30.0)
}
/// The table's header above its list, which the side column may match.
const SIDE_EXTRA: f32 = 60.0;

/// What the rows asked for this frame.
#[derive(Default)]
struct RowAsks {
    chosen: Option<(std::path::PathBuf, NameSource)>,
    recheck: Option<(std::path::PathBuf, CandidateName)>,
    include: Option<(std::path::PathBuf, bool)>,
    edit_title: Option<(std::path::PathBuf, String)>,
    /// The title read from inside this game's file is chosen.
    use_inside: Option<std::path::PathBuf>,
    suggestion: Option<super::suggestions::SuggestionAsk>,
    system: Option<super::other_system::SystemAsk>,
    /// A button under the reason a game was not renamed.
    reason: Option<(std::path::PathBuf, ReasonAction)>,
    /// The person's answer for a game its catalogues name differently, or
    /// `None` to be asked again.
    name_decision: Option<(
        std::path::PathBuf,
        Option<archivefs_core::dat::name_preference::OwnerChoice>,
    )>,
}

fn setup_id() -> egui::Id {
    egui::Id::new("rename-setup-open")
}

/// Whether the setup cards were opened again over a preview.
pub(in crate::gui_v2) fn setup_open(ui: &egui::Ui) -> bool {
    ui.ctx()
        .data(|data| data.get_temp::<bool>(setup_id()))
        .unwrap_or(false)
}

fn set_setup_open(ui: &egui::Ui, open: bool) {
    ui.ctx().data_mut(|data| data.insert_temp(setup_id(), open));
}

fn rule_name(kind: RuleKind) -> &'static str {
    match kind {
        RuleKind::FindReplace => "Find and replace",
        RuleKind::Template => "Template",
        RuleKind::Cleanup => "Tidy up names",
        RuleKind::Catalogue => "Catalogue name",
    }
}

fn games_word(number: usize) -> String {
    format!("{number} game{}", if number == 1 { "" } else { "s" })
}

/// The setup, folded into one line once there is a preview.
fn slim_line(ui: &mut egui::Ui, state: &mut RuleState, busy: bool, actions: &mut CardActions) {
    neon::panel(ui, None, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(format!(
                    "Renaming {}  \u{b7}  {}",
                    games_word(state.rows.len()),
                    rule_name(state.kind)
                ))
                .size(page_kit::BODY)
                .color(blue::PRIMARY_TEXT),
            );
            if ui.button("Change rule").clicked() {
                set_setup_open(ui, true);
            }
        });
        progress_and_result(ui, state, busy, actions);
    });
}

/// The one Rename Games card: source choice for all games, one consolidated
/// preview (names, folder, saves, title, disc sets, reasons), one Apply and
/// one Undo.
pub(in crate::gui_v2) fn show_rule_card(
    ui: &mut egui::Ui,
    state: &mut RuleState,
    has_games: bool,
    busy: bool,
    cover: &mut CoverPainter<'_>,
) -> CardActions {
    let mut actions = CardActions {
        rechoose: std::mem::take(&mut state.repreview),
        ..Default::default()
    };
    let folded = !state.rows.is_empty() && !setup_open(ui);
    // Unless the window is tall, the folded setup joins the filter line.
    let short = ui.ctx().screen_rect().height() < 1200.0;
    if folded && !short {
        slim_line(ui, state, busy, &mut actions);
    } else if !folded {
        page_kit::card_frame(ui, |ui| {
            names_panel(ui, state, has_games, busy, &mut actions)
        });
    }
    if state.rows.is_empty() {
        return actions;
    }
    if !(folded && short) {
        ui.add_space(page_kit::GAP);
    }
    let wide = ui.available_width() >= SIDE_PANEL_FROM;
    filter_tabs(ui, state, wide, folded && short);
    if folded && short {
        progress_and_result(ui, state, busy, &mut actions);
    }
    ui.add_space(8.0);
    if wide {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = page_kit::GAP;
            ui.allocate_ui_with_layout(
                egui::vec2(
                    SIDE_PANEL_WIDTH,
                    list_height(
                        ui.clip_rect().bottom() - advice_room(ui.ctx()),
                        ui.cursor().top(),
                    ) + SIDE_EXTRA,
                ),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(SIDE_PANEL_WIDTH);
                    // No taller than the table beside it.
                    let height = list_height(
                        ui.clip_rect().bottom() - advice_room(ui.ctx()),
                        ui.cursor().top(),
                    ) + SIDE_EXTRA;
                    egui::ScrollArea::vertical()
                        .id_salt("rename-side")
                        .min_scrolled_height(height.max(LIST_MIN_HEIGHT))
                        .max_height(height)
                        .show(ui, |ui| {
                            crate::gui_v2::frame_watch::timed("rename side pills", || {
                                side_panel(ui, state)
                            })
                        });
                },
            );
            ui.vertical(|ui| {
                page_kit::card_frame(ui, |ui| {
                    crate::gui_v2::frame_watch::timed("rename table", || {
                        table(ui, state, busy, cover, &mut actions)
                    })
                });
            });
        });
    } else {
        page_kit::card_frame(ui, |ui| table(ui, state, busy, cover, &mut actions));
    }
    ui.add_space(8.0);
    crate::gui_v2::frame_watch::timed("rename advice", || advice(ui, state, busy, &mut actions));
    state.draw_again_for_old_answers(ui.ctx());
    actions
}

fn names_panel(
    ui: &mut egui::Ui,
    state: &mut RuleState,
    has_games: bool,
    busy: bool,
    actions: &mut CardActions,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            egui::RichText::new("Names from")
                .size(page_kit::H3)
                .strong()
                .color(blue::PRIMARY_TEXT),
        );
        ui.selectable_value(&mut state.kind, RuleKind::FindReplace, "Find and replace");
        ui.selectable_value(&mut state.kind, RuleKind::Template, "Template");
        ui.selectable_value(&mut state.kind, RuleKind::Cleanup, "Tidy up names");
        ui.selectable_value(&mut state.kind, RuleKind::Catalogue, "Catalogue name");
    });
    let hint = match state.kind {
        RuleKind::FindReplace => {
            ui.horizontal_wrapped(|ui| {
                ui.label("Find");
                ui.text_edit_singleline(&mut state.find);
                ui.label("Replace with");
                ui.text_edit_singleline(&mut state.replace);
                ui.checkbox(&mut state.case_sensitive, "Match case");
            });
            "Changes the same words in every file name."
        }
        RuleKind::Template => {
            ui.horizontal_wrapped(|ui| {
                ui.label("Template");
                ui.text_edit_singleline(&mut state.template);
            });
            "Fields: {name} the current file name, {title} the game title, {platform}, {n} or {n:3} a number in list order."
        }
        RuleKind::Cleanup => "Turns underscores into spaces and removes extra spaces.",
        RuleKind::Catalogue => {
            "Each game gets the name from its current, verified catalogue check. A game with no check, or with catalogues that disagree, is listed with the reason. Guesses are never used."
        }
    };
    ui.label(
        egui::RichText::new(format!("{hint} {}", method_example(state.kind)))
            .size(page_kit::SMALL)
            .color(blue::SECONDARY_TEXT),
    );
    if let Some(ask) = state.waiting_for_text() {
        ui.label(
            egui::RichText::new(format!(
                "{ask} Then press Check names. Until then, every game with one exact verified catalogue name is prepared for you."
            ))
            .size(page_kit::SMALL)
            .color(blue::WARN),
        );
    }
    ui.horizontal_wrapped(|ui| {
        ui.radio_value(
            &mut state.keep_title,
            false,
            "Also update the library title (when it was made from the file name)",
        );
        ui.radio_value(
            &mut state.keep_title,
            true,
            "Keep the library title as it is",
        );
    });
    ui.horizontal(|ui| {
        ui.add_enabled_ui(!busy && has_games, |ui| {
            if page_kit::secondary_button(ui, "Check names").clicked() {
                actions.preview = true;
                set_setup_open(ui, false);
            }
        });
        if let Some(why) = preview_blocked_reason(busy, has_games) {
            ui.label(egui::RichText::new(why).size(page_kit::SMALL));
        }
    });
    progress_and_result(ui, state, busy, actions);
}

/// What the last action said, its one Undo, and anything still running.
/// Opens History with the change just made in view.
pub(super) const SHOW_IN_HISTORY: &str = "Show it in History, with Undo";

fn progress_and_result(
    ui: &mut egui::Ui,
    state: &mut RuleState,
    busy: bool,
    actions: &mut CardActions,
) {
    // While games are being renamed, what an earlier rename did (and its Undo,
    // which cannot be pressed) is not in the way of how far this one is.
    let last_shown = state.last_rename_shown() && state.applying.is_none();
    if state.message.is_some() || last_shown || state.permissions.any_to_show(&state.system) {
        egui::Frame::new()
            .fill(blue::INSET)
            .stroke(egui::Stroke::new(1.0_f32, blue::CYAN.gamma_multiply(0.7)))
            .corner_radius(10)
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if let Some(message) = &state.message {
                    let message = super::resume::card_pointer(message, state.card_shown);
                    page_kit::result_with_details(ui, &message, "rename-result-details");
                    if state.titles.said == state.message
                        && page_kit::secondary_button(ui, SHOW_IN_HISTORY).clicked()
                    {
                        actions.open_history = true;
                    }
                }
                if permissions::show_pending(ui, state, busy) {
                    actions.finish_pending = true;
                }
                if last_shown {
                    if !state.last_rename_words.is_empty() {
                        ui.label(format!(
                            "The last rename: {}. Undo covers every system in it, not only the one open now.",
                            state.last_rename_words
                        ));
                    }
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!busy, |ui| {
                            if page_kit::secondary_button(ui, "Undo this rename").clicked() {
                                actions.undo = true;
                            }
                        });
                        // Not while its Undo is needed to recover.
                        if !state.undo_unfinished
                            && page_kit::secondary_button(ui, "Hide this")
                                .on_hover_text(
                                    "Only hides this card. The rename and its Undo stay in History.",
                                )
                                .clicked()
                        {
                            state.last_rename_hidden = true;
                        }
                    });
                }
            });
    }
    if state.busy() {
        ui.label(egui::RichText::new(state.working_words()).size(page_kit::BODY));
        // Apply or Undo paused for the writer gate: say so, and allow Cancel.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(500));
        if let Some((waiting, which)) = state.apply_gate_waiting() {
            ui.label(egui::RichText::new(waiting).size(page_kit::BODY).strong());
            egui::CollapsingHeader::new("Advanced")
                .id_salt("rename-paused-which")
                .show(ui, |ui| {
                    ui.label(format!("Which program: {which}"));
                });
            if !state.apply_gate_cancelled()
                && page_kit::secondary_button(ui, "Cancel: stop waiting").clicked()
            {
                state.cancel_apply();
            }
        }
    }
    if let Some((done, total)) = state.apply_progress() {
        ui.label(
            egui::RichText::new(match state.apply_step() {
                _ if state.resume.busy() => {
                    "Checking what was finished and what is left. This can take a minute.".into()
                }
                Some((step, steps)) if steps > 1 && step > 0 => {
                    format!("{done} of {total} games renamed so far (part {step} of {steps})")
                }
                _ => format!("{done} of {total} games renamed so far"),
            })
            .size(page_kit::BODY),
        );
        if let Some(now) = state.systems_at_work() {
            ui.label(
                egui::RichText::new(format!("Now renaming: {now}"))
                    .size(page_kit::BODY)
                    .strong(),
            );
        }
        if let Some(words) = state.swap_phase_words() {
            ui.label(egui::RichText::new(words).size(page_kit::BODY));
        }
        if state.apply_cancel_requested() {
            ui.label(stopping_words(state.apply_step()));
        } else if page_kit::secondary_button(ui, "Stop after this part")
            .on_hover_text("Games already renamed keep their new names until you Undo.")
            .clicked()
        {
            state.cancel_apply();
        }
    }
    if let Some((done, total)) = state.progress() {
        ui.label(
            egui::RichText::new(super::progress_words(done, total, state.rows.len()))
                .size(page_kit::BODY),
        );
        if let Some(words) = state.slow_game_words() {
            ui.label(
                egui::RichText::new(words)
                    .size(page_kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
        }
        if page_kit::secondary_button(ui, "Cancel the preview").clicked() {
            state.cancel_preview();
        }
    }
}

/// What the page says once Stop was pressed: the stop takes effect at the end
/// of the part being renamed, not at once, and nothing already done is undone.
pub(super) fn stopping_words(step: Option<(usize, usize)>) -> String {
    let when = match step {
        Some((step, steps)) if steps > 1 && step > 0 => {
            format!("It stops at the end of part {step} of {steps}")
        }
        _ => "It stops at the end of the part being renamed".to_string(),
    };
    format!(
        "Stop asked. {when}, not at once. Games already renamed keep their new names until you Undo."
    )
}

/// How many rows a filter lists, whatever the system filter says.
#[cfg(test)]
pub(super) fn count_for_tests(state: &RuleState, filter: RowFilter) -> usize {
    count(state, filter)
}

fn count(state: &RuleState, filter: RowFilter) -> usize {
    state.memoised(format!("count:{filter:?}"), || count_now(state, filter))
}

pub(super) fn count_now(state: &RuleState, filter: RowFilter) -> usize {
    let unchanged_rows = RowFilter::PARTS
        .contains(&filter)
        .then(|| super::unchanged_by_place(&state.rows));
    state
        .rows
        .iter()
        .filter(|row| match filter {
            RowFilter::All => true,
            RowFilter::Catalogue => row.preview.is_ok() && from_catalogue(row),
            RowFilter::Yours => row.preview.is_ok() && !from_catalogue(row),
            RowFilter::Suggested => !row.candidates.is_empty(),
            RowFilter::Guessed => state.suggestions.any(&row.source),
            RowFilter::Titles => state.title_ready(row),
            RowFilter::BetterTitles => super::titles::better_title(state, row),
            RowFilter::TitlesToCheck => super::titles::open_offer(state, row).is_some(),
            part => unchanged_rows
                .as_ref()
                .is_some_and(|index| super::part_of(state, row, index) == part),
        })
        .count()
}

fn set_filter(state: &mut RuleState, filter: RowFilter) {
    if state.filter != filter {
        state.filter = filter;
        state.page = 0;
    }
}

/// A large filter button: a word and its count, lit when chosen.
fn pill(ui: &mut egui::Ui, text: String, chosen: bool) -> bool {
    let (fill, edge) = if chosen {
        (blue::PRIMARY_ACTION, blue::CYAN)
    } else {
        (blue::CARD_SURFACE_TOP, blue::BORDER_STRONG)
    };
    // Added straight to the row (not in a frame), so that the row wraps it.
    let glow = ui.painter().add(egui::Shape::Noop);
    let button = ui.add(
        egui::Button::new(egui::RichText::new(text).size(page_kit::BODY).strong())
            .fill(fill)
            .stroke(egui::Stroke::new(1.0_f32, edge))
            .corner_radius(10)
            .min_size(egui::vec2(130.0, page_kit::TARGET)),
    );
    if chosen {
        ui.painter().set(
            glow,
            page_kit::glow(blue::CYAN).as_shape(button.rect, egui::CornerRadius::same(10)),
        );
    }
    button.clicked()
}

fn systems(state: &RuleState) -> Vec<(String, usize)> {
    state.memoised("systems".to_owned(), || {
        let mut counts: std::collections::BTreeMap<&str, usize> = Default::default();
        for row in &state.rows {
            let name = state.platform_of(&row.source);
            if !name.is_empty() {
                *counts.entry(name).or_default() += 1;
            }
        }
        counts
            .into_iter()
            .map(|(name, games)| (name.to_owned(), games))
            .collect()
    })
}

fn filter_tabs(ui: &mut egui::Ui, state: &mut RuleState, wide: bool, change: bool) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        // A button that does not fit goes to the next row whole: its words are
        // never broken up in what is left of this one.
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
        if change {
            let setup = format!(
                "Renaming {}  \u{b7}  {}",
                games_word(state.rows.len()),
                rule_name(state.kind)
            );
            if ui.button("Change rule").on_hover_text(setup).clicked() {
                set_setup_open(ui, true);
            }
        }
        for (filter, word) in [
            (RowFilter::All, "All"),
            (RowFilter::Ready, "Ready"),
            (RowFilter::Review, review_word(state)),
            (RowFilter::LeftOut, "Left out"),
        ] {
            let text = format!("{word} ({})", count(state, filter));
            if pill(ui, text, state.filter == filter) {
                set_filter(state, filter);
            }
        }
        // With the three above, these hold every game exactly once: the
        // counts add up to All. "Title changes" is not one of them: it marks
        // games of any of these that also have a better title ready.
        for (filter, word) in [
            (RowFilter::NotChecked, "Awaiting first check"),
            (
                RowFilter::CheckedBefore,
                "Checked before, to be checked again",
            ),
            (RowFilter::NoMatch, "No catalogue match"),
            (RowFilter::NeedsCatalogue, "No catalogue in use"),
            (RowFilter::FileChanged, "File changed"),
            (RowFilter::OutOfReach, "Storage cannot be reached"),
            (
                RowFilter::OnNetwork,
                "On network storage, read when you ask",
            ),
            (RowFilter::ReadOnlyHere, "Read-only here"),
            (RowFilter::KeepsName, "Keeps its name"),
            (RowFilter::ArcadeSet, "File name fixed by the arcade set"),
            (
                RowFilter::SecondCopy,
                "Second copy of a game already named so",
            ),
            (RowFilter::Unchanged, "No change needed"),
            (RowFilter::Other, "Not renamed: see the row"),
            (RowFilter::Titles, "Also: title changes"),
            (RowFilter::TitlesToCheck, "Also: titles to check"),
        ] {
            let some = count(state, filter);
            if some > 0 && pill(ui, format!("{word} ({some})"), state.filter == filter) {
                set_filter(state, filter);
            }
        }
        let systems = systems(state);
        if !wide && systems.len() > 1 {
            wrap_before(ui, 220.0);
            let mut picked = state.system.clone();
            egui::ComboBox::from_id_salt("rename-rows-system")
                .selected_text(if picked.is_empty() {
                    "All systems"
                } else {
                    display_name_for(&picked)
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut picked, String::new(), "All systems");
                    for (name, _) in &systems {
                        ui.selectable_value(&mut picked, name.clone(), display_name_for(name));
                    }
                });
            if picked != state.system {
                state.system = picked;
                state.page = 0;
                if state.waiting_for_text().is_some() {
                    state.kind = RuleKind::Catalogue;
                }
            }
        }
    });
    // An action, not a category: it stands apart from the pills. It takes what
    // is shown that a check can still help; games settled against the current
    // lists are not offered (owner 2027-01-01 and 2027-01-02).
    let name = format!(
        "check-again:{:?}:{}:{}",
        state.filter,
        state.system,
        state.no_catalogue_for.len()
    );
    let again = state.memoised(name, || super::check_again_paths(state).len());
    if again > 0
        && page_kit::secondary_button(ui, &format!("Check again ({again})"))
            .on_hover_text(
                "Checks the games shown here that still wait for a check. Games already \
                 checked against the current lists are left out: add or update a list to \
                 try those again. Nothing is renamed.",
            )
            .clicked()
    {
        state.why_asked = Some(super::why_not_ready::WhyAction::Check(
            super::check_again_paths(state),
        ));
    }
    if let Some(line) = state.counts_line() {
        ui.label(
            egui::RichText::new(line)
                .size(page_kit::SMALL)
                .color(blue::SECONDARY_TEXT),
        );
    }
}

fn side_entry(ui: &mut egui::Ui, word: &str, number: usize, chosen: bool) -> bool {
    let text = egui::RichText::new(format!("{word}   {number}"))
        .size(page_kit::SMALL)
        .color(blue::PRIMARY_TEXT);
    ui.add(
        egui::Button::new(text)
            .fill(if chosen {
                blue::SELECTED_FILL
            } else {
                blue::INSET
            })
            .stroke(egui::Stroke::new(
                1.0_f32,
                if chosen {
                    blue::CYAN
                } else {
                    blue::BORDER_SUBTLE
                },
            ))
            .corner_radius(8)
            .min_size(egui::vec2(ui.available_width(), 36.0)),
    )
    .clicked()
}

/// Every game listed is an arcade set: no file can get a new name, so a "0"
/// beside file names would only look like a failure.
fn names_are_fixed(state: &RuleState) -> bool {
    !state.rows.is_empty() && count(state, RowFilter::ArcadeSet) == state.rows.len()
}

fn side_panel(ui: &mut egui::Ui, state: &mut RuleState) {
    let heading = |ui: &mut egui::Ui, text: &str| {
        ui.label(
            egui::RichText::new(text)
                .size(page_kit::H3)
                .strong()
                .color(blue::PRIMARY_TEXT),
        );
    };
    page_kit::card_frame(ui, |ui| {
        // Titles and file names apart, on every system: a title can change
        // where no file name can.
        heading(ui, "Titles EmuWiz shows");
        let better = count(state, RowFilter::BetterTitles);
        let set = state.memoised("titles set by itself".to_owned(), || {
            let set = &state.titles.set_by_itself;
            state
                .rows
                .iter()
                .filter(|row| set.contains(&row.source))
                .count()
        });
        for (filter, word, number) in [
            (RowFilter::BetterTitles, "Better titles on offer", better),
            (
                RowFilter::TitlesToCheck,
                "Titles to check",
                count(state, RowFilter::TitlesToCheck),
            ),
        ] {
            if (number > 0 || state.filter == filter)
                && side_entry(ui, word, number, state.filter == filter)
            {
                set_filter(state, filter);
            }
        }
        let said = super::titles::set_by_itself_words(set).or_else(|| {
            (better == 0 && !state.rows.is_empty() && state.previewing.is_none())
                .then(|| "No other title is on offer.".into())
        });
        if let Some(said) = said {
            ui.label(
                egui::RichText::new(said)
                    .size(page_kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
        }
        ui.add_space(page_kit::GAP);
        heading(ui, "New file names");
        let fixed = names_are_fixed(state);
        if fixed {
            ui.label(
                egui::RichText::new("None: arcade sets keep their file names.")
                    .size(page_kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
        }
        for (filter, word) in [
            (RowFilter::Catalogue, "Catalogue match"),
            (RowFilter::Yours, "Your rule or name"),
            (RowFilter::Suggested, "Names on offer"),
            (RowFilter::Guessed, "Suggested (not verified)"),
            (RowFilter::Review, review_word(state)),
        ] {
            // Nothing to list yet: no empty group for a feature with no input,
            // and none about file names where every file keeps its name.
            if (fixed || filter == RowFilter::Guessed)
                && state.filter != filter
                && count(state, filter) == 0
            {
                continue;
            }
            if side_entry(ui, word, count(state, filter), state.filter == filter) {
                set_filter(state, filter);
            }
        }
    });
    let systems = systems(state);
    if systems.is_empty() {
        return;
    }
    ui.add_space(page_kit::GAP);
    page_kit::card_frame(ui, |ui| {
        heading(ui, "Filter by system");
        let mut picked = state.system.clone();
        if side_entry(ui, "All systems", state.rows.len(), picked.is_empty()) {
            picked.clear();
        }
        egui::ScrollArea::vertical()
            .id_salt("rename-systems")
            .max_height(220.0)
            .min_scrolled_height(220.0)
            .show(ui, |ui| {
                for (name, number) in &systems {
                    if side_entry(ui, display_name_for(name), *number, picked == *name) {
                        picked.clone_from(name);
                    }
                }
            });
        if picked != state.system {
            state.system = picked;
            state.page = 0;
            // Another system's games: a rule chosen but never filled in goes
            // back to the catalogue name here too, not only on a new scope.
            if state.waiting_for_text().is_some() {
                state.kind = RuleKind::Catalogue;
            }
        }
    });
}

/// Include or leave out every listed game that can be renamed.
/// The listed rows drawn on the page on show.
fn on_page(state: &RuleState, listed: &[usize]) -> Vec<usize> {
    let per_page = state.per_page();
    listed
        .iter()
        .copied()
        .skip(state.page * per_page)
        .take(per_page)
        .collect()
}

fn include_rows(state: &mut RuleState, rows: &[usize], include: bool) {
    for &index in rows {
        let row = &state.rows[index];
        if row.preview.is_err() {
            continue;
        }
        if include {
            state.excluded.remove(&row.source);
        } else {
            state.excluded.insert(row.source.clone());
        }
    }
}

/// Below this width the Rename button takes its own line.
const ONE_LINE_FROM: f32 = 720.0;

fn rename_button(ui: &mut egui::Ui, state: &mut RuleState, busy: bool, actions: &mut CardActions) {
    let ready = state.ready_count();
    let mut asked = None;
    if let Some((system, here)) = state.system_apart() {
        // The list shows one system: that one is what the first button
        // renames, and everything ticked is a choice of its own.
        ui.add_enabled_ui(!busy && here > 0, |ui| {
            let label = format!("Rename selected system ({})", games_word(here));
            if neon::primary_button(ui, None, &label)
                .on_hover_text(format!(
                    "Only {}. The other systems stay in the list.",
                    display_name_for(&system)
                ))
                .on_disabled_hover_text("No game of the system shown is ready.")
                .clicked()
            {
                asked = Some(Some(system));
            }
        });
        ui.add_enabled_ui(!busy && ready > 0, |ui| {
            let label = format!("Rename all selected systems ({})", games_word(ready));
            if page_kit::secondary_button(ui, &label)
                .on_hover_text("Every ticked game, also those the list is not showing.")
                .clicked()
            {
                asked = Some(None);
            }
        });
    } else {
        ui.add_enabled_ui(!busy && ready > 0, |ui| {
            let label = format!("Rename {}", games_word(ready));
            if neon::primary_button(ui, None, &label).clicked() {
                asked = Some(None);
            }
        });
    }
    if let Some(only) = asked {
        state.rename_only = only;
        actions.confirm = true;
    }
}

/// Why Rename cannot be pressed, on its own line so it never overlaps the
/// buttons beside it.
fn rename_reason(ui: &mut egui::Ui, state: &RuleState, ready: usize, busy: bool) {
    if let Some(why) = nothing_ready_words(state, ready, busy) {
        ui.label(
            egui::RichText::new(why)
                .size(page_kit::SMALL)
                .color(blue::SECONDARY_TEXT),
        );
    }
}

/// Why "Check names" cannot be pressed, and what to do, or `None`.
fn preview_blocked_reason(busy: bool, has_games: bool) -> Option<&'static str> {
    if busy {
        Some("EmuWiz is still working. When it finishes (or you stop it), you can preview.")
    } else if !has_games {
        Some("Choose games or a platform first, then press Check names.")
    } else {
        None
    }
}

/// What is said once for the games that keep their file names, instead of in
/// every row, and why. `None` when there is none.
fn kept_names(state: &RuleState) -> Option<[String; 2]> {
    use archivefs_core::dat::rom_organisation::{game_rename::RefusalKind, name_sources as names};
    let mut why = std::collections::BTreeMap::new();
    let mut archives = std::collections::BTreeSet::new();
    // Arcade sets have their own sentence (`arcade_words`), said once.
    for row in state
        .rows
        .iter()
        .filter(|row| keeps_name(row) && !super::arcade_set(row))
    {
        let reason = row.preview.as_ref().err().map_or("", String::as_str);
        if matches!(row.refusal, Some(RefusalKind::TitleOnly(_))) {
            archives.insert(reason);
        }
        *why.entry(reason).or_insert(0_usize) += 1;
    }
    let kept: usize = why.values().sum();
    if kept == 0 {
        return None;
    }
    let verified = why.contains_key(archivefs_core::SOFTWARE_LIST_NAMES_NO_FILE) && why.len() == 1;
    let keep = match (kept, verified) {
        (1, true) => "1 game is verified and keeps its file name.".to_owned(),
        (1, false) => "1 game keeps its file name.".to_owned(),
        (_, true) => format!(
            "{} are verified and keep their file names.",
            games_word(kept)
        ),
        (_, false) => format!("{} keep their file names.", games_word(kept)),
    };
    let nothing_else = state.ready_count() == 0 && count(state, RowFilter::Review) == 0;
    let line = match (nothing_else, kept) {
        (true, 1) => format!("Nothing to rename: {keep}"),
        (true, _) => format!("Nothing to rename: these {keep}"),
        (false, _) => keep,
    };
    let reasons = why.keys().map(|why| match *why {
        said if archives.contains(said) => said,
        names::IN_COLLECTION_ARCHIVE => {
            "A game inside a collection archive that EmuWiz keeps read-only can\u{2019}t get another file name; its library title can."
        }
        names::KEEPS_ITS_NAME_ROW => "A 7z or RAR archive that comes in several files is only found by the names of its parts. Its library title can change.",
        names::SCUMMVM_ITSELF_ROW | names::SCUMMVM_NAME_MATCH_ROW | names::SCUMMVM_FILES_ROW => {
            "ScummVM games are folders that ScummVM recognises by their files, so only the title EmuWiz shows can change: type one behind \u{201c}\u{2026}\u{201d} or use a rule."
        }
        names::FOLDER_GAME_ROW => {
            "Games kept as folders (such as PS3 and PS4 game folders) are found by their layout, so only the title EmuWiz shows can change: type one behind \u{201c}\u{2026}\u{201d} or use a rule."
        }
        names::COMPRESSED_SWITCH_ROW => "Title only for now: EmuWiz does not rename NSZ and XCZ files yet. Their library title can change.",
        names::SPLIT_PACKAGE_ROW => {
            "A package that comes in several files is only found by the names of its parts, so none is renamed; the title EmuWiz shows can change."
        }
        why if names::is_checked_several_entries(why) => {
            "Some files hold more than one version of a game, so none can be named after one of them; the title EmuWiz shows can change."
        }
        names::ARCADE_KEEPS_ITS_NAME_ROW => {
            "Arcade machine games are found by their file names, so only the title EmuWiz shows can change."
        }
        _ => {
            "The catalogue that verified them (a MAME software list) names games by short codes, not by file names. You can still type a name yourself behind \u{201c}\u{2026}\u{201d}."
        }
    });
    Some([line, reasons.collect::<Vec<_>>().join(" ")])
}

/// The arcade sets of the page, and how many of them have a better title
/// ready: the words for them, said the same by the page and by Mr Wizzy.
fn arcade_words(state: &RuleState) -> Option<String> {
    state.memoised("arcade sets words".to_owned(), || {
        let sets = count_now(state, RowFilter::ArcadeSet);
        let titles = state
            .rows
            .iter()
            .filter(|row| {
                super::arcade_set(row)
                    && (state.title_ready(row) || super::titles::suggestion(row).is_some())
            })
            .count();
        let titled = state
            .rows
            .iter()
            .filter(|row| {
                super::arcade_set(row)
                    && row
                        .agreed
                        .as_ref()
                        .is_some_and(|name| name.stem == row.title)
            })
            .count();
        use archivefs_core::dat::arcade_titles::{lists_left_out, why_no_titles};
        let systems: std::collections::BTreeSet<_> = state.platforms.values().collect();
        let why = systems.iter().find_map(|system| why_no_titles(system));
        let words = super::arcade_sets_words(sets, titles, titled, why.as_deref())?;
        Some(
            match systems.iter().find_map(|system| lists_left_out(system)) {
                Some(left_out) => format!("{words} {left_out}"),
                None => words,
            },
        )
    })
}

/// What stands under a Rename button that cannot be pressed. "Check the
/// games first" is said only while a game still awaits its first check: with
/// every game accounted for, the line says so (owner 2027-01-01).
fn nothing_ready_words(state: &RuleState, ready: usize, busy: bool) -> Option<String> {
    if busy || ready > 0 {
        return rename_blocked_reason(ready, busy).map(str::to_owned);
    }
    if [
        RowFilter::NotChecked,
        RowFilter::CheckedBefore,
        RowFilter::OnNetwork,
    ]
    .iter()
    .any(|part| count(state, *part) > 0)
    {
        return rename_blocked_reason(ready, busy).map(str::to_owned);
    }
    Some(arcade_words(state).unwrap_or_else(|| {
        "Nothing needs renaming on disk: every game here is accounted for, and each row says why."
            .to_owned()
    }))
}

/// Why the Rename button cannot be pressed, and what to do, or `None`.
fn rename_blocked_reason(ready: usize, busy: bool) -> Option<&'static str> {
    if busy {
        Some("EmuWiz is still working. Rename is available again when it finishes.")
    } else if ready == 0 {
        Some(
            "Nothing is ready yet. Check the games first: every game with one exact verified name is \
             ticked for you, and a game that cannot be renamed says why in its row.",
        )
    } else {
        None
    }
}

#[cfg(test)]
pub(super) fn rename_blocked_reason_for_tests() -> &'static str {
    rename_blocked_reason(0, false).unwrap_or_default()
}

/// A real before and after for each way of choosing names.
fn method_example(kind: RuleKind) -> &'static str {
    match kind {
        RuleKind::FindReplace => {
            "Example: find \"_\" replace with \" \": \"Super_Mario_Land.gb\" becomes \"Super Mario Land.gb\"."
        }
        RuleKind::Template => {
            "Example: \"{title} [{platform}]\": \"sml.gb\" becomes \"Super Mario Land [Game Boy].gb\"."
        }
        RuleKind::Cleanup => "Example: \"Super__Mario_Land .gb\" becomes \"Super Mario Land.gb\".",
        RuleKind::Catalogue => {
            "Example: \"sml.gb\", once checked against a catalogue, becomes \"Super Mario Land (World).gb\"."
        }
    }
}

/// Nothing is renamed until this is answered.
fn confirm_rename(ui: &mut egui::Ui, state: &mut RuleState, busy: bool, actions: &mut CardActions) {
    let ready = state.asked_count();
    if !state.confirming || busy || ready == 0 {
        state.confirming = false;
        return;
    }
    let files = games_word(ready);
    let modal = egui::Modal::new(egui::Id::new("confirm-bulk-rename")).show(ui.ctx(), |ui| {
        ui.label(
            egui::RichText::new(format!("Rename {files}?"))
                .size(page_kit::H3)
                .strong()
                .color(blue::PRIMARY_TEXT),
        );
        ui.label(
            "Their saves, artwork, manuals and lists follow the new names. You can Undo afterwards.",
        );
        super::by_system::show(ui, state);
        let (label, may_rename) = permissions::show_check(ui, state, &files);
        let may_rename = may_rename && !state.library_loading;
        let refresh = permissions::show_romm_age(
            ui,
            state.permissions.romm_read_on.as_deref(),
            state.permissions.romm_refresh_asked,
        );
        if state.library_loading {
            ui.label(crate::gui_v2::library::APPLY_AFTER_LOADING);
        }
        ui.horizontal(|ui| {
            let yes = ui
                .add_enabled_ui(may_rename, |ui| neon::primary_button(ui, None, &label).clicked())
                .inner;
            let again = state
                .permissions
                .report
                .as_ref()
                .is_some_and(|report| !report.is_clear())
                && ui.button("Check again").clicked();
            if again {
                state.start_permission_check();
            }
            (yes, ui.button("Cancel").clicked(), refresh)
        })
        .inner
    });
    let (yes, no, refresh) = modal.inner;
    if refresh {
        // The question stays open: the rows do not change under it and renaming
        // does not wait for the list.
        actions.refresh_romm = true;
        state.permissions.romm_refresh_asked = true;
    }
    if yes {
        actions.apply = true;
    }
    if yes || no || modal.should_close() {
        state.confirming = false;
    }
}

/// The games whose one exact verified catalogue name is not what the rule
/// now offers: accepting them all is one click, across every page. A game
/// that keeps its file name (7z, RAR, in a collection archive) is not counted.
pub(super) fn exact_names_to_accept(state: &RuleState) -> Vec<(std::path::PathBuf, CandidateName)> {
    if matches!(state.effective_kind(), super::RuleKind::Catalogue) {
        return Vec::new();
    }
    state
        .rows
        .iter()
        .filter(|row| {
            !state.excluded.contains(&row.source)
                && !state.overrides.contains_key(&row.source)
                && !super::titles::title_only(&row.source)
                // A game held back as "keeps its file name" (an arcade set, a
                // 7z or RAR without evidence) is never offered a rename, verified or not.
                && !keeps_name(row)
        })
        .filter_map(|row| {
            let name = super::titles::verified_name(row)?;
            let stem = row.source.file_stem()?.to_string_lossy();
            (name.stem != stem).then(|| (row.source.clone(), name.clone()))
        })
        .collect()
}

/// [`exact_names_to_accept`] to show and count; a button reads it fresh.
fn exact_names(state: &RuleState) -> Rc<Vec<(std::path::PathBuf, CandidateName)>> {
    let name = format!(
        "advice:exact:{:?}:{}",
        state.effective_kind(),
        state.overrides.len()
    );
    state.memoised(name, || Rc::new(exact_names_to_accept(state)))
}

/// The games on the page only a check can name, to show and count.
fn unchecked(state: &RuleState) -> Rc<Vec<std::path::PathBuf>> {
    state.memoised("advice:unchecked".to_owned(), || {
        Rc::new(super::check_games::unchecked_paths(
            &state.rows,
            &state.excluded,
            &state.check_games,
        ))
    })
}

/// "Check all N unchecked games" and "Accept all N exact catalogue names",
/// each with the number of games it will touch, whatever page they are on.
fn bulk_names(ui: &mut egui::Ui, state: &mut RuleState, busy: bool, actions: &mut CardActions) {
    let unchecked = unchecked(state).len();
    if unchecked > 0
        && !super::check_games::needs_a_catalogue(state)
        && ui
            .add_enabled(
                !busy,
                egui::Button::new(format!("Check all {unchecked} unchecked games")),
            )
            .on_hover_text("Compares them with your catalogue on every page. Nothing is renamed.")
            .clicked()
    {
        actions.check_games = true;
        ui.close();
    }
    let exact = exact_names(state);
    if !exact.is_empty()
        && ui
            .add_enabled(
                !busy,
                egui::Button::new(format!("Accept all {} exact catalogue names", exact.len())),
            )
            .on_hover_text(
                "Uses the one verified catalogue name for each of these games, on every page. Nothing is renamed until you press Rename.",
            )
            .clicked()
    {
        for (path, name) in exact_names_to_accept(state) {
            state.overrides.insert(path, NameSource::Candidate(name));
        }
        actions.rechoose = true;
        ui.close();
    }
    if unchecked > 0 || !exact.is_empty() {
        ui.separator();
    }
}

/// Room for "Rename 999999 games" beside the other buttons.
const RENAME_BUTTON_ROOM: f32 = 260.0;

/// How many are ready, bulk selection, and the one Rename button.
fn header_line(ui: &mut egui::Ui, state: &mut RuleState, busy: bool, actions: &mut CardActions) {
    let ready = state.ready_count();
    // Two rename buttons need a line of their own.
    let wide = ui.available_width() >= ONE_LINE_FROM && state.system_apart().is_none();
    let mut drawn = false;
    ui.horizontal_wrapped(|ui| {
        page_kit::status_chip(ui, &format!("Ready to rename: {ready}"), Chip::Good);
        ui.menu_button("Bulk actions", |ui| {
            let listed = state.listed();
            let choices = |ui: &mut egui::Ui, state: &mut RuleState, rows: &[usize], of: &str| {
                for (word, include) in [("Include", true), ("Leave out", false)] {
                    if ui.button(format!("{word} {of}")).clicked() {
                        include_rows(state, rows, include);
                        ui.close();
                    }
                }
            };
            bulk_names(ui, state, busy, actions);
            if listed.len() > state.per_page() {
                let page = on_page(state, &listed);
                choices(
                    ui,
                    state,
                    &page,
                    &format!("the {} on this page", page.len()),
                );
                ui.separator();
                let every = format!("all {} listed, on every page", listed.len());
                choices(ui, state, &listed, &every);
            } else {
                choices(ui, state, &listed, "all listed");
            }
        });
        if matches!(state.effective_kind(), super::RuleKind::Catalogue) {
            let unchecked = unchecked(state);
            // Not offered once it cannot help: no installed catalogue covers
            // these games' system, and a check would only say so.
            // With nothing ready, "Why nothing is ready" below carries this
            // button per system: never the same button twice. A running check
            // always shows how far it is and can always be stopped.
            let offered = state.ready_count() > 0 && !super::check_games::needs_a_catalogue(state);
            if (offered || state.check_games.progress().is_some())
                && super::check_games::toolbar_button(ui, state, unchecked.len(), busy)
            {
                actions.check_games = true;
            }
            if unchecked.is_empty()
                && state.check_games.progress().is_none()
                && !super::check_games::needs_a_catalogue(state)
                && super::check_games::read_again_button(ui, state.to_read_again().len(), busy)
            {
                actions.read_again = true;
            }
        }
        crate::gui_v2::frame_watch::timed("header: title controls", || {
            super::titles::controls(ui, state, busy)
        });
        // The title buttons come and go: what they leave of the line decides.
        if wide && ui.available_size_before_wrap().x >= RENAME_BUTTON_ROOM {
            drawn = true;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                rename_button(ui, state, busy, actions);
            });
        }
    });
    if !drawn {
        ui.horizontal_wrapped(|ui| rename_button(ui, state, busy, actions));
    }
    if state.ready_count() == 0
        && let Some(words) = state.memoised("all title only".to_owned(), || {
            super::titles::all_keep_their_names(&state.rows)
        })
    {
        ui.label(
            egui::RichText::new(words)
                .size(page_kit::SMALL)
                .color(blue::SECONDARY_TEXT),
        );
    } else {
        let kept = crate::gui_v2::frame_watch::timed("header: kept names", || {
            state.memoised("kept".to_owned(), || kept_names(state))
        });
        let nothing_waits = kept.is_some() && count(state, RowFilter::Review) == 0;
        if busy || !nothing_waits {
            // With no catalogue for the system there is no Check button, so
            // "check the games first" would be an instruction nobody can follow:
            // the catalogue sentence below is the only one shown.
            if busy || !super::check_games::needs_a_catalogue(state) {
                rename_reason(ui, state, state.ready_count(), busy);
            }
        }
        for line in kept.into_iter().flatten() {
            ui.label(
                egui::RichText::new(line)
                    .size(page_kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
        }
    }
    if let Some(summary) =
        crate::gui_v2::frame_watch::timed("header: summary", || state.shown_summary())
    {
        ui.label(
            egui::RichText::new(summary.line())
                .size(page_kit::SMALL)
                .color(blue::SECONDARY_TEXT),
        );
    }
    // Nothing ready: why, grouped by system and cause, each with its action.
    if matches!(state.effective_kind(), super::RuleKind::Catalogue)
        && let Some(asked) = crate::gui_v2::frame_watch::timed("header: why not ready", || {
            super::why_not_ready::show(ui, state, busy)
        })
    {
        if asked == super::why_not_ready::WhyAction::Tidy {
            actions.use_tidy = true;
        } else {
            state.why_asked = Some(asked);
        }
    }
    // The way out of a dead end sits right under the line that names it:
    // first each system whose list is known by name, then any other.
    if matches!(state.effective_kind(), super::RuleKind::Catalogue)
        && let Some(asked) = crate::gui_v2::frame_watch::timed("header: catalogue route", || {
            super::catalogue_route::show(ui, state, busy)
        })
    {
        state.route_asked = Some(asked);
    }
    if matches!(state.effective_kind(), super::RuleKind::Catalogue)
        && crate::gui_v2::frame_watch::timed("header: no catalogue", || {
            super::check_games::show_no_catalogue(ui, state)
        })
    {
        actions.open_catalogues = true;
    }
    if matches!(state.effective_kind(), super::RuleKind::Catalogue)
        && crate::gui_v2::frame_watch::timed("header: tidy alternative", || {
            super::check_games::show_tidy_alternative(ui, state)
        })
    {
        actions.use_tidy = true;
    }
}

/// "N are extra copies of games already named correctly: left as they are."
/// Counts the rows the previewer proved identical; reads no file.
/// The four groups of games that are not ready, each with its own number:
/// only the last is for the person to look at.
fn groups_line(ui: &mut egui::Ui, state: &RuleState) {
    let counts = state.memoised("group counts".to_owned(), || {
        let mut counts = [0usize; GROUP_ORDER.len()];
        for row in &state.rows {
            if let Some(group) = super::not_ready(state, row)
                && let Some(at) = GROUP_ORDER.iter().position(|(known, _)| *known == group)
            {
                counts[at] += 1;
            }
        }
        counts
    });
    if let Some(text) = groups_text(&counts) {
        ui.label(
            egui::RichText::new(text)
                .size(page_kit::SMALL)
                .color(blue::SECONDARY_TEXT),
        );
    }
}

/// The groups in the order the line names them, each with what it means for
/// the person.
const GROUP_ORDER: [(super::NotReady, &str); 10] = [
    (
        super::NotReady::AwaitingFirstCheck,
        "awaiting first check (identification gets to them, nothing to do)",
    ),
    (
        super::NotReady::CheckedBefore,
        "checked before, to be checked again (identification gets to them, nothing to do)",
    ),
    (
        super::NotReady::VerificationRequired,
        "file changed, verification required",
    ),
    (
        super::NotReady::CheckedNoMatch,
        "checked, no catalogue match (another list can name them; checking again cannot)",
    ),
    (
        super::NotReady::NoSuitableCatalogue,
        "no suitable catalogue available",
    ),
    (
        super::NotReady::OutOfReach,
        "on storage that cannot be reached (connect it, then they can be checked)",
    ),
    (
        super::NotReady::OnNetwork,
        "on network storage (not checked by itself; press Check)",
    ),
    (
        super::NotReady::CannotRenameHere,
        "cannot be renamed on disk here",
    ),
    (
        super::NotReady::TitleOnly,
        "title only (the file keeps its name)",
    ),
    (super::NotReady::NeedsDecision, "need your decision"),
];

/// The line's words: each group with its own number, a group with no games
/// left out. Nothing when every game is ready.
fn groups_text(counts: &[usize; GROUP_ORDER.len()]) -> Option<String> {
    let parts: Vec<String> = GROUP_ORDER
        .iter()
        .zip(counts)
        .filter(|(_, count)| **count > 0)
        .map(|((_, words), count)| format!("{count} {words}"))
        .collect();
    (!parts.is_empty()).then(|| format!("Not ready: {}.", parts.join(" \u{b7} ")))
}

/// Games of systems that need no catalogue check, counted apart from those
/// not checked yet and those checked without a match (owner 2027-01-01).
fn no_check_needed_line(ui: &mut egui::Ui, state: &RuleState) {
    let games = state.memoised("no check needed".to_owned(), || {
        state
            .rows
            .iter()
            .filter(|row| super::needs_no_catalogue_check(row) && !super::arcade_set(row))
            .count()
    });
    if let Some(text) = no_check_needed_text(games) {
        ui.label(
            egui::RichText::new(text)
                .size(page_kit::SMALL)
                .color(blue::SECONDARY_TEXT),
        );
    }
}

fn no_check_needed_text(games: usize) -> Option<String> {
    let (count, need) = match games {
        0 => return None,
        1 => ("1 game".to_owned(), "needs"),
        many => (format!("{many} games"), "need"),
    };
    Some(format!(
        "{count} {need} no catalogue check: ScummVM recognises its own games."
    ))
}

fn extra_copies_line(ui: &mut egui::Ui, state: &RuleState, actions: &mut CardActions) {
    let extra = state.memoised("extra copies".to_owned(), || {
        state
            .rows
            .iter()
            .filter(|row| super::is_extra_copy(row))
            .count()
    });
    if extra == 0 {
        return;
    }
    let (are, copies) = if extra == 1 {
        ("is an extra copy", "a game")
    } else {
        ("are extra copies", "games")
    };
    ui.label(
        egui::RichText::new(format!(
            "{extra} {are} of {copies} already named correctly: left as they are. Nothing is renamed, overwritten or deleted."
        ))
        .size(page_kit::SMALL)
        .color(blue::SECONDARY_TEXT),
    );
    if ui
        .button("Review the extra copies in Duplicates")
        .on_hover_text(
            "Opens exactly these. Nothing moves until you choose copies there and confirm.",
        )
        .clicked()
    {
        actions.open_extra_copies = true;
    }
}

fn table(
    ui: &mut egui::Ui,
    state: &mut RuleState,
    busy: bool,
    cover: &mut CoverPainter<'_>,
    actions: &mut CardActions,
) {
    crate::gui_v2::frame_watch::timed("rename header", || header_line(ui, state, busy, actions));
    groups_line(ui, state);
    no_check_needed_line(ui, state);
    extra_copies_line(ui, state, actions);
    if std::mem::take(&mut actions.confirm) {
        state.confirming = true;
        state.start_permission_check();
    }
    confirm_rename(ui, state, busy, actions);
    let listed = crate::gui_v2::frame_watch::timed("rename list", || state.listed());
    let ready = crate::gui_v2::frame_watch::timed("rename ready count", || state.ready_count());
    let shown_ready = crate::gui_v2::frame_watch::timed("rename shown ready", || {
        listed
            .iter()
            .filter(|index| {
                let row = &state.rows[**index];
                row.preview.is_ok() && !state.excluded.contains(&row.source)
            })
            .count()
    });
    // With one system shown, the first button renames only that system.
    let covered = state.system_apart().map_or(ready, |(_, here)| here);
    if shown_ready < covered {
        ui.label(
            egui::RichText::new(format!(
                "The rename includes ready games the filter is hiding: {}.",
                covered - shown_ready
            ))
            .size(page_kit::SMALL)
            .color(blue::WARN),
        );
    }
    let per_page = state.per_page();
    let pages = listed.len().div_ceil(per_page);
    state.page = state.page.min(pages.saturating_sub(1));
    if listed.len() > PAGE_SIZES[0] {
        pager(ui, state, pages, listed.len());
    }
    if pages > 1 {
        ui.label(
            egui::RichText::new(format!(
                "Rename covers every ticked game on all {pages} pages, not only this one."
            ))
            .size(page_kit::SMALL)
            .color(blue::SECONDARY_TEXT),
        );
    }
    let (line, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
    page_kit::paint_accent_rule(ui.painter(), line);
    crate::gui_v2::frame_watch::timed("rename headings", || column_headings(ui, state, &listed));
    ui.add_space(4.0);
    let mut asks = RowAsks::default();
    let mut rows = |ui: &mut egui::Ui, state: &mut RuleState, asks: &mut RowAsks| {
        if listed.is_empty() {
            ui.label(egui::RichText::new("No games match this filter.").size(page_kit::BODY));
        }
        // One width for every row of the list: a row measured from the room
        // its neighbour left over drifts right by the overflow of the one above.
        let list_width = ui.available_width();
        ui.data_mut(|data| data.insert_temp(egui::Id::new("rename-rows-width"), list_width));
        for index in listed
            .iter()
            .copied()
            .skip(state.page * per_page)
            .take(per_page)
        {
            row(ui, state, index, cover, asks);
        }
    };
    // A short window has one scroll, the page's own.
    if ui.ctx().screen_rect().height() < 900.0 {
        rows(ui, state, &mut asks);
    } else {
        let height = list_height(
            ui.clip_rect().bottom() - advice_room(ui.ctx()),
            ui.cursor().top(),
        );
        egui::ScrollArea::vertical()
            .id_salt("rename-rule-rows")
            .min_scrolled_height(LIST_MIN_HEIGHT)
            .max_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                // Rows scrolled away must not show through the headings.
                ui.visuals_mut().clip_rect_margin = 0.0;
                rows(ui, state, &mut asks);
            });
    }
    if let Some(ask) = asks.suggestion.take() {
        use super::suggestions::SuggestionAsk;
        match ask {
            // The person's own choice of this name: a typed name, never a
            // verified one, and not part of any "exact names" bulk action.
            SuggestionAsk::Accept(path, name)
                if state
                    .rows
                    .iter()
                    .any(|row| row.source == path && super::titles::row_title_only(row)) =>
            {
                state.titles.editing = Some((path, name));
            }
            SuggestionAsk::Accept(path, name) => {
                state.overrides.insert(path, NameSource::Typed(name));
                actions.rechoose = true;
            }
            SuggestionAsk::Reject(path, name) => state.suggestions.reject(&path, &name),
            SuggestionAsk::ChooseAnother(path) => state.open = Some(path),
        }
    }
    if let Some(ask) = asks.system.take() {
        state.system_asked = Some(ask);
    }
    if let Some((path, action)) = asks.reason.take() {
        use super::why_not_ready::WhyAction;
        match action {
            ReasonAction::LookAgain => actions.rechoose = true,
            ReasonAction::ScanFolder | ReasonAction::ReviewFolders => {
                state.why_asked = Some(WhyAction::Folders);
            }
            ReasonAction::ReviewMissing => state.why_asked = Some(WhyAction::CleanUp),
            ReasonAction::RecheckGame => state.why_asked = Some(WhyAction::Check(vec![path])),
            ReasonAction::ChooseAnotherName => state.open = Some(path),
        }
    }
    if let Some(edit) = asks.edit_title.take() {
        state.titles.editing = Some(edit);
    }
    if let Some(path) = asks.use_inside.take() {
        state.titles.detected.accept([path]);
    }
    if let Some((path, included)) = asks.include {
        if included {
            state.excluded.remove(&path);
        } else {
            state.excluded.insert(path);
        }
    }
    if let Some((path, candidate)) = asks.recheck {
        state.start_recheck(path, candidate);
    }
    if let Some((path, source)) = asks.chosen {
        state.overrides.insert(path, source);
        actions.rechoose = true;
    }
    if let Some((path, choice)) = asks.name_decision {
        // Nothing is saved where the library cannot be found; the page
        // then asks again next time, which is the safe side.
        if let Ok((database, _, _)) = state.locations() {
            if let Some(saved) =
                super::name_choice::decide(&mut state.saved_names, database, &path, choice)
            {
                state.row_due_when_saved(path, saved);
            }
            state.rows_made_again();
        }
    }
}

const PAGE_SIZES: [usize; 3] = [50, 100, 250];

/// Straight to any page, and how many rows each holds.
fn pager(ui: &mut egui::Ui, state: &mut RuleState, pages: usize, listed: usize) {
    ui.horizontal_wrapped(|ui| {
        let last = pages.saturating_sub(1);
        let step = |ui: &mut egui::Ui, on: bool, word: &str| {
            ui.add_enabled(on, egui::Button::new(word)).clicked()
        };
        if step(ui, state.page > 0, "First") {
            state.page = 0;
        }
        if step(ui, state.page > 0, "Previous page") {
            state.page -= 1;
        }
        ui.label("Page");
        let mut shown = state.page + 1;
        if ui
            .add(egui::DragValue::new(&mut shown).range(1..=pages.max(1)))
            .on_hover_text("Type a page number")
            .changed()
        {
            state.page = shown - 1;
        }
        ui.label(format!("of {pages} ({listed} games)"));
        if step(ui, state.page < last, "Next page") {
            state.page += 1;
        }
        if step(ui, state.page < last, "Last") {
            state.page = last;
        }
        let mut size = state.per_page();
        wrap_before(ui, 180.0);
        egui::ComboBox::from_id_salt("rename-page-size")
            .selected_text(format!("{size} per page"))
            .show_ui(ui, |ui| {
                for choice in PAGE_SIZES {
                    ui.selectable_value(&mut size, choice, format!("{choice} per page"));
                }
            });
        if size != state.per_page() {
            state.page_size = size;
            state.page = 0;
        }
    });
}

/// A drop-down does not move to the next line by itself in a wrapped row, and
/// would widen the whole page instead.
fn wrap_before(ui: &mut egui::Ui, width: f32) {
    if ui.available_size_before_wrap().x < width {
        ui.end_row();
    }
}

/// The row's chip: a game that waits only for a catalogue says so.
fn chip_for(row: &RuleRow, left_out: bool, no_catalogue: bool) -> (&'static str, Chip) {
    match row_chip(row, left_out) {
        ("Needs review", tone) if no_catalogue => ("Needs a catalogue", tone),
        chip => chip,
    }
}

/// The row's chip. A read-only game with a library title ready says so: it
/// is ready for a title change, not waiting for review.
fn chip_of(
    row: &RuleRow,
    left_out: bool,
    no_catalogue: bool,
    title_ready: bool,
) -> (&'static str, Chip) {
    if title_ready && !left_out {
        ("Title ready", Chip::Good)
    } else {
        chip_for(row, left_out, no_catalogue)
    }
}

/// The one-game way to read a settled game again, in the row's details.
const READ_AGAIN: &str = "Read this file again";

/// The person answered "Keep the current name" for this game, and that answer
/// still stands: it is counted under "Keeps its name" and nothing is open.
pub(super) fn kept_by_choice(state: &RuleState, row: &RuleRow) -> bool {
    row.preview.is_err()
        && row.refusal.is_none()
        && super::name_choice::standing(&state.saved_names, &row.source)
            == Some(&archivefs_core::dat::name_preference::OwnerChoice::KeepCurrent)
}

/// The chip with what the shared check state says: a game that was checked
/// and is in no list says so, and is never shown as waiting for its check.
fn checked_chip(
    group: Option<super::NotReady>,
    chip: (&'static str, Chip),
    kept: bool,
) -> (&'static str, Chip) {
    match (group, chip.0) {
        (_, "Needs review") if kept => ("Your choice", Chip::Neutral),
        (
            Some(group @ super::NotReady::OutOfReach),
            "Awaiting first check" | "Needs review" | "Needs a catalogue",
        ) => (group.chip(), Chip::Neutral),
        (
            Some(
                group @ (super::NotReady::AwaitingFirstCheck
                | super::NotReady::CheckedBefore
                | super::NotReady::OnNetwork
                | super::NotReady::VerificationRequired
                | super::NotReady::CheckedNoMatch
                | super::NotReady::NoSuitableCatalogue),
            ),
            "Awaiting first check" | "Needs review",
        ) => (group.chip(), Chip::Neutral),
        _ => chip,
    }
}

/// What the list of games the person must look at is called: when the only
/// thing missing is a catalogue, that is what it says.
fn review_word(state: &RuleState) -> &'static str {
    if super::check_games::needs_a_catalogue(state) {
        "Needs a catalogue"
    } else {
        "Needs review"
    }
}

/// The row's state in words.
fn row_chip(row: &RuleRow, left_out: bool) -> (&'static str, Chip) {
    use archivefs_core::dat::rom_organisation::name_sources::RenameGroup as G;
    if unchanged(row) {
        ("No change needed", Chip::Neutral)
    } else if row.preview.is_err() && super::row_group(row) == G::LeftAsIs {
        ("Left as it is", Chip::Neutral)
    } else if row.preview.is_err() && super::row_group(row) == G::NotCheckedYet {
        ("Awaiting first check", Chip::Neutral)
    } else if let Err(why) = &row.preview
        && super::row_group(row) == G::CheckedBefore
    {
        use archivefs_core::dat::rom_organisation::name_sources as names;
        // A match stays shown as one while it waits for its next check.
        if names::is_checked_before_verified(why) {
            ("Verified before", Chip::Good)
        } else if names::is_checked_before_file_changed(why) {
            ("File changed", Chip::Neutral)
        } else {
            ("Checked before", Chip::Neutral)
        }
    } else if row.preview.is_err() && super::row_group(row) == G::CannotRenameHere {
        ("Cannot be renamed here", Chip::Neutral)
    } else if keeps_name(row) {
        ("Keeps its name", Chip::Neutral)
    } else if row.preview.is_err() {
        ("Needs review", Chip::Attention)
    } else if left_out {
        ("Left out", Chip::Neutral)
    } else if from_catalogue(row) {
        ("Catalogue match", Chip::Good)
    } else {
        ("Your choice", Chip::Good)
    }
}

/// The widths of a row's columns, shared with the headings.
struct Columns {
    current: f32,
    new: f32,
}

const CHECK: f32 = 28.0;
const COVER_WIDE: f32 = 66.0;
const ROW: f32 = 44.0;
/// Spare width, so a row never grows wider than the one above it.
const SLACK: f32 = 24.0;
const SYSTEM: f32 = 128.0;
/// Wide enough for the longest word, "No change needed".
const STATUS: f32 = 168.0;
const MORE: f32 = 40.0;
const SPACE: f32 = 10.0;

/// `None` when the row is too narrow for columns.
fn columns(width: f32) -> Option<Columns> {
    let fixed = CHECK + COVER_WIDE + 28.0 + SYSTEM + STATUS + MORE + 7.0 * SPACE + SLACK;
    let free = width - fixed;
    (free >= 320.0).then_some(Columns {
        current: free * 0.44,
        new: free * 0.56,
    })
}

fn cell(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 0.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_width(width);
            add(ui);
        },
    );
}

const HEADING: f32 = 28.0;

/// A column of exactly `width`, its content centred top to bottom.
fn slot<R>(ui: &mut egui::Ui, width: f32, height: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.allocate_ui_with_layout(
        egui::vec2(width, height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_size(egui::vec2(width, height));
            add(ui)
        },
    )
    .inner
}

/// One control of a row, centred against the cover.
fn middle<R>(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    slot(ui, width, ROW, add)
}

fn column_headings(ui: &mut egui::Ui, state: &mut RuleState, listed: &[usize]) {
    let renamable: Vec<&std::path::PathBuf> = listed
        .iter()
        .map(|index| &state.rows[*index])
        .filter(|row| row.preview.is_ok())
        .map(|row| &row.source)
        .collect();
    let mut all =
        !renamable.is_empty() && renamable.iter().all(|path| !state.excluded.contains(*path));
    let layout = columns(ui.available_width() - 20.0);
    let mut change = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = SPACE;
        ui.add_space(9.0);
        let response = slot(ui, CHECK, HEADING, |ui| {
            ui.add_enabled(
                !renamable.is_empty(),
                egui::Checkbox::without_text(&mut all),
            )
        });
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::Checkbox,
                true,
                all,
                "Select all listed games",
            )
        });
        let response = response
            .on_hover_text("Ticks every listed game, on every page. Bulk actions can do one page.");
        if response.changed() {
            change = Some(all);
        }
        let heading = |ui: &mut egui::Ui, width: f32, text: &str| {
            slot(ui, width, HEADING, |ui| {
                ui.label(
                    egui::RichText::new(text)
                        .size(page_kit::SMALL)
                        .color(blue::DIM_TEXT),
                );
            });
        };
        if let Some(c) = &layout {
            heading(ui, COVER_WIDE, "Preview");
            heading(ui, c.current, "Current name");
            heading(ui, 28.0, "");
            heading(ui, c.new, "New name");
            heading(ui, SYSTEM, "System");
            heading(ui, STATUS, "Status");
        }
    });
    if let Some(include) = change {
        include_rows(state, listed, include);
    }
}

fn pill_label(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new()
        .fill(blue::CARD_SURFACE_TOP)
        .stroke(egui::Stroke::new(1.0_f32, blue::BORDER_STRONG))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.add(egui::Label::new(egui::RichText::new(text).size(page_kit::SMALL)).truncate());
        });
}

fn size_words(bytes: u64) -> String {
    let mut value = bytes as f64;
    for unit in ["B", "KB", "MB"] {
        if value < 1024.0 {
            return if unit == "B" {
                format!("{bytes} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} GB")
}

fn row(
    ui: &mut egui::Ui,
    state: &mut RuleState,
    index: usize,
    cover: &mut CoverPainter<'_>,
    asks: &mut RowAsks,
) {
    let platform = state.platform_of(&state.rows[index].source).to_owned();
    let row = &state.rows[index];
    let left_out = state.excluded.contains(&row.source);
    let open = state.open.as_ref() == Some(&row.source);
    let keep_title = state.keep_title;
    // Worked out here: the row's closures borrow parts of the page state.
    let group_now = super::not_ready(state, row);
    let settled = super::settled_against_current_lists(state, row);
    let kept = kept_by_choice(state, row);
    // What the last check found for this game, in plain words.
    let checked = state.check_games.outcome_of(&row.source).map(|outcome| {
        outcome.row_text_for((!platform.is_empty()).then(|| display_name_for(&platform)))
    });
    // No installed catalogue covers this game's system: said on the row
    // before any check, which could only say the same.
    let no_catalogue = checked.is_none() && super::check_games::waits_for_catalogue(state, row);
    let checked = if no_catalogue {
        Some("Needs a catalogue: none is installed for this game's system".to_string())
    } else {
        checked
    };
    let checked = checked.as_deref();
    let no_catalogue = no_catalogue
        || matches!(
            state.check_games.outcome_of(&row.source),
            Some(super::check_games::GameOutcome::NeedsCatalogue(_))
        );
    let not_in_any_list = no_catalogue
        || matches!(
            state.check_games.outcome_of(&row.source),
            Some(
                super::check_games::GameOutcome::NotInCatalogue
                    | super::check_games::GameOutcome::KindNotListed
                    | super::check_games::GameOutcome::NotProvenByLists
            )
        );
    // A game in a collection archive offers a new title, never a new file name.
    let collection = super::titles::row_title_only(row);
    let title = super::titles::new_title(row, state.effective_kind(), &state.titles);
    let inside = (!kept)
        .then(|| super::titles::inside_to_offer(row, state.effective_kind(), &state.titles))
        .flatten();
    let waits = (!kept)
        .then(|| super::titles::open_offer(state, row))
        .flatten()
        .map(|offer| super::titles::why_it_waits(row, offer))
        .filter(|why| !why.is_empty());
    let new_name = |ui: &mut egui::Ui, asks: &mut RowAsks| {
        if kept {
            // Answered: nothing is open, so no reason and no warning colour.
            ui.label(
                egui::RichText::new("Keeps its name")
                    .size(page_kit::BODY)
                    .color(blue::SECONDARY_TEXT),
            );
        } else if !collection {
            if let Some(action) = proposed_name(ui, row, keep_title, checked) {
                asks.reason = Some((row.source.clone(), action));
            }
            if super::titles::offer_own_title(ui, row, title.as_ref(), not_in_any_list) {
                let text = title.as_ref().map_or(row.title.as_str(), |new| new.text());
                asks.edit_title = Some((row.source.clone(), text.to_owned()));
            }
        } else if super::titles::cell(ui, row, title.as_ref(), checked) {
            let text = title.as_ref().map_or(row.title.as_str(), |new| new.text());
            asks.edit_title = Some((row.source.clone(), text.to_owned()));
        }
        if let Some(inside) = &inside
            && super::titles::offer_inside(ui, inside)
        {
            asks.use_inside = Some(row.source.clone());
        }
        if let Some(why) = waits {
            ui.label(
                egui::RichText::new(why)
                    .size(page_kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
        }
    };
    // Worked out before the row borrows the page state for its own use.
    let system_offer = needs_review(row).then(|| {
        (
            state.moved_system.get(&row.source).copied(),
            super::other_system::other_system_hint(state, row),
        )
    });
    let mut toggle = false;
    ui.push_id(&row.source, |ui| {
        let edge = if needs_review(row) && !kept {
            blue::WARN
        } else if kept || left_out || unchanged(row) || keeps_name(row) {
            blue::BORDER_STRONG
        } else {
            blue::VIOLET
        };
        egui::Frame::new()
            .fill(blue::INSET)
            .stroke(egui::Stroke::new(1.0_f32, edge.gamma_multiply(0.6)))
            .corner_radius(10)
            .inner_margin(egui::Margin::symmetric(8, 3))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing = egui::vec2(SPACE, 2.0);
                ui.spacing_mut().interact_size.y = 28.0;
                // Frame margin (8 + 8) and stroke (1 + 1) of this row.
                let row_width = ui
                    .data(|data| data.get_temp::<f32>(egui::Id::new("rename-rows-width")))
                    .map_or_else(|| ui.available_width(), |width| width - 18.0);
                let layout = columns(row_width);
                ui.horizontal_top(|ui| {
                    middle(ui, CHECK, |ui| {
                        include_box(ui, row, left_out, title.is_some(), asks)
                    });
                    let size = cover(ui, &row.source, &row.title, &platform);
                    if let Some(c) = &layout {
                        cell(ui, c.current, |ui| current_name(ui, row, size, &platform));
                        middle(ui, 28.0, neon::arrow);
                        if !collection && inside.is_none() && one_line(row, keep_title) {
                            middle(ui, c.new, |ui| new_name(ui, asks));
                        } else {
                            cell(ui, c.new, |ui| new_name(ui, asks));
                        }
                        middle(ui, SYSTEM, |ui| {
                            if !platform.is_empty() {
                                pill_label(ui, display_name_for(&platform));
                            }
                        });
                        middle(ui, STATUS, |ui| {
                            let (word, tone) = checked_chip(
                                group_now,
                                chip_of(row, left_out, no_catalogue, collection && title.is_some()),
                                kept,
                            );
                            page_kit::status_chip(ui, word, tone);
                        });
                        toggle =
                            middle(ui, MORE, |ui| more_button(ui, &row_facts(row, keep_title)));
                    } else {
                        ui.vertical(|ui| {
                            current_name(ui, row, size, &platform);
                            new_name(ui, asks);
                            ui.horizontal_wrapped(|ui| {
                                let (word, tone) = checked_chip(
                                    group_now,
                                    chip_of(
                                        row,
                                        left_out,
                                        no_catalogue,
                                        collection && title.is_some(),
                                    ),
                                    kept,
                                );
                                page_kit::status_chip(ui, word, tone);
                                if !platform.is_empty() {
                                    pill_label(ui, display_name_for(&platform));
                                }
                                toggle = more_button(ui, &row_facts(row, keep_title));
                            });
                        });
                    }
                });
                // A game that needs review shows its offered names at once, and
                // so does one whose title alone can change; the typed name and
                // the full facts open with the row's button.
                let titled = collection && keeps_name(row);
                // Names saved by the check count too: the preview of a game
                // its lists disagree about offers none itself.
                let as_chosen = super::name_choice::ready_as_chosen(&state.saved_names, row);
                let saved_names =
                    as_chosen || (needs_review(row) && state.saved_names.contains_key(&row.source));
                if saved_names
                    || (!row.candidates.is_empty() && (open || needs_review(row) || titled))
                {
                    // One offer per line: a long catalogue name wraps inside its
                    // button instead of widening the page past the window (the
                    // Rename button and the status column were cut off).
                    let saved = state.saved_names.get(&row.source);
                    let standing = super::name_choice::standing(&state.saved_names, &row.source);
                    let choosing = as_chosen
                        || (needs_review(row)
                            && (saved.is_some() || super::name_choice::applies(row)));
                    if let (true, Some(choice)) = (choosing, standing) {
                        // Answered before and nothing changed since: said in
                        // one line, and not asked again (owner 2027-01-01).
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(super::name_choice::answered_words(choice))
                                    .size(page_kit::SMALL)
                                    .color(blue::SECONDARY_TEXT),
                            );
                            if ui.small_button(super::name_choice::ASK_AGAIN).clicked() {
                                asks.name_decision = Some((row.source.clone(), None));
                            }
                        });
                    } else if choosing {
                        // Names its catalogues disagree about: side by side,
                        // with the three answers.
                        let names = match saved {
                            Some(game) => super::name_choice::shown_saved(game),
                            None => super::name_choice::shown_row(row),
                        };
                        use archivefs_core::dat::name_preference::OwnerChoice;
                        let answer = super::name_choice::show(ui, &names);
                        let choice = match answer {
                            Some(super::name_choice::Answer::Use(at)) => {
                                // The preview's own name of the same words is
                                // the one the rename can apply.
                                if let Some(candidate) =
                                    row.candidates.iter().find(|c| c.stem == names[at].name)
                                {
                                    asks.chosen = Some((
                                        row.source.clone(),
                                        NameSource::Candidate(candidate.clone()),
                                    ));
                                }
                                saved
                                    .and_then(|game| game.candidates.get(at))
                                    .map(|candidate| OwnerChoice::Use(candidate.key()))
                            }
                            Some(super::name_choice::Answer::KeepCurrent) => {
                                if saved.is_none() {
                                    asks.include = Some((row.source.clone(), false));
                                }
                                Some(OwnerChoice::KeepCurrent)
                            }
                            Some(super::name_choice::Answer::Later) => Some(OwnerChoice::Deferred),
                            None => None,
                        };
                        if let (Some(choice), true) = (choice, saved.is_some()) {
                            asks.name_decision = Some((row.source.clone(), Some(choice)));
                        }
                    } else {
                        ui.vertical(|ui| {
                            for candidate in &row.candidates {
                                offer(ui, row, candidate, asks);
                            }
                        });
                    }
                }
                if needs_review(row)
                    && let Some(ask) =
                        super::suggestions::show(ui, &row.source, &state.suggestions, collection)
                {
                    asks.suggestion = Some(ask);
                }
                if let Some((moved, hint)) = &system_offer
                    && let Some(ask) = other_system_offer(ui, row, *moved, hint.as_ref())
                {
                    asks.system = Some(ask);
                }
                if open {
                    for line in row_facts(row, keep_title) {
                        ui.label(egui::RichText::new(line).size(page_kit::SMALL));
                    }
                    // Never a dead end: one game can be read again when the
                    // person knows something the program does not. Only
                    // here, for one game, never as a bulk default.
                    if settled {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(super::ALREADY_CHECKED).size(page_kit::SMALL),
                            );
                            if ui
                                .small_button(READ_AGAIN)
                                .on_hover_text(
                                    "Reads this one game and compares it with your lists again. \
                                     Use it when you know the file or a list has changed.",
                                )
                                .clicked()
                            {
                                asks.reason = Some((row.source.clone(), ReasonAction::RecheckGame));
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        let typed = state.typing.entry(row.source.clone()).or_default();
                        ui.add(
                            egui::TextEdit::singleline(typed)
                                .hint_text("or type a name for this game")
                                .desired_width(320.0),
                        );
                        if !typed.trim().is_empty() && ui.button("Use typed name").clicked() {
                            asks.chosen = Some((
                                row.source.clone(),
                                NameSource::Typed(typed.trim().to_owned()),
                            ));
                        }
                    });
                }
            });
        ui.add_space(1.0);
    });
    if toggle {
        let path = state.rows[index].source.clone();
        state.open = (!open).then_some(path);
    }
}

/// A game whose evidence names another system: the evidence, and the move
/// for the person to choose (records only, never a file), or, once moved,
/// its Undo.
fn other_system_offer(
    ui: &mut egui::Ui,
    row: &RuleRow,
    moved: Option<&'static str>,
    hint: Option<&super::other_system::OtherSystem>,
) -> Option<super::other_system::SystemAsk> {
    use super::other_system::SystemAsk;
    if let Some(platform) = moved {
        let mut ask = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("Moved to {}.", display_name_for(platform)));
            if ui.button("Undo the move").clicked() {
                ask = Some(SystemAsk::Undo {
                    path: row.source.clone(),
                });
            }
        });
        return ask;
    }
    let hint = hint?;
    let mut ask = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(&hint.why).size(page_kit::SMALL));
        let words = format!("Move it to {}", display_name_for(hint.platform));
        if ui
            .button(&words)
            .on_hover_text(
                "Changes the system in your library only; no file is moved. Undo is here.",
            )
            .clicked()
        {
            ask = Some(SystemAsk::Move {
                path: row.source.clone(),
                platform: hint.platform,
            });
        }
    });
    ask
}

/// The one checkbox at a row's left; a row that cannot be renamed keeps the
/// space, so the columns line up.
fn include_box(
    ui: &mut egui::Ui,
    row: &RuleRow,
    left_out: bool,
    new_title: bool,
    asks: &mut RowAsks,
) {
    if row.preview.is_err() && !new_title {
        return;
    }
    let mut included = !left_out;
    let response = ui
        .add(egui::Checkbox::without_text(&mut included))
        .on_hover_text("Include in this rename");
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::Checkbox,
            true,
            included,
            "Include in this rename",
        )
    });
    if response.changed() {
        asks.include = Some((row.source.clone(), included));
    }
}

fn more_button(ui: &mut egui::Ui, facts: &[String]) -> bool {
    let mut words = vec!["Another name for this game, and the details".to_owned()];
    words.extend_from_slice(facts);
    ui.button("\u{2026}")
        .on_hover_text(words.join("\n"))
        .clicked()
}

/// The size, and for a Switch file or a PlayStation package whether it is a
/// base game, update or DLC.
fn under_name(path: &std::path::Path, size: Option<u64>, platform: &str) -> Option<String> {
    let kind = archivefs_core::dat::rom_organisation::switch_kind::kind_words(path, platform)
        .or_else(|| super::titles::package_kind_words(path).map(str::to_owned));
    let words: Vec<String> = size.map(size_words).into_iter().chain(kind).collect();
    (!words.is_empty()).then(|| words.join(" \u{b7} "))
}

fn current_name(ui: &mut egui::Ui, row: &RuleRow, size: Option<u64>, platform: &str) {
    ui.add(
        egui::Label::new(
            egui::RichText::new(&row.current)
                .size(page_kit::SMALL)
                .color(blue::BODY_TEXT),
        )
        .wrap(),
    );
    if let Some(words) = under_name(&row.source, size, platform) {
        ui.add(
            egui::Label::new(
                egui::RichText::new(words)
                    .size(page_kit::SMALL)
                    .color(blue::DIM_TEXT),
            )
            .wrap(),
        );
    }
}

/// Where the name comes from and everything the rename does with it.
fn row_facts(row: &RuleRow, keep_title: bool) -> Vec<String> {
    let Ok(preview) = &row.preview else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    if let Some(name) = &row.proposed {
        // "catalogue No-Intro" is the name of a list, not a sentence.
        let source = match name.label.strip_prefix("catalogue ") {
            Some(list) => format!("the {list} catalogue (a list of exact game names)"),
            None => name.label.clone(),
        };
        lines.push(format!("Name from: {source}"));
    }
    lines.push(format!("Library title shown: {}", row.title));
    lines.extend(preview_details(preview, keep_title));
    lines
}

/// Nothing to say under the new name.
fn one_line(row: &RuleRow, keep_title: bool) -> bool {
    match &row.preview {
        Ok(preview) => preview_details(preview, keep_title).len() <= 1,
        Err(_) => unchanged(row) || keeps_name(row),
    }
}

fn proposed_name(
    ui: &mut egui::Ui,
    row: &RuleRow,
    keep_title: bool,
    checked: Option<&str>,
) -> Option<ReasonAction> {
    match &row.preview {
        Ok(preview) => {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(&preview.new_file_name)
                        .size(page_kit::BODY)
                        .strong()
                        .color(blue::PRIMARY_TEXT),
                )
                .wrap(),
            );
            // Folders, discs and saves differ by game, so they stay in sight.
            // The last line, about the library title, is the same on every row.
            let lines = preview_details(preview, keep_title);
            for line in &lines[..lines.len().saturating_sub(1)] {
                ui.label(egui::RichText::new(line).size(page_kit::SMALL));
            }
        }
        Err(why) if unchanged(row) => {
            ui.label(
                egui::RichText::new(why)
                    .size(page_kit::SMALL)
                    .color(blue::DIM_TEXT),
            );
        }
        // Why is said once above the list.
        Err(why) if keeps_name(row) => {
            ui.label(
                egui::RichText::new("Keeps its file name")
                    .size(page_kit::SMALL)
                    .color(blue::DIM_TEXT),
            )
            .on_hover_text(why);
        }
        Err(why) => {
            // The same long explanation on every row buries the list: say it
            // in one line and keep the full wording a hover away.
            const NOT_CHECKED: &str = "No verified catalogue name for this game yet";
            let (text, full) = if why.starts_with(NOT_CHECKED) && checked.is_some() {
                (
                    checked.unwrap_or_default().to_string(),
                    Some(why.to_string()),
                )
            } else if why.starts_with(NOT_CHECKED) {
                (
                    "Not renamed: awaiting first check".to_string(),
                    Some(why.to_string()),
                )
            } else if archivefs_core::dat::rom_organisation::name_sources::is_checked_before(why) {
                (checked.unwrap_or(why).to_string(), Some(why.to_string()))
            } else {
                return not_renamed(ui, why);
            };
            let response = ui.add(
                egui::Label::new(
                    egui::RichText::new(text)
                        .size(page_kit::SMALL)
                        .color(blue::WARN),
                )
                .wrap(),
            );
            if let Some(full) = full {
                response.on_hover_text(full);
            }
        }
    }
    None
}

/// The button for what a reason says can be done.
fn action_words(action: ReasonAction) -> &'static str {
    match action {
        ReasonAction::LookAgain => "Look again",
        ReasonAction::ScanFolder => "Scan its folder",
        ReasonAction::ReviewFolders => "Open Game folders",
        ReasonAction::ReviewMissing => "See missing games",
        ReasonAction::RecheckGame => "Check this game again",
        ReasonAction::ChooseAnotherName => "Choose another name",
    }
}

/// Why this game is not renamed, that nothing was changed, what can be done,
/// and the developer's words folded away.
fn not_renamed(ui: &mut egui::Ui, why: &str) -> Option<ReasonAction> {
    let reason = Reason::read(why);
    let mut text = format!("Not renamed: {}", reason.said);
    if !text.to_lowercase().contains("nothing was changed") {
        if !text.ends_with(['.', '!', '?']) {
            text.push('.');
        }
        text.push_str(" Nothing was changed.");
    }
    ui.add(
        egui::Label::new(
            egui::RichText::new(text)
                .size(page_kit::SMALL)
                .color(blue::WARN),
        )
        .wrap(),
    );
    let mut asked = None;
    if !reason.actions.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for action in &reason.actions {
                if ui.button(action_words(*action)).clicked() {
                    asked = Some(*action);
                }
            }
        });
    }
    if let Some(technical) = &reason.technical {
        egui::CollapsingHeader::new("Technical details")
            .id_salt("why-not-renamed")
            .show(ui, |ui| {
                ui.label(egui::RichText::new(technical).size(page_kit::SMALL));
            });
    }
    asked
}

fn offer(ui: &mut egui::Ui, row: &RuleRow, candidate: &CandidateName, asks: &mut RowAsks) {
    if candidate.status == CandidateStatus::RecheckRequired {
        if ui
            .add(
                egui::Button::new(format!(
                    "Recheck \"{}\" ({})",
                    candidate.stem, candidate.label
                ))
                .wrap(),
            )
            .clicked()
        {
            asks.recheck = Some((row.source.clone(), candidate.clone()));
        }
    } else if ui
        .add(egui::Button::new(format!("Use \"{}\" ({})", candidate.stem, candidate.label)).wrap())
        .clicked()
    {
        asks.chosen = Some((row.source.clone(), NameSource::Candidate(candidate.clone())));
    }
}

/// Mr Wizzy's line, from the counts on this page.
fn advice(ui: &mut egui::Ui, state: &mut RuleState, busy: bool, actions: &mut CardActions) {
    let unchecked = crate::gui_v2::frame_watch::timed("advice: unchecked", || unchecked(state));
    let ready = state.ready_count();
    let review = crate::gui_v2::frame_watch::timed("advice: review count", || {
        count(state, RowFilter::Review)
    });
    let exact = crate::gui_v2::frame_watch::timed("advice: exact names", || exact_names(state));
    let carrying = state.check_games.carrying_over()
        && matches!(state.effective_kind(), super::RuleKind::Catalogue)
        && !state.memoised("advice:carrying".to_owned(), || {
            super::check_games::unchecked_paths_whenever(
                &state.rows,
                &state.excluded,
                &state.check_games,
            )
            .is_empty()
        });
    let words = match (ready, review) {
        _ if carrying && ready > 0 => format!(
            "I have new names for {}. {}",
            games_word(ready),
            super::check_games::CARRYING_OVER
        ),
        _ if carrying => super::check_games::CARRYING_OVER.to_owned(),
        _ if state.waiting_for_text().is_some() && ready == 0 => {
            "No rule is entered yet, so there are no new names. Type it above, or use the catalogue names."
                .to_owned()
        }
        (0, 0) if arcade_words(state).is_some() => arcade_words(state).unwrap_or_default(),
        (0, 0) => state.memoised("kept".to_owned(), || kept_names(state)).map_or_else(
            || "Nothing is waiting to be renamed.".to_owned(),
            |[line, _]| line,
        ),
        (0, review) => {
            format!(
                "{} need your attention before anything can be renamed.",
                games_word(review)
            )
        }
        (ready, 0) => format!(
            "I have new names for {}. Check them, then rename.",
            games_word(ready)
        ),
        (ready, review) => format!(
            "I have new names for {}. Look at the {review} that {} your attention, or rename the ready ones now.",
            games_word(ready),
            if review == 1 { "needs" } else { "need" }
        ),
    };
    // Games only a check can name: say what to do and offer it.
    let words =
        if unchecked.is_empty() || !matches!(state.effective_kind(), super::RuleKind::Catalogue) {
            words
        } else {
            let platform = state.memoised("advice:one system".to_owned(), || {
                let systems: std::collections::BTreeSet<&str> = unchecked
                    .iter()
                    .map(|path| state.platform_of(path))
                    .filter(|platform| !platform.is_empty())
                    .collect();
                (systems.len() == 1)
                    .then(|| systems.into_iter().next())
                    .flatten()
                    .map(str::to_owned)
            });
            let platform = platform.as_deref().map(display_name_for);
            let line = if super::check_games::needs_a_catalogue(state) {
                super::check_games::no_catalogue_wizzy_line(unchecked.len())
            } else {
                super::check_games::wizzy_line(
                    unchecked.len(),
                    platform,
                    count(state, RowFilter::NotChecked) + count(state, RowFilter::OnNetwork) == 0,
                )
            };
            if ready > 0 {
                format!("I have new names for {}. {line}", games_word(ready))
            } else {
                line
            }
        };
    let words = if exact.is_empty() {
        words
    } else {
        format!(
            "{words} {} {} one exact verified catalogue name that is not used yet.",
            games_word(exact.len()),
            if exact.len() == 1 { "has" } else { "have" }
        )
    };
    neon::wiz_panel(ui, state.mascot, &words, None);
    if matches!(state.effective_kind(), super::RuleKind::Catalogue)
        && !super::check_games::needs_a_catalogue(state)
        && super::check_games::show(ui, state, unchecked.len(), state.busy())
    {
        actions.check_games = true;
    }
    // The same actions as Bulk actions, one click from Mr Wizzy's words.
    if !exact.is_empty() || review > 0 {
        ui.horizontal_wrapped(|ui| {
            if !exact.is_empty()
                && ui
                    .add_enabled(
                        !busy,
                        egui::Button::new(format!("Accept {} exact names", exact.len())),
                    )
                    .on_hover_text(
                        "Uses the one verified catalogue name for each of these games, on every page. Nothing is renamed until you press Rename.",
                    )
                    .clicked()
            {
                for (path, name) in exact_names_to_accept(state) {
                    state.overrides.insert(path, NameSource::Candidate(name));
                }
                actions.rechoose = true;
            }
            if review > 0
                && ui
                    .button(format!("Review the {review} that need attention"))
                    .clicked()
            {
                set_filter(state, RowFilter::Review);
            }
        });
    }
}

#[cfg(test)]
mod explain_tests {
    use super::*;

    #[test]
    fn every_unavailable_button_says_why_and_what_to_do() {
        assert!(
            preview_blocked_reason(true, true)
                .unwrap()
                .contains("still working")
        );
        assert!(
            preview_blocked_reason(false, false)
                .unwrap()
                .contains("Choose games")
        );
        assert_eq!(preview_blocked_reason(false, true), None);
        assert!(
            rename_blocked_reason(0, false)
                .unwrap()
                .contains("Check the games first")
        );
        assert!(
            rename_blocked_reason(5, true)
                .unwrap()
                .contains("still working")
        );
        assert_eq!(rename_blocked_reason(3, false), None);
    }

    #[test]
    fn each_naming_method_has_a_real_example() {
        for kind in [
            RuleKind::FindReplace,
            RuleKind::Template,
            RuleKind::Cleanup,
            RuleKind::Catalogue,
        ] {
            let example = method_example(kind);
            assert!(
                example.starts_with("Example:") && example.contains("becomes"),
                "{example}"
            );
        }
    }
}

#[cfg(test)]
mod reason_tests {
    use super::*;
    use archivefs_core::plain_reason::Refusal;

    fn shown(why: &str) -> String {
        let mut text = String::new();
        let output = egui::Context::default().run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                not_renamed(ui, why);
            });
        });
        for shape in &output.shapes {
            if let egui::Shape::Text(shape) = &shape.shape {
                text.push_str(shape.galley.text());
                text.push('\n');
            }
        }
        text
    }

    #[test]
    fn every_library_refusal_shows_plain_words_buttons_and_a_closed_fold() {
        for refusal in Refusal::ALL {
            let text = shown(&refusal.say("catalogue association changed"));
            let words = text.replace('\n', " ");
            assert!(words.contains(refusal.what()), "{text}");
            assert!(words.contains(refusal.why()), "{text}");
            assert!(words.contains("Nothing was changed."), "{text}");
            assert!(words.contains("Technical details"), "{text}");
            for action in refusal.actions() {
                assert!(words.contains(action_words(*action)), "{text}");
            }
            assert!(!words.contains("association"), "closed until asked: {text}");
            assert!(!words.contains("[reason:"), "{text}");
        }
    }

    #[test]
    fn an_older_reason_keeps_its_words_and_says_nothing_was_changed_once() {
        let text = shown("The folder already has that name. Nothing was changed.");
        assert_eq!(text.matches("Nothing was changed").count(), 1, "{text}");
        assert!(!text.contains("Technical details"), "{text}");
    }
}

#[cfg(test)]
mod offer_layout_tests {
    use super::*;
    use archivefs_core::dat::rom_organisation::name_sources::CandidateStatus;

    fn row_with(candidate: CandidateName) -> RuleRow {
        RuleRow {
            source: std::path::PathBuf::from("/library/game.gba"),
            title: "game".into(),
            current: "game.gba".into(),
            proposed: None,
            agreed: None,
            candidates: vec![candidate],
            preview: Err("Needs a choice.".into()),
            refusal: None,
        }
    }

    #[test]
    fn a_switch_file_says_what_it_is_under_its_name() {
        let under = |name: &str, platform: &str| {
            under_name(&std::path::Path::new("/library").join(name), None, platform)
        };
        assert!(
            under("Made Up Game [0100AAAAAAAA8800][v65536].nsp", "Switch")
                .unwrap()
                .starts_with("Update")
        );
        assert_eq!(
            under("Made Up Game.nsp", "Switch").as_deref(),
            Some("Kind not known from the name")
        );
        assert_eq!(under("Made Up Game.nsp", "PS4"), None);
    }

    #[test]
    fn a_package_says_what_it_is_under_its_name_once_the_worker_read_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("Made Up.pkg");
        std::fs::write(&path, b"not a package").unwrap();
        assert_eq!(under_name(&path, None, "PS4"), None, "never read here");
        let mut row = row_with(CandidateName {
            stem: "Made Up".into(),
            label: "catalogue Made Up".into(),
            status: CandidateStatus::Applicable,
            audited: None,
            disc_tracks: Vec::new(),
        });
        row.source = path.clone();
        super::super::titles::read_package_kinds(&[row]);
        assert_eq!(
            under_name(&path, None, "PS4").as_deref(),
            Some("Kind not known")
        );
    }

    /// A filter that does not fit goes to the next row whole: its words are
    /// never broken into a tall sliver at the edge of the page.
    #[test]
    fn filters_go_to_the_next_row_whole() {
        let ctx = egui::Context::default();
        let mut state = RuleState::default();
        for room in [430.0_f32, 620.0, 760.0] {
            let mut size = egui::Vec2::ZERO;
            let mut output = egui::FullOutput::default();
            for _ in 0..2 {
                output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1280.0, 720.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            ui.allocate_ui(egui::vec2(room, 600.0), |ui| {
                                size = ui
                                    .vertical(|ui| filter_tabs(ui, &mut state, true, true))
                                    .response
                                    .rect
                                    .size();
                            });
                        });
                    },
                );
            }
            assert!(size.x <= room + 1.0, "{size:?} in {room}");
            let mut pills = 0;
            for shape in &output.shapes {
                if let egui::Shape::Text(text) = &shape.shape
                    && text.galley.text().ends_with(')')
                {
                    pills += 1;
                    assert_eq!(text.galley.rows.len(), 1, "{:?}", text.galley.text());
                }
            }
            assert!(pills >= 4, "the filters are drawn: {pills}");
        }
    }

    /// An offered catalogue name far longer than the page wraps inside its
    /// button: it never makes the page wider than the window.
    #[test]
    fn a_long_offered_name_wraps_inside_the_page() {
        let stem = "Made Up Pack! - Imaginary Missions - Emergency Response + Air, Land and Sea Rescue (USA) - and some more words to be sure";
        let candidate = CandidateName {
            stem: stem.into(),
            label: "catalogue No-Intro: Nintendo - Game Boy Advance".into(),
            status: CandidateStatus::Applicable,
            audited: None,
            disc_tracks: Vec::new(),
        };
        let row = row_with(candidate.clone());
        let ctx = egui::Context::default();
        let room = 520.0_f32;
        let mut right = 0.0_f32;
        for _ in 0..2 {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280.0, 720.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.allocate_ui(egui::vec2(room, 600.0), |ui| {
                            let left = ui.min_rect().left();
                            let mut asks = RowAsks::default();
                            ui.vertical(|ui| offer(ui, &row, &candidate, &mut asks));
                            right = ui.min_rect().right() - left;
                        });
                    });
                },
            );
        }
        assert!(right <= room + 1.0, "the offer is {right} wide in {room}");
    }
}

#[cfg(test)]
mod empty_rule_and_bulk_names_tests {
    use super::super::RuleKind;
    use super::*;

    fn name(stem: &str, status: CandidateStatus) -> CandidateName {
        CandidateName {
            stem: stem.into(),
            label: "catalogue Made Up".into(),
            status,
            audited: None,
            disc_tracks: Vec::new(),
        }
    }

    fn game(file: &str, agreed: Option<CandidateName>) -> RuleRow {
        RuleRow {
            source: std::path::PathBuf::from(format!("/library/{file}")),
            title: file.into(),
            current: file.into(),
            proposed: None,
            agreed,
            candidates: Vec::new(),
            preview: Err("Not renamed.".into()),
            refusal: None,
        }
    }

    #[test]
    fn a_rule_with_no_text_asks_once_and_the_catalogue_name_is_used_meanwhile() {
        let mut state = RuleState {
            kind: RuleKind::FindReplace,
            ..Default::default()
        };
        assert_eq!(state.waiting_for_text(), Some("Type the text to find."));
        assert_eq!(state.effective_kind(), RuleKind::Catalogue);
        assert!(matches!(state.source(), NameSource::Catalogue));
        state.find = "_".into();
        assert_eq!(state.waiting_for_text(), None);
        assert_eq!(state.effective_kind(), RuleKind::FindReplace);
        assert!(matches!(state.source(), NameSource::FindReplace { .. }));

        state.kind = RuleKind::Template;
        state.template = "  ".into();
        assert!(state.waiting_for_text().is_some());
        assert_eq!(state.effective_kind(), RuleKind::Catalogue);
        state.template = "{title}".into();
        assert_eq!(state.waiting_for_text(), None);
    }

    #[test]
    fn a_verified_read_only_game_is_ready_for_a_title_change_not_waiting_for_review() {
        let mut row = game(
            "Alone in the Dark (Europe).zip",
            Some(name(
                "Alone in the Dark (Europe) (En,Fr)",
                CandidateStatus::Applicable,
            )),
        );
        row.source = std::path::PathBuf::from("/ratarmount/saturn/Alone in the Dark (Europe).zip");
        row.preview =
            Err(archivefs_core::dat::rom_organisation::name_sources::IN_COLLECTION_ARCHIVE.into());
        let mut state = RuleState {
            kind: RuleKind::Catalogue,
            ..Default::default()
        };
        state.rows = vec![row.clone(), game("never_checked.zip", None)];
        assert!(
            state.title_ready(&state.rows[0]),
            "verified name differs from the title"
        );
        assert!(!state.title_ready(&state.rows[1]));
        // Not a file rename and not a review: the file keeps its name.
        assert!(!needs_review(&state.rows[0]) && keeps_name(&state.rows[0]));
        assert_eq!(
            state.ready_count(),
            0,
            "the Rename button counts files only"
        );
        assert_eq!(count(&state, RowFilter::Titles), 1);
        assert_eq!(count(&state, RowFilter::BetterTitles), 1);
        assert_eq!(
            chip_of(&state.rows[0], false, false, true),
            ("Title ready", Chip::Good)
        );
        // Left out, it is no longer ready.
        state.excluded.insert(state.rows[0].source.clone());
        assert_eq!(count(&state, RowFilter::Titles), 0);
        assert_eq!(count(&state, RowFilter::BetterTitles), 0);
    }

    #[test]
    fn a_suggested_name_is_a_group_of_its_own_and_never_an_exact_name() {
        use super::super::suggestions::{NameSuggestion, SuggestionClass};
        let mut state = RuleState {
            kind: RuleKind::Cleanup,
            ..Default::default()
        };
        state.rows = vec![game("fable_usa.iso", None), game("other.iso", None)];
        assert_eq!(count(&state, RowFilter::Guessed), 0);
        state.suggestions.set(std::collections::HashMap::from([(
            std::path::PathBuf::from("/library/fable_usa.iso"),
            vec![NameSuggestion {
                name: "Fable (USA)".into(),
                source_id: "redump-xbox".into(),
                source_label: "Redump Xbox".into(),
                reasons: vec!["same title apart from region".into()],
                class: SuggestionClass::Likely,
                system: None,
            }],
        )]));
        assert_eq!(count(&state, RowFilter::Guessed), 1);
        state.filter = RowFilter::Guessed;
        assert_eq!(state.listed(), vec![0]);
        // It is not a verified name: no bulk "exact names" action takes it.
        assert!(exact_names_to_accept(&state).is_empty());
        // Turning it down takes the game out of the group.
        state.suggestions.reject(
            std::path::Path::new("/library/fable_usa.iso"),
            "Fable (USA)",
        );
        assert_eq!(count(&state, RowFilter::Guessed), 0);
    }

    #[test]
    fn accept_all_counts_only_exact_names_that_would_change_a_file() {
        let exact = |stem: &str| Some(name(stem, CandidateStatus::Applicable));
        let mut state = RuleState {
            kind: RuleKind::Cleanup,
            ..Default::default()
        };
        state.rows = vec![
            game("one_game.zip", exact("One Game")),
            game("Two Game.zip", exact("Two Game")),
            game("three_game.zip", exact("Three Game")),
            game(
                "four_game.zip",
                Some(name("Four Game", CandidateStatus::SuggestionOnly)),
            ),
            {
                // A 7z the rename itself says may not be renamed.
                use archivefs_core::dat::rom_organisation::game_rename::RefusalKind;
                let why = archivefs_core::dat::single_archive_rename::TitleOnly::SeveralGames;
                let mut held = game("five_game.7z", exact("Five Game"));
                held.preview = Err(why.row());
                held.refusal = Some(RefusalKind::TitleOnly(why));
                held
            },
            game("six_game.zip", None),
            {
                // A verified arcade-style game the rename policy holds back.
                let mut held = game("seven_game.zip", exact("Seven Game"));
                held.preview = Err(
                    archivefs_core::dat::rom_organisation::name_sources::KEEPS_ITS_NAME_ROW.into(),
                );
                held
            },
        ];
        state.excluded.insert("/library/three_game.zip".into());
        let found = exact_names_to_accept(&state);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].1.stem, "One Game");

        // Once a name was chosen for it, it is not counted again.
        state.overrides.insert(
            found[0].0.clone(),
            NameSource::Candidate(found[0].1.clone()),
        );
        assert!(exact_names_to_accept(&state).is_empty());

        // The catalogue rule already uses the exact names: nothing to accept.
        state.overrides.clear();
        state.kind = RuleKind::Catalogue;
        assert!(exact_names_to_accept(&state).is_empty());
    }

    #[test]
    fn a_new_set_of_games_never_inherits_an_unfilled_rule_or_the_old_list_filter() {
        let mut state = RuleState {
            kind: RuleKind::FindReplace,
            filter: super::super::RowFilter::Review,
            page: 7,
            ..Default::default()
        };
        state.for_new_scope();
        assert_eq!(state.kind, RuleKind::Catalogue);
        assert_eq!(state.filter, super::super::RowFilter::All);
        assert_eq!(state.page, 0);

        // A rule the person filled in is theirs: it stays for the next system.
        state.kind = RuleKind::FindReplace;
        state.find = "_".into();
        state.for_new_scope();
        assert_eq!(state.kind, RuleKind::FindReplace);
        assert_eq!(state.find, "_");
    }

    #[test]
    fn a_game_that_already_has_its_name_is_not_a_game_to_review() {
        let mut row = game("Made Up Game (Europe).lha", None);
        row.preview =
            Err(archivefs_core::dat::rom_organisation::name_sources::NAME_UNCHANGED.into());
        assert!(!super::super::needs_review(&row));
        assert!(super::super::unchanged(&row));
        row.preview = Err("No verified catalogue name for this game yet.".into());
        assert!(super::super::needs_review(&row));
    }

    #[test]
    fn the_last_rename_card_follows_its_systems_and_can_be_hidden() {
        let pico = std::path::PathBuf::from("/library/pico/a.bin");
        let scumm = std::path::PathBuf::from("/library/scummvm/b");
        let mut state = RuleState::default();
        state.platforms.insert(pico.clone(), "sega-pico".into());
        state.platforms.insert(scumm.clone(), "scummvm".into());
        state.last_transaction = vec!["t1".into()];
        state.last_rename_systems = ["sega-pico".to_owned()].into();
        // Nothing open yet: the card shows.
        assert!(state.last_rename_shown());
        // The Pico games are open: it shows.
        state.rows = vec![game("a.bin", None)];
        state.rows[0].source = pico;
        assert!(state.last_rename_shown());
        // ScummVM is open: another system's rename is not pinned here.
        state.rows[0].source = scumm;
        assert!(!state.last_rename_shown());
        // Hidden, it stays hidden on its own system's page; History keeps it.
        state.rows[0].source = std::path::PathBuf::from("/library/pico/a.bin");
        state.last_rename_hidden = true;
        assert!(!state.last_rename_shown());
        assert_eq!(state.last_transaction, ["t1"], "the Undo is still held");
    }

    #[test]
    fn the_undo_button_says_how_many_games_on_which_system_and_when() {
        let mut state = RuleState::default();
        let a = std::path::PathBuf::from("/library/amiga/a.lha");
        let b = std::path::PathBuf::from("/library/amiga/b.lha");
        state.platforms.insert(a.clone(), "amiga".into());
        state.platforms.insert(b.clone(), "amiga".into());
        let words = state.describe_rename(&[a.clone(), b]);
        assert!(words.starts_with("2 games on "), "{words}");
        assert!(words.contains(", renamed at "), "{words}");
        let one = state.describe_rename(&[a]);
        assert!(one.starts_with("1 game on "), "{one}");
    }
}

#[cfg(test)]
mod stop_words_tests {
    use super::stopping_words;

    #[test]
    fn stop_says_when_it_takes_effect_and_that_done_games_stay_renamed() {
        assert_eq!(
            stopping_words(Some((3, 9))),
            "Stop asked. It stops at the end of part 3 of 9, not at once. Games already renamed keep their new names until you Undo."
        );
        let early = stopping_words(Some((0, 9)));
        assert!(early.contains("end of the part being renamed"), "{early}");
        assert!(stopping_words(None).contains("not at once"));
        assert!(stopping_words(Some((1, 1))).contains("end of the part being renamed"));
    }
}
