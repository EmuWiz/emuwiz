//! How the one Rename Games page is drawn: the names to use, the filters, the
//! table of current and proposed names, one Rename button and one Undo, and
//! Mr Wizzy's advice from the real counts. Drawing only: nothing here reads a
//! file, and the workers are started by the caller.
use archivefs_core::dat::rom_organisation::name_sources::{
    CandidateName, CandidateStatus, NameSource, RuleRow,
};
use eframe::egui;

use super::{
    CardActions, CoverPainter, LIST_MIN_HEIGHT, PAGE_ROWS, RowFilter, RuleKind, RuleState,
    from_catalogue, list_height, preview_details,
};
use crate::ui::neon;
use crate::ui::page_kit::{self, Chip};
use crate::ui::theme::blue;

/// Below this width the side panel folds into the filter line.
const SIDE_PANEL_FROM: f32 = 1100.0;
const SIDE_PANEL_WIDTH: f32 = 236.0;
/// Below this row width the proposed name goes under the current one.
const COLUMNS_FROM: f32 = 560.0;
/// The arrow and the spacing between a row's columns. Too small and each row
/// grows wider than the one above it.
const ROW_GAPS: f32 = 80.0;
/// What Mr Wizzy's panel needs below the list, beyond [`list_height`]'s footer.
const ADVICE_ROOM: f32 = 30.0;
/// The table's header above its list, which the side column may match.
const SIDE_EXTRA: f32 = 60.0;

/// What the rows asked for this frame.
#[derive(Default)]
struct RowAsks {
    chosen: Option<(std::path::PathBuf, NameSource)>,
    recheck: Option<(std::path::PathBuf, CandidateName)>,
    include: Option<(std::path::PathBuf, bool)>,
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
    page_kit::card_frame(ui, |ui| {
        names_panel(ui, state, has_games, busy, &mut actions)
    });
    if state.rows.is_empty() {
        return actions;
    }
    ui.add_space(page_kit::GAP);
    let wide = ui.available_width() >= SIDE_PANEL_FROM;
    filter_tabs(ui, state, wide);
    ui.add_space(8.0);
    if wide {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = page_kit::GAP;
            ui.allocate_ui_with_layout(
                egui::vec2(SIDE_PANEL_WIDTH, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(SIDE_PANEL_WIDTH);
                    // No taller than the table beside it.
                    let height =
                        list_height(ui.clip_rect().bottom() - ADVICE_ROOM, ui.cursor().top())
                            + SIDE_EXTRA;
                    egui::ScrollArea::vertical()
                        .id_salt("rename-side")
                        .min_scrolled_height(LIST_MIN_HEIGHT)
                        .max_height(height)
                        .show(ui, |ui| side_panel(ui, state));
                },
            );
            ui.vertical(|ui| {
                page_kit::card_frame(ui, |ui| table(ui, state, busy, cover, &mut actions));
            });
        });
    } else {
        page_kit::card_frame(ui, |ui| table(ui, state, busy, cover, &mut actions));
    }
    ui.add_space(8.0);
    advice(ui, state);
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
        egui::RichText::new(hint)
            .size(page_kit::SMALL)
            .color(blue::SECONDARY_TEXT),
    );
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
            if page_kit::secondary_button(ui, "Preview names").clicked() {
                actions.preview = true;
            }
        });
        if !has_games {
            ui.label(
                egui::RichText::new("Choose games or a platform first.").size(page_kit::SMALL),
            );
        }
    });
    if state.message.is_some() || !state.last_transaction.is_empty() {
        egui::Frame::new()
            .fill(blue::INSET)
            .stroke(egui::Stroke::new(1.0_f32, blue::CYAN.gamma_multiply(0.7)))
            .corner_radius(10)
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if let Some(message) = &state.message {
                    ui.label(egui::RichText::new(message).size(page_kit::BODY));
                }
                if !state.last_transaction.is_empty() {
                    ui.add_enabled_ui(!busy, |ui| {
                        if page_kit::secondary_button(ui, "Undo this rename").clicked() {
                            actions.undo = true;
                        }
                    });
                }
            });
    }
    if state.busy() {
        ui.label(egui::RichText::new("Working. You can leave this page.").size(page_kit::BODY));
    }
    if let Some((done, total)) = state.apply_progress() {
        ui.label(
            egui::RichText::new(match state.apply_step() {
                Some((step, steps)) if steps > 1 && step > 0 => {
                    format!("Applied {done} of {total}; working on batch {step} of {steps}")
                }
                _ => format!("Applied {done} of {total}; working"),
            })
            .size(page_kit::BODY),
        );
        if page_kit::secondary_button(ui, "Cancel before the next batch").clicked() {
            state.cancel_apply();
        }
    }
    if let Some((done, total)) = state.progress() {
        ui.label(
            egui::RichText::new(format!("Checked {done} of {total} games")).size(page_kit::BODY),
        );
        if page_kit::secondary_button(ui, "Cancel the preview").clicked() {
            state.cancel_preview();
        }
    }
}

