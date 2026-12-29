//! Blue Settings: "Name my games by", for every system and for single ones.
//!
//! Only the names Rename Games offers follow it
//! ([`archivefs_core::dat::naming_preference`]); choosing renames nothing.

use std::path::PathBuf;

use archivefs_core::dat::naming_preference::{NAMING_PREFERENCE_FILE, NamesBy, NamingPreference};
use archivefs_core::platform::{canonical_ids, display_name_for};
use eframe::egui;

#[derive(Default)]
pub(super) struct State {
    /// The settings file. Tests set their own.
    path: Option<Result<PathBuf, String>>,
    saved: Option<Result<NamingPreference, String>>,
    message: Option<String>,
}

impl State {
    #[cfg(test)]
    fn at(path: PathBuf) -> Self {
        Self {
            path: Some(Ok(path)),
            ..Self::default()
        }
    }

    fn path(&mut self) -> Result<PathBuf, String> {
        let find = || {
            if cfg!(test) {
                return Err("The naming choice is not available here.".to_string());
            }
            archivefs_core::dat::sources::default_dat_sources_config_path()
                .map(|path| path.with_file_name(NAMING_PREFERENCE_FILE))
                .map_err(|error| error.to_string())
        };
        self.path.get_or_insert_with(find).clone()
    }

    fn saved(&mut self) -> Result<NamingPreference, String> {
        if self.saved.is_none() {
            let read = self.path().and_then(|path| NamingPreference::load(&path));
            self.saved = Some(read);
        }
        self.saved.clone().unwrap_or_else(|| Ok(Default::default()))
    }

    /// Changes the file as it is now, so a choice made elsewhere stays.
    fn change(&mut self, change: impl FnOnce(&mut NamingPreference)) {
        let written = self.path().and_then(|path| {
            let mut now = NamingPreference::load(&path)?;
            change(&mut now);
            let bytes = serde_json::to_vec_pretty(&now).map_err(|error| error.to_string())?;
            super::backend::replace_settings_file(&path, &bytes)?;
            Ok(now)
        });
        self.message = match written {
            Ok(now) => {
                self.saved = Some(Ok(now));
                Some("Saved. The next names Rename Games offers follow it.".into())
            }
            Err(error) => Some(format!("The choice was not saved: {error}")),
        };
    }
}

fn choice(ui: &mut egui::Ui, id: &str, now: NamesBy) -> Option<NamesBy> {
    let mut chosen = now;
    egui::ComboBox::from_id_salt(("naming_choice", id))
        .selected_text(now.label())
        .show_ui(ui, |ui| {
            for by in NamesBy::ALL {
                ui.selectable_value(&mut chosen, by, by.label());
            }
        });
    (chosen != now).then_some(chosen)
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut State) {
    let saved = match state.saved() {
        Ok(saved) => saved,
        Err(error) => {
            ui.label(format!(
                "Your naming choice could not be read, so names are chosen automatically. The file was not changed. ({error})"
            ));
            if ui.button("Read again").clicked() {
                state.saved = None;
            }
            return;
        }
    };
    ui.label(
        "Which catalogue's names Rename Games offers. When that catalogue does not have a game, another one's name is offered and EmuWiz says which.",
    );
    ui.weak("Choosing here renames nothing, and what was verified stays verified.");
    let mut systems: Vec<(&str, &str)> = canonical_ids()
        .into_iter()
        .map(|id| (id, display_name_for(id)))
        .collect();
    systems.sort_by_key(|(_, name)| name.to_lowercase());
    // (system, its new choice); no system: all of them.
    let mut changed: Option<(Option<String>, Option<NamesBy>)> = None;
    ui.horizontal_wrapped(|ui| {
        ui.label("All systems:");
        if let Some(by) = choice(ui, "all", saved.all_systems) {
            changed = Some((None, Some(by)));
        }
    });
    for (system, by) in &saved.systems {
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("{}:", display_name_for(system)));
            if let Some(by) = choice(ui, system, *by) {
                changed = Some((Some(system.clone()), Some(by)));
            }
            if ui.button("Same as all systems").clicked() {
                changed = Some((Some(system.clone()), None));
            }
        });
    }
    egui::ComboBox::from_id_salt("naming_add_system")
        .selected_text("Choose differently for one system…")
        .show_ui(ui, |ui| {
            for (id, name) in &systems {
                if !saved.systems.contains_key(*id) && ui.selectable_label(false, *name).clicked() {
                    changed = Some((Some((*id).to_string()), Some(saved.all_systems)));
                }
            }
        });
    if let Some((system, by)) = changed {
        state.change(|now| match (system, by) {
            (Some(system), by) => now.set_system(&system, by),
            (None, by) => now.all_systems = by.unwrap_or_default(),
        });
    }
    if let Some(message) = &state.message {
        ui.label(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(state: &mut State) -> String {
        let ctx = egui::Context::default();
        let output = ctx.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, state));
        });
        let mut words = String::new();
        for shape in &output.shapes {
            collect(&shape.shape, &mut words);
        }
        words
    }

    fn collect(shape: &egui::Shape, words: &mut String) {
        match shape {
            egui::Shape::Text(text) => {
                words.push_str(text.galley.text());
                words.push('\n');
            }
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, words)),
            _ => {}
        }
    }

    #[test]
    fn a_naming_choice_is_saved_for_one_system_and_read_again() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(NAMING_PREFERENCE_FILE);
        let mut state = State::at(path.clone());
        assert!(words(&mut state).contains(NamesBy::Automatic.label()));
        assert!(!path.exists(), "looking writes nothing");
        state.change(|now| now.set_system("Amiga", Some(NamesBy::NoIntroNumbered)));
        let shown = words(&mut State::at(path.clone()));
        assert!(shown.contains(NamesBy::NoIntroNumbered.label()), "{shown}");
        assert!(shown.contains("Same as all systems"), "{shown}");
        // A choice saved meanwhile by another window stays.
        State::at(path.clone()).change(|now| now.all_systems = NamesBy::Tosec);
        state.change(|now| now.set_system("Amiga", None));
        let now = NamingPreference::load(&path).unwrap();
        assert_eq!(now.for_system(Some("Amiga")), NamesBy::Tosec);
    }

    #[test]
    fn an_unreadable_naming_choice_is_said_and_never_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(NAMING_PREFERENCE_FILE);
        std::fs::write(&path, "not json").unwrap();
        let mut state = State::at(path.clone());
        assert!(words(&mut state).contains("could not be read"));
        state.change(|now| now.all_systems = NamesBy::Tosec);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
    }
}
