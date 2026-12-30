//! TheGamesDB on Sources & Providers: the user's own API key, saved or
//! forgotten. Nothing is asked of the service from here; "Get artwork" on a
//! game page is what uses the key.

use super::provider_status::status_words;
use archivefs_core::app_dirs::config_dir;
use archivefs_core::metadata_aggregation::Provider;
use archivefs_core::metadata_engine::{
    default_engine_root,
    keys::{
        load_provider_key_files, private_key_path_in, remove_private_key_in, store_private_key_in,
    },
    limiter::RequestLimiter,
};
use eframe::egui;
use std::path::PathBuf;

pub(super) struct State {
    root: Option<PathBuf>,
    /// The settings folder, whose private folder keeps a typed key.
    config: Option<PathBuf>,
    /// The key being typed. Cleared as soon as it is saved.
    typed: String,
    /// Whether a key is there; read once, then again after the buttons here.
    configured: Option<bool>,
    note: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self::at(default_engine_root().ok(), config_dir().ok())
    }
}

impl State {
    fn at(root: Option<PathBuf>, config: Option<PathBuf>) -> Self {
        Self {
            root,
            config,
            typed: String::new(),
            configured: None,
            note: None,
        }
    }

    fn key_file(&self) -> Option<PathBuf> {
        self.config
            .as_deref()
            .map(|config| private_key_path_in(config, Provider::TheGamesDb))
    }

    fn status(&self) -> String {
        status_words(
            self.root.as_deref(),
            Provider::TheGamesDb,
            self.configured == Some(true),
            self.key_file().as_deref(),
            None,
        )
    }

    fn read_configured(&mut self) {
        if self.configured.is_some() {
            return;
        }
        let private = self
            .key_file()
            .is_some_and(|path| std::fs::symlink_metadata(path).is_ok());
        // Or a key file of the person's own, named in the engine's list.
        let named = self.root.as_deref().is_some_and(|root| {
            load_provider_key_files(root).is_ok_and(|files| files.thegamesdb_key_file.is_some())
        });
        self.configured = Some(private || named);
    }

    fn save_key(&mut self) {
        let typed = std::mem::take(&mut self.typed);
        let saved = self
            .config
            .as_deref()
            .ok_or_else(|| "EmuWiz has no settings folder".to_string())
            .and_then(|config| store_private_key_in(config, Provider::TheGamesDb, &typed));
        self.note = Some(match saved {
            Ok(_) => {
                self.configured = None;
                "Key saved in a file only you can read.".to_string()
            }
            Err(why) => why,
        });
    }

    /// Forgets the key EmuWiz saved; a file the person keeps is left alone.
    fn remove_key(&mut self) {
        let removed = match self.config.as_deref() {
            Some(config) => remove_private_key_in(config, Provider::TheGamesDb).map(|_| ()),
            None => Ok(()),
        };
        self.note = Some(match removed {
            Ok(()) => {
                self.configured = None;
                "Key removed. Pictures already saved stay.".to_string()
            }
            Err(why) => why,
        });
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        self.read_configured();
        let configured = self.configured == Some(true);
        crate::ui::components::card(ui, |ui| {
            ui.strong(self.status());
            egui::CollapsingHeader::new("TheGamesDB: covers, screenshots and descriptions")
                .default_open(false)
                .show(ui, |ui| {
                    ui.label("Optional. It needs your own API key from TheGamesDB.");
                    ui.horizontal_wrapped(|ui| {
                        ui.label("TheGamesDB API key");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.typed)
                                .password(true)
                                .desired_width(280.0),
                        );
                        if ui
                            .add_enabled(
                                !self.typed.trim().is_empty(),
                                egui::Button::new("Save TheGamesDB key"),
                            )
                            .clicked()
                        {
                            self.save_key();
                        }
                    });
                    if ui
                        .add_enabled(configured, egui::Button::new("Forget TheGamesDB key"))
                        .clicked()
                    {
                        self.remove_key();
                    }
                    if let Some(note) = &self.note {
                        ui.add(egui::Label::new(note).wrap());
                    }
                    if let Some(root) = &self.root {
                        let used = RequestLimiter::shared(root)
                            .status(Provider::TheGamesDb)
                            .used_today;
                        ui.weak(format!("Requests EmuWiz has made today: {used}"));
                    }
                    ui.label("Game data and pictures from TheGamesDB (thegamesdb.net).");
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_saved_never_kept_in_the_box_and_forgotten() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        std::fs::create_dir(&config).unwrap();
        let mut state = State::at(Some(root.path().to_path_buf()), Some(config.clone()));
        state.read_configured();
        assert_eq!(state.status(), "Not configured");
        state.typed = "not-a-real-key".to_string();
        state.save_key();
        assert!(state.typed.is_empty());
        assert!(!state.note.as_deref().unwrap().contains("not-a-real-key"));
        state.read_configured();
        assert_eq!(state.status(), "Configured — connection not verified");
        state.remove_key();
        state.read_configured();
        assert_eq!(state.status(), "Not configured");
        assert!(!private_key_path_in(&config, Provider::TheGamesDb).exists());
    }
}