/// How many rows a filter lists, whatever the system filter says.
fn count(state: &RuleState, filter: RowFilter) -> usize {
    state
        .rows
        .iter()
        .filter(|row| {
            let kept = !state.excluded.contains(&row.source);
            match filter {
                RowFilter::All => true,
                RowFilter::Ready => row.preview.is_ok() && kept,
                RowFilter::Review => row.preview.is_err(),
                RowFilter::LeftOut => row.preview.is_ok() && !kept,
                RowFilter::Catalogue => row.preview.is_ok() && from_catalogue(row),
                RowFilter::Yours => row.preview.is_ok() && !from_catalogue(row),
                RowFilter::Suggested => !row.candidates.is_empty(),
            }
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
    egui::Frame::new()
        .shadow(if chosen {
            page_kit::glow(blue::CYAN)
        } else {
            egui::Shadow::NONE
        })
        .corner_radius(10)
        .show(ui, |ui| {
            ui.add(
                egui::Button::new(egui::RichText::new(text).size(page_kit::BODY).strong())
                    .fill(fill)
                    .stroke(egui::Stroke::new(1.0_f32, edge))
                    .corner_radius(10)
                    .min_size(egui::vec2(130.0, page_kit::TARGET)),
            )
            .clicked()
        })
        .inner
}

fn systems(state: &RuleState) -> Vec<(String, usize)> {
    let mut counts = std::collections::BTreeMap::new();
    for row in &state.rows {
        let name = state.platform_of(&row.source);
        if !name.is_empty() {
            *counts.entry(name.to_owned()).or_insert(0) += 1;
        }
    }
    counts.into_iter().collect()
}

fn filter_tabs(ui: &mut egui::Ui, state: &mut RuleState, wide: bool) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 10.0;
        for (filter, word) in [
            (RowFilter::All, "All"),
            (RowFilter::Ready, "Ready"),
            (RowFilter::Review, "Needs review"),
            (RowFilter::LeftOut, "Left out"),
        ] {
            let text = format!("{word} ({})", count(state, filter));
            if pill(ui, text, state.filter == filter) {
                set_filter(state, filter);
            }
        }
        let systems = systems(state);
        if !wide && systems.len() > 1 {
            let mut picked = state.system.clone();
            egui::ComboBox::from_id_salt("rename-rows-system")
                .selected_text(if picked.is_empty() {
                    "All systems"
                } else {
                    picked.as_str()
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut picked, String::new(), "All systems");
                    for (name, _) in &systems {
                        ui.selectable_value(&mut picked, name.clone(), name.as_str());
                    }
                });
            if picked != state.system {
                state.system = picked;
                state.page = 0;
            }
        }
    });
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
        heading(ui, "Suggestions");
        for (filter, word) in [
            (RowFilter::Catalogue, "Catalogue match"),
            (RowFilter::Yours, "Your rule or name"),
            (RowFilter::Suggested, "Names on offer"),
            (RowFilter::Review, "Needs review"),
        ] {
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
            .show(ui, |ui| {
                for (name, number) in &systems {
                    if side_entry(ui, name, *number, picked == *name) {
                        picked.clone_from(name);
                    }
                }
            });
        if picked != state.system {
            state.system = picked;
            state.page = 0;
        }
    });
}

