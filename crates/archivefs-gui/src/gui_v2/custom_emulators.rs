//! "Your own emulators": register an emulator EmuWiz does not list (a custom
//! build, a program of the player's own). The data and its checks are core's
//! `custom_emulator`; this is the list, the form and the plain words. A
//! registered emulator is shown on this page, is never picked automatically
//! and is never inside a game folder or EmuWiz's own folders.

use archivefs_core::custom_emulator::{
    self as custom, CustomEmulator, Draft, FieldErrors, NOT_KNOWN_SENTENCE, Rules, Valid,
};
use eframe::egui;

use crate::ui::components::collapsible_section;
use crate::ui::page_kit;

#[derive(Clone, Default)]
struct State {
    list: Option<Result<Vec<CustomEmulator>, String>>,
    open: bool,
    draft: Draft,
    arguments_text: String,
    system_filter: String,
    errors: FieldErrors,
    review: Option<Valid>,
    confirm_remove: Option<String>,
    message: Option<String>,
}

fn state_id() -> egui::Id {
    egui::Id::new("custom_emulators_state")
}

fn error_line(ui: &mut egui::Ui, error: &Option<String>) {
    if let Some(sentence) = error {
        ui.colored_label(egui::Color32::from_rgb(235, 120, 100), sentence);
    }
}

/// The systems a form can offer: every system EmuWiz knows, once.
fn systems() -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    for mapping in archivefs_core::launch::LAUNCH_COMPATIBILITY {
        if !out.iter().any(|(id, _)| *id == mapping.platform_id) {
            out.push((
                mapping.platform_id,
                archivefs_core::platform::display_name_for(mapping.platform_id).to_string(),
            ));
        }
    }
    out.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
    out
}

/// The section on the Emulators page. `known` are the emulators EmuWiz lists
/// (a custom copy may be another copy of one of them); `flatpaks` are the
/// Flatpak applications installed here.
pub(super) fn show(ui: &mut egui::Ui, known: &[String], flatpaks: &[String]) {
    let mut state: State = ui
        .data(|data| data.get_temp(state_id()))
        .unwrap_or_default();
    if state.list.is_none() {
        state.list = Some(custom::list());
    }
    collapsible_section(
        ui,
        "custom_emulators_section",
        "Your own emulators",
        false,
        |ui| body(ui, &mut state, known, flatpaks),
    );
    ui.data_mut(|data| data.insert_temp(state_id(), state));
}

fn body(ui: &mut egui::Ui, state: &mut State, known: &[String], flatpaks: &[String]) {
    let list = match state.list.clone() {
        Some(Ok(list)) => list,
        Some(Err(problem)) => {
            ui.label(format!(
                "{problem} Nothing is shown as registered and nothing is changed."
            ));
            return;
        }
        None => return,
    };
    ui.label(
        egui::RichText::new(
            "Register an emulator EmuWiz does not list, such as a build you made yourself. \
             It appears next to the others and is used only when you choose it.",
        )
        .size(page_kit::SMALL),
    );
    if let Some(message) = &state.message {
        ui.label(message);
    }
    for emulator in &list {
        show_entry(ui, state, emulator);
    }
    if !list.is_empty() {
        ui.label(egui::RichText::new(NOT_KNOWN_SENTENCE).size(page_kit::SMALL));
    }
    if !state.open {
        if page_kit::secondary_button(ui, "Add your own emulator").clicked() {
            state.open = true;
            state.draft = Draft::default();
            state.arguments_text = "{game}".to_owned();
            state.errors = FieldErrors::default();
            state.review = None;
            state.message = None;
        }
        return;
    }
    form(ui, state, &list, known, flatpaks);
}

fn show_entry(ui: &mut egui::Ui, state: &mut State, emulator: &CustomEmulator) {
    ui.group(|ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(&emulator.name)
                    .size(page_kit::H3)
                    .strong(),
            );
            ui.label(emulator.program_kind());
        });
        ui.label(format!("Plays: {}", emulator.systems_text()));
        if let Some(copy_of) = &emulator.copy_of {
            ui.label(format!(
                "Another copy of {}",
                super::emulator_centre::display_name(copy_of)
            ));
        }
        if state.confirm_remove.as_deref() == Some(emulator.id.as_str()) {
            let games = custom::games_choosing(&emulator.id);
            ui.label(match games {
                0 => "Remove it from EmuWiz? Nothing is uninstalled.".to_owned(),
                1 => "Remove it from EmuWiz? Nothing is uninstalled. 1 game or system uses it \
                      and waits until you choose another emulator."
                    .to_owned(),
                n => format!(
                    "Remove it from EmuWiz? Nothing is uninstalled. {n} games or systems use it \
                     and wait until you choose another emulator."
                ),
            });
            ui.horizontal(|ui| {
                if ui.button("Remove").clicked() {
                    state.message = Some(
                        match custom::remove(&emulator.id, |_| custom::games_choosing(&emulator.id))
                        {
                            Ok(_) => format!("{} was removed from EmuWiz.", emulator.name),
                            Err(problem) => problem,
                        },
                    );
                    state.confirm_remove = None;
                    state.list = Some(custom::list());
                }
                if ui.button("Keep it").clicked() {
                    state.confirm_remove = None;
                }
            });
        } else if ui.button("Remove").clicked() {
            state.confirm_remove = Some(emulator.id.clone());
        }
    });
}

