//! IGDB on Sources & Providers: the user's own Twitch application, a small
//! test of it and the provider's credit. Nothing is asked of the service until a button
//! is pressed.

use super::provider_status::{status_words, success_for_key};
use archivefs_core::app_dirs::config_dir;
use archivefs_core::metadata_aggregation::Provider;
use archivefs_core::metadata_engine::{
    default_engine_root,
    http::{EngineTransport, UreqEngineTransport},
    keys::{ProviderKey, private_key_path_in, remove_private_key_in, store_private_key_in},
    limiter::{LimitedEngineTransport, Priority, RequestLimiter},
    now_unix,
    provider::ScrapeOutcome,
    providers::igdb::{CREDIT, Igdb, register_limits},
};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

type Transport = fn(&Path) -> Box<dyn EngineTransport>;

fn provider_transport(engine_root: &Path) -> Box<dyn EngineTransport> {
    Box::new(LimitedEngineTransport::new(
        UreqEngineTransport::new(),
        RequestLimiter::shared(engine_root),
        Provider::Igdb,
        Priority::Foreground,
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tested {
    Not,
    Worked,
    Failed(String),
}

/// Both halves are letters and digits; anything else was mistyped.
fn part(typed: &str) -> Option<&str> {
    let typed = typed.trim();
    (!typed.is_empty() && typed.len() <= 128 && typed.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some(typed)
}

pub(super) struct State {
    root: Option<PathBuf>,
    /// The settings folder, whose private folder keeps a typed key.
    config: Option<PathBuf>,
    transport: Transport,
    /// The two halves being typed. Cleared as soon as they are saved.
    client_id: String,
    secret: String,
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
            client_id: String::new(),
            secret: String::new(),
            configured: None,
            tested: Tested::Not,
            note: None,
            testing: None,
        }
    }

    fn status(&self) -> String {
        let last = self
            .root
            .as_deref()
            .and_then(|root| RequestLimiter::shared(root).last_success_cached(Provider::Igdb))
            .and_then(|at| match &self.config {
                Some(config) => {
                    success_for_key(Some(at), &private_key_path_in(config, Provider::Igdb))
                }
                None => Some(at),
            });
        let verified = match self.tested {
            Tested::Not => None,
            Tested::Worked => Some(true),
            Tested::Failed(_) => Some(false),
        };
        status_words(self.configured == Some(true), verified, last)
    }

    fn read_configured(&mut self) {
        if self.configured.is_some() {
            return;
        }
        self.configured = Some(self.config.as_deref().is_some_and(|config| {
            std::fs::symlink_metadata(private_key_path_in(config, Provider::Igdb)).is_ok()
        }));
    }

    fn save_key(&mut self) {
        let client_id = std::mem::take(&mut self.client_id);
        let secret = std::mem::take(&mut self.secret);
        let (Some(client_id), Some(secret)) = (part(&client_id), part(&secret)) else {
            self.note = Some(
                "Not saved: the Client ID and Client Secret are letters and numbers only. \
                 Paste each into its own box."
                    .to_string(),
            );
            return;
        };
        let saved = self
            .config
            .as_deref()
            .ok_or_else(|| "EmuWiz has no settings folder".to_string())
            .and_then(|config| {
                store_private_key_in(config, Provider::Igdb, &format!("{client_id}:{secret}"))
            });
        self.note = Some(match saved {
            Ok(_) => {
                self.configured = Some(true);
                self.tested = Tested::Not;
                "Saved in a file only you can read.".to_string()
            }
            Err(why) => why,
        });
    }

    fn remove_key(&mut self) {
        let removed = match self.config.as_deref() {
            Some(config) => remove_private_key_in(config, Provider::Igdb).map(|_| ()),
            None => Ok(()),
        };
        self.note = Some(match removed {
            Ok(()) => {
                self.configured = Some(false);
                self.tested = Tested::Not;
                "Forgotten. Pictures and details already saved stay.".to_string()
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
            let key = match config.as_deref() {
                Some(config) => ProviderKey::load_private_in(config, Provider::Igdb),
                None => Err("EmuWiz has no settings folder".to_string()),
            };
            let transport = transport(&root);
            register_limits(&RequestLimiter::shared(&root));
            let tested = match Igdb::new(transport.as_ref(), key).check_key(now_unix()) {
                Ok(()) => {
                    RequestLimiter::shared(&root).note_success(Provider::Igdb);
                    Tested::Worked
                }
                Err(
                    ScrapeOutcome::NotConfigured { detail }
                    | ScrapeOutcome::RateLimited { detail, .. }
                    | ScrapeOutcome::Unavailable { detail },
                ) => Tested::Failed(detail),
                Err(_) => Tested::Failed("IGDB could not be checked.".to_string()),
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
            egui::CollapsingHeader::new(
                "IGDB: descriptions, dates, genres, covers and screenshots",
            )
            .default_open(false)
            .show(ui, |ui| {
                ui.strong(self.status());
                ui.label(
                    "Optional. It needs your own free Twitch application: its Client ID \
                         and Client Secret, from the Twitch developer console.",
                );
                for (name, typed) in [
                    ("Client ID", &mut self.client_id),
                    ("Client Secret", &mut self.secret),
                ] {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(name);
                        ui.add(
                            egui::TextEdit::singleline(typed)
                                .password(true)
                                .desired_width(280.0),
                        );
                    });
                }
                let both = !self.client_id.trim().is_empty() && !self.secret.trim().is_empty();
                if ui
                    .add_enabled(
                        both && self.testing.is_none(),
                        egui::Button::new("Save IGDB details"),
                    )
                    .clicked()
                {
                    self.save_key();
                }
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(
                            configured && self.testing.is_none(),
                            egui::Button::new("Test IGDB connection"),
                        )
                        .clicked()
                    {
                        self.test(ui.ctx());
                    }
                    if ui
                        .add_enabled(
                            configured && self.testing.is_none(),
                            egui::Button::new("Forget IGDB details"),
                        )
                        .clicked()
                    {
                        self.remove_key();
                    }
                    if self.testing.is_some() {
                        ui.spinner();
                        ui.label("Asking IGDB…");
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
                        .status(Provider::Igdb)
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
    use archivefs_core::metadata_engine::http::{HttpPostRequest, HttpReply, HttpRequest};

    struct Answers(u16);
    impl EngineTransport for Answers {
        fn get(&self, _: &HttpRequest<'_>) -> Result<HttpReply, String> {
            Err("IGDB is never asked with a GET".to_string())
        }
        fn post(&self, request: &HttpPostRequest<'_>) -> Result<HttpReply, String> {
            let body: &[u8] = if request.bearer.is_some() {
                b"[]"
            } else {
                br#"{"access_token":"not-a-real-token","expires_in":5000}"#
            };
            Ok(HttpReply {
                status: self.0,
                retry_after_seconds: None,
                validator: None,
                content_range_start: None,
                body: Box::new(std::io::Cursor::new(body.to_vec())),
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
    fn both_halves_are_saved_tested_and_forgotten() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config");
        std::fs::create_dir(&config).unwrap();
        let engine = Some(root.path().to_path_buf());
        let mut state = State::at(engine, Some(config.clone()), |_| Box::new(Answers(200)));
        state.read_configured();
        assert_eq!(state.status(), "Not configured");
        state.client_id = "notanid".to_string();
        state.secret = "has:colon".to_string();
        state.save_key();
        assert_eq!(state.status(), "Not configured");
        assert!(state.secret.is_empty());
        state.client_id = "notarealid".to_string();
        state.secret = "notarealsecret".to_string();
        state.save_key();
        assert!(state.client_id.is_empty() && state.secret.is_empty());
        assert_eq!(state.status(), "Configured — connection not verified");
        assert_eq!(tested(&mut state), Tested::Worked);
        assert!(state.status().starts_with("Ready"), "{}", state.status());
        state.transport = |_| Box::new(Answers(401));
        assert!(matches!(tested(&mut state), Tested::Failed(_)));
        assert_eq!(state.status(), "Needs attention");
        state.remove_key();
        assert_eq!(state.status(), "Not configured");
        assert!(!private_key_path_in(&config, Provider::Igdb).exists());
    }
}