/// Include or leave out every listed game that can be renamed.
fn include_listed(state: &mut RuleState, include: bool) {
    for index in state.listed() {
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

fn rename_button(ui: &mut egui::Ui, ready: usize, busy: bool, actions: &mut CardActions) {
    ui.add_enabled_ui(!busy && ready > 0, |ui| {
        let label = format!("Rename {ready} file{}", if ready == 1 { "" } else { "s" });
        if neon::primary_button(ui, None, &label).clicked() {
            actions.apply = true;
        }
    });
}

/// How many are ready, bulk selection, and the one Rename button.
fn header_line(ui: &mut egui::Ui, state: &mut RuleState, busy: bool, actions: &mut CardActions) {
    let ready = state.ready_count();
    let wide = ui.available_width() >= ONE_LINE_FROM;
    ui.horizontal_wrapped(|ui| {
        page_kit::status_chip(ui, &format!("Ready to rename: {ready}"), Chip::Good);
        if ui.button("Include all listed").clicked() {
            include_listed(state, true);
        }
        if ui.button("Leave out all listed").clicked() {
            include_listed(state, false);
        }
        if wide {
            let ready = state.ready_count();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                rename_button(ui, ready, busy, actions);
            });
        }
    });
    if !wide {
        rename_button(ui, state.ready_count(), busy, actions);
    }
}

fn table(
    ui: &mut egui::Ui,
    state: &mut RuleState,
    busy: bool,
    cover: &mut CoverPainter<'_>,
    actions: &mut CardActions,
) {
    header_line(ui, state, busy, actions);
    let listed = state.listed();
    let ready = state.ready_count();
    let shown_ready = listed
        .iter()
        .filter(|index| {
            let row = &state.rows[**index];
            row.preview.is_ok() && !state.excluded.contains(&row.source)
        })
        .count();
    if shown_ready < ready {
        ui.label(
            egui::RichText::new(format!(
                "The rename includes {} ready game(s) that the filter is hiding.",
                ready - shown_ready
            ))
            .size(page_kit::SMALL)
            .color(blue::WARN),
        );
    }
    let pages = listed.len().div_ceil(PAGE_ROWS);
    state.page = state.page.min(pages.saturating_sub(1));
    if pages > 1 {
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(state.page > 0, egui::Button::new("Previous page"))
                .clicked()
            {
                state.page -= 1;
            }
            ui.label(format!(
                "Page {} of {pages} ({} games)",
                state.page + 1,
                listed.len()
            ));
            if ui
                .add_enabled(state.page + 1 < pages, egui::Button::new("Next page"))
                .clicked()
            {
                state.page += 1;
            }
        });
    }
    let (line, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
    page_kit::paint_accent_rule(ui.painter(), line);
    let mut asks = RowAsks::default();
    let height = list_height(ui.clip_rect().bottom() - ADVICE_ROOM, ui.cursor().top());
    egui::ScrollArea::vertical()
        .id_salt("rename-rule-rows")
        .min_scrolled_height(LIST_MIN_HEIGHT)
        .max_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            if listed.is_empty() {
                ui.label(egui::RichText::new("No games match this filter.").size(page_kit::BODY));
            }
            for index in listed
                .iter()
                .copied()
                .skip(state.page * PAGE_ROWS)
                .take(PAGE_ROWS)
            {
                row(ui, state, index, cover, &mut asks);
            }
        });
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
}

/// The row's state in words.
fn row_chip(row: &RuleRow, left_out: bool) -> (&'static str, Chip) {
    if row.preview.is_err() {
        ("Needs review", Chip::Attention)
    } else if left_out {
        ("Left out", Chip::Neutral)
    } else if from_catalogue(row) {
        ("Catalogue match", Chip::Good)
    } else {
        ("Your choice", Chip::Good)
    }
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
    let mut toggle = false;
    ui.push_id(&row.source, |ui| {
        let edge = if row.preview.is_err() {
            blue::WARN
        } else if left_out {
            blue::BORDER_STRONG
        } else {
            blue::VIOLET
        };
        egui::Frame::new()
            .fill(blue::INSET)
            .stroke(egui::Stroke::new(1.0_f32, edge.gamma_multiply(0.6)))
            .corner_radius(10)
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.spacing_mut().interact_size.y = 30.0;
                ui.horizontal_top(|ui| {
                    cover(ui, &row.source, &row.title, &platform);
                    let room = ui.available_width();
                    if room >= COLUMNS_FROM {
                        let current = room * 0.32;
                        let end = 190.0;
                        column(ui, current, |ui| {
                            current_name(ui, row, left_out, asks);
                        });
                        neon::arrow(ui);
                        column(ui, (room - current - end - ROW_GAPS).max(180.0), |ui| {
                            proposed_name(ui, row, state.keep_title);
                        });
                        column(ui, end, |ui| {
                            toggle = tags(ui, row, left_out, &platform);
                        });
                    } else {
                        ui.vertical(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                toggle = tags(ui, row, left_out, &platform);
                            });
                            current_name(ui, row, left_out, asks);
                            proposed_name(ui, row, state.keep_title);
                        });
                    }
                });
                // A game that needs review shows its offered names at once;
                // the typed name opens with the row's button.
                if !row.candidates.is_empty() && (open || row.preview.is_err()) {
                    ui.horizontal_wrapped(|ui| {
                        for candidate in &row.candidates {
                            offer(ui, row, candidate, asks);
                        }
                    });
                }
                if open {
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
        ui.add_space(4.0);
    });
    if toggle {
        let path = state.rows[index].source.clone();
        state.open = (!open).then_some(path);
    }
}

