//! SteamGridDB on Sources & Providers: the user's own key, a small test of it
//! and the provider's credit. Nothing is asked of the service until a button
//! is pressed.

use super::provider_status::status_words;
use archivefs_core::app_dirs::config_dir;
use archivefs_core::metadata_aggregation::Provider;
use archivefs_core::metadata_engine::{
    default_engine_root,
    http::{EngineTransport, UreqEngineTransport},
    keys::{
        ProviderKey, load_provider_key_files, private_key_path_in, remove_private_key_in,
        save_provider_key_files, store_private_key_in,
    },
    limiter::{LimitedEngineTransport, Priority, RequestLimiter},
    provider::ScrapeOutcome,
    providers::steamgriddb::{CREDIT, SteamGridDb},
};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

type Transport = fn(&Path) -> Box<dyn EngineTransport>;

fn provider_transport(engine_root: &Path) -> Box<dyn EngineTransport> {
    Box::new(LimitedEngineTransport::new(
        UreqEngineTransport::new(),
        RequestLimiter::shared(engine_root),
        Provider::SteamGridDb,
        Priority::Foreground,
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tested {
    Not,
    Worked,
    Failed(String),
}

/// Whether the private folder holds a SteamGridDB key. Only existence is
/// looked at here; the key is not read.
fn has_private_key(config: &Path) -> bool {
    std::fs::symlink_metadata(private_key_path_in(config, Provider::SteamGridDb)).is_ok()
}

/// The private folder's key, with its own checks, or else the key file named
/// in the provider settings.
pub(super) fn read_key(config: Option<&Path>, path: Option<&Path>) -> Result<ProviderKey, String> {
    match config {
        Some(config) if has_private_key(config) => {
            ProviderKey::load_private_in(config, Provider::SteamGridDb)
        }
        _ => ProviderKey::load("SteamGridDB", path),
    }
}

pub(super) struct State {
    root: Option<PathBuf>,
    /// The settings folder, whose private folder keeps a typed key.
    config: Option<PathBuf>,
    transport: Transport,
    /// The key being typed. Cleared as soon as it is saved.
    typed: String,
    /// Whether a key file is named; read once, then kept by the buttons here.
    configured: Option<bool>,
    tested: Tested,
    note: Option<String>,
    testing: Option<mpsc::Receiver<Tested>>,
}

impl Default for State {
    fn default() -> Self {
        Self::at(
            default_engine_root().ok(),
            config_dir().ok(),
            provider_transport,
        )
    }
}

impl State {
    fn at(root: Option<PathBuf>, config: Option<PathBuf>, transport: Transport) -> Self {
        Self {
            root,
            config,
            transport,
            typed: String::new(),
            configured: None,
            tested: Tested::Not,
            note: None,
            testing: None,
        }
    }

    fn status(&self) -> String {
        let key_file = self
            .config
            .as_deref()
            .map(|config| private_key_path_in(config, Provider::SteamGridDb));
        status_words(
            self.root.as_deref(),
            Provider::SteamGridDb,
            self.configured == Some(true),
            key_file.as_deref(),
            match self.tested {
                Tested::Not => None,
                Tested::Worked => Some(true),
                Tested::Failed(_) => Some(false),
            },
        )
    }

    fn read_configured(&mut self) {
        if self.configured.is_some() {
            return;
        }
        let Some(root) = &self.root else {
            self.configured = Some(false);
            return;
        };
        if self.config.as_deref().is_some_and(has_private_key) {
            self.configured = Some(true);
            return;
        }
        match load_provider_key_files(root) {
            Ok(files) => self.configured = Some(files.steamgriddb_key_file.is_some()),
            Err(why) => {
                self.configured = Some(false);
                self.note = Some(why);
            }
        }
    }

    fn name_key_file(&self, path: Option<PathBuf>) -> Result<(), String> {
        let root = self.root.as_deref().ok_or("EmuWiz has no data folder")?;
        // Read again: another provider's key may have been set since.
        let mut files = load_provider_key_files(root)?;
        files.steamgriddb_key_file = path;
        save_provider_key_files(root, &files)
    }

    fn save_key(&mut self) {
        let typed = std::mem::take(&mut self.typed);
        let saved = self
            .config
            .as_deref()
            .ok_or_else(|| "EmuWiz has no settings folder".to_string())
            .and_then(|config| store_private_key_in(config, Provider::SteamGridDb, &typed))
            .and_then(|path| self.name_key_file(Some(path)));
        self.note = Some(match saved {
            Ok(()) => {
                self.configured = Some(true);
                self.tested = Tested::Not;
                "Key saved in a file only you can read.".to_string()
            }
            Err(why) => why,
        });
    }

    /// Forgets the key. A file EmuWiz made for it is removed; one the user
    /// chose elsewhere is left where it is.
    fn remove_key(&mut self) {
        let removed = self
            .name_key_file(None)
            .and_then(|()| match self.config.as_deref() {
                Some(config) => remove_private_key_in(config, Provider::SteamGridDb).map(|_| ()),
                None => Ok(()),
            });
        self.note = Some(match removed {
            Ok(()) => {
                self.configured = Some(false);
                self.tested = Tested::Not;
                "Key removed. Pictures already saved stay.".to_string()
            }
            Err(why) => why,
        });
    }

    fn test(&mut self, context: &egui::Context) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let (send, receive) = mpsc::channel();
        let transport = self.transport;
        let config = self.config.clone();
        let context = context.clone();
        std::thread::spawn(move || {
            let key = load_provider_key_files(&root).and_then(|files| {
                read_key(config.as_deref(), files.steamgriddb_key_file.as_deref())
            });
            let transport = transport(&root);
            let tested = match SteamGridDb::new(transport.as_ref(), key).check_key() {
                Ok(()) => Tested::Worked,
                Err(
                    ScrapeOutcome::NotConfigured { detail }
                    | ScrapeOutcome::RateLimited { detail, .. }
                    | ScrapeOutcome::Unavailable { detail },
                ) => Tested::Failed(detail),
                Err(_) => Tested::Failed("SteamGridDB could not be checked.".to_string()),
            };
            let _ = send.send(tested);
            context.request_repaint();
        });
        self.testing = Some(receive);
    }

    fn receive(&mut self) {
        let Some(testing) = &self.testing else {
            return;
        };
        match testing.try_recv() {
            Ok(tested) => {
                self.tested = tested;
                self.testing = None;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.tested = Tested::Failed("The test stopped. Try again.".to_string());
                self.testing = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        self.read_configured();
        self.receive();
        let configured = self.configured == Some(true);
        crate::ui::components::card(ui, |ui| {
            egui::CollapsingHeader::new("SteamGridDB: covers, backgrounds, logos and icons")
                .default_open(false)
                .show(ui, |ui| {
                    ui.strong(self.status());
                    ui.label(
                        "Optional. It needs your own free API key, from your SteamGridDB \
                         account preferences.",
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.label("API key");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.typed)
                                .password(true)
                                .desired_width(280.0),
                        );
                        if ui
                            .add_enabled(
                                !self.typed.trim().is_empty() && self.testing.is_none(),
                                egui::Button::new("Save key"),
                            )
                            .clicked()
                        {
                            self.save_key();
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(
                                configured && self.testing.is_none(),
                                egui::Button::new("Test connection"),
                            )
                            .clicked()
                        {
                            self.test(ui.ctx());
                        }
                        if ui
                            .add_enabled(
                                configured && self.testing.is_none(),
                                egui::Button::new("Remove key"),
                            )
                            .clicked()
                        {
                            self.remove_key();
                        }
                        if self.testing.is_some() {
                            ui.spinner();
                            ui.label("Asking SteamGridDB…");
                        }
                    });
                    if let Tested::Failed(why) = &self.tested {
                        ui.add(egui::Label::new(why).wrap());
                    }
                    if let Some(note) = &self.note {
                        ui.add(egui::Label::new(note).wrap());
                    }
                    if let Some(root) = &self.root {
                        let used = RequestLimiter::shared(root)
                            .status(Provider::SteamGridDb)
                            .used_today;
                        ui.weak(format!("Requests EmuWiz has made today: {used}"));
                    }
                    ui.add(egui::Label::new(CREDIT).wrap());
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::metadata_engine::http::{HttpReply, HttpRequest};

    struct Answers(u16);
    impl EngineTransport for Answers {
        fn get(&self, _: &HttpRequest<'_>) -> Result<HttpReply, String> {
            Ok(HttpReply {
                status: self.0,
                retry_after_seconds: None,
                validator: None,
                content_range_start: None,
                body: Box::new(std::io::Cursor::new(
                    br#"{"success":true,"data":[]}"#.to_vec(),
                )),
            })
        }
    }

    fn tested(state: &mut State) -> Tested {
        state.test(&egui::Context::default());
        let tested = state.testing.take().unwrap().recv().unwrap();
        state.tested = tested.clone();
        tested
    }

    #[test]
    fn a_key_already_in_the_private_folder_is_recognised() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        std::fs::create_dir(&config).unwrap();
        store_private_key_in(&config, Provider::SteamGridDb, "not-a-real-key").unwrap();
        let engine = root.path().join("engine");
        let mut state = State::at(Some(engine), Some(config.clone()), |_| {
            Box::new(Answers(200))
        });
        state.read_configured();
        assert_eq!(state.status(), "Configured — connection not verified");
        assert!(read_key(Some(&config), None).is_ok());
        assert_eq!(tested(&mut state), Tested::Worked);
    }

    #[test]
    fn a_key_is_saved_tested_and_removed() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        std::fs::create_dir(&config).unwrap();
        let engine = Some(root.path().to_path_buf());
        let mut state = State::at(engine, Some(config.clone()), |_| Box::new(Answers(200)));
        state.read_configured();
        assert_eq!(state.status(), "Not configured");
        state.typed = "not-a-real-key".to_string();
        state.save_key();
        assert!(state.typed.is_empty());
        assert_eq!(state.status(), "Configured — connection not verified");
        assert_eq!(tested(&mut state), Tested::Worked);
        assert!(state.status().starts_with("Ready"), "{}", state.status());
        state.transport = |_| Box::new(Answers(401));
        assert!(matches!(tested(&mut state), Tested::Failed(_)));
        assert_eq!(state.status(), "Needs attention");
        state.remove_key();
        assert_eq!(state.status(), "Not configured");
        assert!(!private_key_path_in(&config, Provider::SteamGridDb).exists());
        let files = load_provider_key_files(root.path()).unwrap();
        assert_eq!(files.steamgriddb_key_file, None);
    }
}