fn form(
    ui: &mut egui::Ui,
    state: &mut State,
    existing: &[CustomEmulator],
    known: &[String],
    flatpaks: &[String],
) {
    if let Some(valid) = state.review.clone() {
        review(ui, state, &valid);
        return;
    }
    ui.group(|ui| {
        ui.label(
            egui::RichText::new("Add your own emulator")
                .size(page_kit::H3)
                .strong(),
        );
        ui.label("Name");
        ui.add(egui::TextEdit::singleline(&mut state.draft.name).hint_text("What you call it"));
        error_line(ui, &state.errors.name);

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.radio_value(&mut state.draft.program_is_flatpak, false, "A program file");
            ui.radio_value(&mut state.draft.program_is_flatpak, true, "A Flatpak app");
        });
        ui.add(
            egui::TextEdit::singleline(&mut state.draft.program)
                .desired_width(ui.available_width().min(520.0))
                .hint_text(if state.draft.program_is_flatpak {
                    "For example org.example.Emulator"
                } else {
                    "The full path of the program"
                }),
        );
        error_line(ui, &state.errors.program);

        ui.add_space(6.0);
        ui.label("Systems it plays");
        ui.add(egui::TextEdit::singleline(&mut state.system_filter).hint_text("Search systems…"));
        let wanted = state.system_filter.to_lowercase();
        egui::ScrollArea::vertical()
            .id_salt("custom_emulator_systems")
            .max_height(160.0)
            .min_scrolled_height(160.0)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (id, name) in systems() {
                    if !wanted.is_empty() && !name.to_lowercase().contains(&wanted) {
                        continue;
                    }
                    let mut on = state.draft.systems.iter().any(|s| s == id);
                    if ui.checkbox(&mut on, &name).changed() {
                        state.draft.systems.retain(|s| s != id);
                        if on {
                            state.draft.systems.push(id.to_owned());
                        }
                    }
                }
            });
        error_line(ui, &state.errors.systems);

        ui.add_space(6.0);
        ui.label("File types it opens");
        ui.add(
            egui::TextEdit::singleline(&mut state.draft.extensions)
                .hint_text("For example iso, chd, cue (leave empty for all)"),
        );

        ui.add_space(6.0);
        ui.label("How it is started (put {game} where the game's file goes, once)");
        ui.add(
            egui::TextEdit::singleline(&mut state.arguments_text)
                .desired_width(ui.available_width().min(520.0)),
        );
        error_line(ui, &state.errors.arguments);

        ui.collapsing("More options", |ui| {
            egui::ComboBox::from_label("Another copy of an emulator EmuWiz lists?")
                .selected_text(match &state.draft.copy_of {
                    Some(id) => super::emulator_centre::display_name(id),
                    None => "No, a separate emulator".to_owned(),
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut state.draft.copy_of, None, "No, a separate emulator");
                    for id in known {
                        ui.selectable_value(
                            &mut state.draft.copy_of,
                            Some(id.clone()),
                            super::emulator_centre::display_name(id),
                        );
                    }
                });
            ui.add_enabled(
                state.draft.copy_of.is_some(),
                egui::Checkbox::new(
                    &mut state.draft.same_folders,
                    "It uses the same settings and save folders as that emulator",
                ),
            );
            let mut folder = state
                .draft
                .settings_folder
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            ui.label("Its settings folder (shown only, never changed by EmuWiz)");
            if ui.text_edit_singleline(&mut folder).changed() {
                state.draft.settings_folder =
                    (!folder.trim().is_empty()).then(|| std::path::PathBuf::from(folder.trim()));
            }
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if page_kit::primary_button(ui, "Check").clicked() {
                state.draft.arguments = state
                    .arguments_text
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect();
                let rules = Rules {
                    game_folders: archivefs_core::Config::load_default()
                        .map(|config| config.source_folders)
                        .unwrap_or_default(),
                    flatpaks: flatpaks.to_vec(),
                    known_emulators: known.to_vec(),
                    ..Rules::default()
                }
                .with_own_folders();
                match custom::validate(&state.draft, &rules, existing) {
                    Ok(valid) => {
                        state.errors = FieldErrors::default();
                        state.review = Some(valid);
                    }
                    Err(errors) => state.errors = errors,
                }
            }
            if ui.button("Cancel").clicked() {
                state.open = false;
            }
        });
    });
}

/// The entry shown back in full before anything is saved.
fn review(ui: &mut egui::Ui, state: &mut State, valid: &Valid) {
    ui.group(|ui| {
        ui.label(
            egui::RichText::new("Check this before saving")
                .size(page_kit::H3)
                .strong(),
        );
        for line in valid.summary() {
            ui.label(line);
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if page_kit::primary_button(ui, "Save").clicked() {
                match custom::save(valid) {
                    Ok(()) => {
                        state.message = Some(format!(
                            "{} was added. It is not chosen for any game until you choose it.",
                            valid.emulator().name
                        ));
                        state.open = false;
                        state.review = None;
                        state.list = Some(custom::list());
                    }
                    Err(problem) => state.message = Some(problem),
                }
            }
            if ui.button("Change something").clicked() {
                state.review = None;
            }
        });
    });
}