fn column(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 0.0),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_width(width);
            add(ui);
        },
    );
}

fn current_name(ui: &mut egui::Ui, row: &RuleRow, left_out: bool, asks: &mut RowAsks) {
    ui.add(
        egui::Label::new(
            egui::RichText::new(&row.current)
                .size(page_kit::BODY)
                .color(blue::SECONDARY_TEXT),
        )
        .wrap(),
    );
    if row.preview.is_ok() {
        let mut included = !left_out;
        if ui
            .checkbox(&mut included, "Include in this rename")
            .changed()
        {
            asks.include = Some((row.source.clone(), included));
        }
    }
}

fn proposed_name(ui: &mut egui::Ui, row: &RuleRow, keep_title: bool) {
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
            if let Some(name) = &row.proposed {
                ui.label(
                    egui::RichText::new(format!(
                        "Name from: {}  \u{b7}  library title shown: {}",
                        name.label, row.title
                    ))
                    .size(page_kit::SMALL)
                    .color(blue::DIM_TEXT),
                );
            }
            for line in preview_details(preview, keep_title) {
                ui.label(egui::RichText::new(line).size(page_kit::SMALL));
            }
        }
        Err(why) => {
            ui.add(
                egui::Label::new(
                    egui::RichText::new(format!("Not renamed: {why}"))
                        .size(page_kit::SMALL)
                        .color(blue::WARN),
                )
                .wrap(),
            );
        }
    }
}

/// System, state and the button for this game's own naming choices.
fn tags(ui: &mut egui::Ui, row: &RuleRow, left_out: bool, platform: &str) -> bool {
    let (word, tone) = row_chip(row, left_out);
    page_kit::status_chip(ui, word, tone);
    if !platform.is_empty() {
        ui.label(
            egui::RichText::new(platform)
                .size(page_kit::SMALL)
                .color(blue::DIM_TEXT),
        );
    }
    ui.button("Other name\u{2026}").clicked()
}

fn offer(ui: &mut egui::Ui, row: &RuleRow, candidate: &CandidateName, asks: &mut RowAsks) {
    if candidate.status == CandidateStatus::RecheckRequired {
        if ui
            .button(format!(
                "Recheck \"{}\" ({})",
                candidate.stem, candidate.label
            ))
            .clicked()
        {
            asks.recheck = Some((row.source.clone(), candidate.clone()));
        }
    } else if ui
        .button(format!("Use \"{}\" ({})", candidate.stem, candidate.label))
        .clicked()
    {
        asks.chosen = Some((row.source.clone(), NameSource::Candidate(candidate.clone())));
    }
}

/// Mr Wizzy's line, from the counts on this page.
fn advice(ui: &mut egui::Ui, state: &RuleState) {
    let ready = state.ready_count();
    let review = count(state, RowFilter::Review);
    let words = match (ready, review) {
        (0, 0) => "Nothing is waiting to be renamed.".to_owned(),
        (0, review) => {
            format!("{review} game(s) need your attention before anything can be renamed.")
        }
        (ready, 0) => format!("I have new names for {ready} game(s). Check them, then rename."),
        (ready, review) => format!(
            "I have new names for {ready} game(s). Look at the {review} that need your attention, or rename the ready ones now."
        ),
    };
    neon::wiz_panel(ui, state.mascot, &words, None);
}
