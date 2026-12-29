//! Game Details "Achievements": RetroAchievements for the selected game,
//! looked up only when the person presses the button.
//!
//! RetroAchievements is a community service. What leaves this computer on a
//! click (see [`archivefs_core::retroachievements::lookup`]): the system's
//! RetroAchievements number, once a month, to fetch that system's public game
//! list; then, only with an account set up here and only for a game that has
//! achievements, that game's RetroAchievements number and the person's own
//! user name. The game is recognised on this computer by the checksum of its
//! exact catalogue match. Nothing is looked up in the background.
//!
//! "Recognised by RetroAchievements" is their list's answer, shown as such:
//! it never verifies the game, never changes the Library, its identity or
//! launch checks. Results are kept in memory for this session only.

use super::library::Game;
use archivefs_core::app_dirs::config_dir;
use archivefs_core::metadata_aggregation::Provider;
use archivefs_core::metadata_engine::{
    default_engine_root,
    http::UreqEngineTransport,
    keys::{ProviderKey, private_key_path_in, remove_private_key_in, store_private_key_in},
    limiter::{LimitedEngineTransport, Priority, RequestLimiter},
};
use archivefs_core::retroachievements::lookup::{
    self, CheckOutcome, Client, GameProgress, ListedGame,
};
use eframe::egui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

pub(super) const CHECK_LABEL: &str = "Check achievements";
pub(super) const CHECK_HINT: &str = "Sends RetroAchievements only this system's number (at most once a month) and, with your account set up, this game's RetroAchievements number and your user name. Nothing else about your library.";
pub(super) const NOT_VERIFICATION: &str = "This is RetroAchievements' own list. It does not verify the game or change anything in your library.";
pub(super) const NOT_SUPPORTED: &str = "EmuWiz cannot look up achievements for this system yet.";
pub(super) const NEEDS_EXACT_MATCH: &str = "Achievements are found by the checksum of this game's exact catalogue match, and it has none yet.";
pub(super) const NEEDS_KEY: &str =
    "Add your RetroAchievements web API key below to look up achievements.";
pub(super) const NOT_LISTED: &str =
    "RetroAchievements does not list this exact version of the game.";
pub(super) const SEVERAL: &str = "RetroAchievements lists this exact file under more than one game, so EmuWiz does not pick one.";
pub(super) const NO_ACCOUNT: &str =
    "Add your RetroAchievements user name below to see which ones you have earned.";

/// What one click asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Ask {
    pub platform: String,
    pub md5: String,
    pub username: Option<String>,
}

pub(super) type Lookup = Arc<dyn Fn(&Ask) -> Result<CheckOutcome, String> + Send + Sync>;

fn live_lookup(config: Option<PathBuf>, engine_root: Option<PathBuf>) -> Lookup {
    Arc::new(move |ask: &Ask| {
        let config = config
            .as_deref()
            .ok_or_else(|| "EmuWiz has no settings folder.".to_string())?;
        let root = engine_root
            .as_deref()
            .ok_or_else(|| "EmuWiz has no data folder.".to_string())?;
        let key = ProviderKey::load_private_in(config, Provider::RetroAchievements)
            .map_err(|_| NEEDS_KEY.to_string())?;
        let transport = LimitedEngineTransport::new(
            UreqEngineTransport::new(),
            RequestLimiter::shared(root),
            Provider::RetroAchievements,
            Priority::Foreground,
        );
        let client = Client::new(&transport, &key);
        lookup::check_game(
            &client,
            &ask.platform,
            Some(&ask.md5),
            ask.username.as_deref(),
            root,
            archivefs_core::retroachievements::now_unix_seconds(),
        )
        .map_err(|error| error.message())
    })
}

/// What the block can do for a game before anything is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Basis {
    Unavailable(&'static str),
    /// The checksum of the game's exact catalogue match.
    Ready(String),
}

pub(super) fn basis(game: &Game) -> Basis {
    if lookup::console_for_platform(&game.platform).is_none() {
        return Basis::Unavailable(NOT_SUPPORTED);
    }
    let md5 = game
        .dat_exact
        .and(game.dat_exact_hashes.as_ref())
        .and_then(|hashes| hashes.md5.as_deref())
        .map(|md5| md5.trim().to_ascii_lowercase())
        .filter(|md5| md5.len() == 32 && md5.bytes().all(|b| b.is_ascii_hexdigit()));
    match md5 {
        Some(md5) => Basis::Ready(md5),
        None => Basis::Unavailable(NEEDS_EXACT_MATCH),
    }
}

enum Phase {
    Asking(Receiver<Result<CheckOutcome, String>>),
    Done(Result<CheckOutcome, String>),
}

struct Entry {
    md5: String,
    phase: Phase,
}

pub(super) struct State {
    config: Option<PathBuf>,
    lookup: Lookup,
    entries: HashMap<i64, Entry>,
    /// The key being typed. Cleared as soon as it is saved.
    typed_key: String,
    typed_user: String,
    /// Read once, then kept by the buttons here.
    account: Option<Account>,
    note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Account {
    key: bool,
    username: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        let config = config_dir().ok();
        let engine_root = default_engine_root().ok();
        let lookup = live_lookup(config.clone(), engine_root.clone());
        Self::with(config, engine_root, lookup)
    }
}

/// Whether a key file is there, without reading it.
fn key_present(config: &Path) -> bool {
    std::fs::symlink_metadata(private_key_path_in(config, Provider::RetroAchievements))
        .is_ok_and(|metadata| metadata.file_type().is_file())
}

impl State {
    /// Tests of other pages: no settings folder, and nothing is ever asked.
    #[cfg(test)]
    pub(super) fn offline() -> Self {
        Self::with(None, None, Arc::new(|_: &Ask| Err("offline".to_string())))
    }

    pub(super) fn with(
        config: Option<PathBuf>,
        _engine_root: Option<PathBuf>,
        lookup: Lookup,
    ) -> Self {
        Self {
            config,
            lookup,
            entries: HashMap::new(),
            typed_key: String::new(),
            typed_user: String::new(),
            account: None,
            note: None,
        }
    }

    fn account(&mut self) -> Account {
        if self.account.is_none() {
            self.account = Some(match self.config.as_deref() {
                Some(config) => Account {
                    key: key_present(config),
                    username: lookup::load_account(config).map(|account| account.username),
                },
                None => Account {
                    key: false,
                    username: None,
                },
            });
        }
        self.account.clone().unwrap_or(Account {
            key: false,
            username: None,
        })
    }

    pub(super) fn save_account(&mut self) {
        let key = std::mem::take(&mut self.typed_key);
        let user = self.typed_user.trim().to_string();
        let Some(config) = self.config.clone() else {
            self.note = Some("EmuWiz has no settings folder.".to_string());
            return;
        };
        let mut saved = Ok(());
        if !user.is_empty() {
            saved = lookup::save_account(&config, &user);
        }
        if saved.is_ok() && !key.trim().is_empty() {
            saved =
                store_private_key_in(&config, Provider::RetroAchievements, key.trim()).map(|_| ());
        }
        self.account = None;
        self.note = Some(match saved {
            Ok(()) => {
                self.typed_user.clear();
                // A new account's progress is not the old one's.
                self.entries.clear();
                "Saved. The key is kept in a file only you can read.".to_string()
            }
            Err(why) => why,
        });
    }

    pub(super) fn remove_account(&mut self) {
        let removed = self
            .config
            .as_deref()
            .ok_or_else(|| "EmuWiz has no settings folder.".to_string())
            .and_then(|config| {
                remove_private_key_in(config, Provider::RetroAchievements)?;
                lookup::remove_account(config)
            });
        self.account = None;
        self.entries.clear();
        self.note = Some(match removed {
            Ok(()) => "RetroAchievements account removed from EmuWiz.".to_string(),
            Err(why) => why,
        });
    }

    /// Starts one lookup off the UI thread. Nothing happens without a key,
    /// for a game that cannot be looked up, or while one is running.
    pub(super) fn start(&mut self, game: &Game, context: Option<egui::Context>) -> bool {
        let Basis::Ready(md5) = basis(game) else {
            return false;
        };
        let account = self.account();
        if !account.key {
            return false;
        }
        let id = game.archive.id;
        if self
            .entries
            .get(&id)
            .is_some_and(|entry| matches!(entry.phase, Phase::Asking(_)))
        {
            return false;
        }
        let ask = Ask {
            platform: game.platform.clone(),
            md5: md5.clone(),
            username: account.username,
        };
        let (sender, receiver) = mpsc::channel();
        let lookup = Arc::clone(&self.lookup);
        crate::gui_v2::backend::spawn_worker(move || {
            let _ = sender.send(lookup(&ask));
            if let Some(context) = context {
                context.request_repaint();
            }
        });
        self.entries.insert(
            id,
            Entry {
                md5,
                phase: Phase::Asking(receiver),
            },
        );
        true
    }

    pub(super) fn poll(&mut self) {
        for entry in self.entries.values_mut() {
            if let Phase::Asking(receiver) = &entry.phase {
                match receiver.try_recv() {
                    Ok(result) => entry.phase = Phase::Done(result),
                    Err(TryRecvError::Disconnected) => {
                        entry.phase = Phase::Done(Err(
                            "The lookup stopped before it answered. Try again.".to_string(),
                        ));
                    }
                    Err(TryRecvError::Empty) => {}
                }
            }
        }
    }

    /// The finished answer for this game's current checksum, if any.
    fn result(&self, game: &Game, md5: &str) -> Option<&Phase> {
        self.entries
            .get(&game.archive.id)
            .filter(|entry| entry.md5 == md5)
            .map(|entry| &entry.phase)
    }

    /// Plain lines describing what the block shows (also used by tests).
    #[cfg(test)]
    pub(super) fn summary(&mut self, game: &Game) -> Vec<String> {
        let md5 = match basis(game) {
            Basis::Unavailable(why) => return vec![why.to_string()],
            Basis::Ready(md5) => md5,
        };
        let account = self.account();
        let mut lines = Vec::new();
        match self.result(game, &md5) {
            None if !account.key => lines.push(NEEDS_KEY.to_string()),
            None => {}
            Some(Phase::Asking(_)) => lines.push("Asking RetroAchievements…".to_string()),
            Some(Phase::Done(Err(why))) => lines.push(why.clone()),
            Some(Phase::Done(Ok(outcome))) => lines.extend(outcome_lines(outcome)),
        }
        lines
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, game: &Game) {
        self.poll();
        let account = self.account();
        let basis = basis(game);
        match &basis {
            Basis::Unavailable(why) => {
                ui.weak(*why);
            }
            Basis::Ready(md5) => {
                let asking = matches!(self.result(game, md5), Some(Phase::Asking(_)));
                ui.horizontal_wrapped(|ui| {
                    let done = matches!(self.result(game, md5), Some(Phase::Done(_)));
                    let label = if done {
                        "Check achievements again"
                    } else {
                        CHECK_LABEL
                    };
                    if ui
                        .add_enabled(account.key && !asking, egui::Button::new(label))
                        .on_hover_text(CHECK_HINT)
                        .clicked()
                    {
                        self.start(game, Some(ui.ctx().clone()));
                    }
                    if asking {
                        ui.spinner();
                        ui.label("Asking RetroAchievements…");
                    }
                });
                match self.result(game, md5) {
                    None if !account.key => {
                        ui.weak(NEEDS_KEY);
                    }
                    Some(Phase::Done(Err(why))) => {
                        ui.add(egui::Label::new(why.as_str()).wrap());
                    }
                    Some(Phase::Done(Ok(outcome))) => show_outcome(ui, outcome),
                    _ => {}
                }
            }
        }
        self.account_setup(ui, &account);
    }

    fn account_setup(&mut self, ui: &mut egui::Ui, account: &Account) {
        let status = match (account.key, &account.username) {
            (true, Some(name)) => format!("Account: {name}"),
            (true, None) => "Key saved; no user name yet".to_string(),
            (false, _) => "Not set up".to_string(),
        };
        egui::CollapsingHeader::new(format!("RetroAchievements account — {status}"))
            .id_salt("retroachievements-account")
            // Closed: an optional form must not push the page down on every game.
            .default_open(false)
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(
                        "Optional. Your user name and your web API key are on your \
                         RetroAchievements control panel. The key is kept in a file only \
                         you can read; EmuWiz never reads the login your emulators keep.",
                    )
                    .wrap(),
                );
                ui.horizontal_wrapped(|ui| {
                    ui.label("User name");
                    ui.add(egui::TextEdit::singleline(&mut self.typed_user).desired_width(180.0));
                    ui.label("Web API key");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.typed_key)
                            .password(true)
                            .desired_width(240.0),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    let typed =
                        !self.typed_key.trim().is_empty() || !self.typed_user.trim().is_empty();
                    if ui.add_enabled(typed, egui::Button::new("Save")).clicked() {
                        self.save_account();
                    }
                    if ui
                        .add_enabled(
                            account.key || account.username.is_some(),
                            egui::Button::new("Remove account"),
                        )
                        .clicked()
                    {
                        self.remove_account();
                    }
                });
                if let Some(note) = &self.note {
                    ui.add(egui::Label::new(note.as_str()).wrap());
                }
            });
    }
}

fn recognised_line(game: &ListedGame) -> String {
    format!(
        "Recognised by RetroAchievements: {} — {} achievements, {} points.",
        game.title, game.num_achievements, game.points
    )
}

fn progress_line(progress: &GameProgress) -> String {
    let mut line = format!(
        "You have earned {} of {}",
        progress.awarded, progress.num_achievements
    );
    if let Some(completion) = &progress.completion {
        line.push_str(&format!(" ({completion})"));
    }
    if progress.awarded_hardcore > 0 {
        line.push_str(&format!(", {} in hardcore mode", progress.awarded_hardcore));
    }
    line.push('.');
    line
}

pub(super) fn outcome_lines(outcome: &CheckOutcome) -> Vec<String> {
    match outcome {
        CheckOutcome::ConsoleNotSupported => vec![NOT_SUPPORTED.to_string()],
        CheckOutcome::NotVerified => vec![NEEDS_EXACT_MATCH.to_string()],
        CheckOutcome::NotListed => vec![NOT_LISTED.to_string()],
        CheckOutcome::Several(_) => vec![SEVERAL.to_string()],
        CheckOutcome::Recognised { game, progress } => {
            let mut lines = vec![recognised_line(game)];
            match progress {
                Some(progress) => lines.push(progress_line(progress)),
                None if game.num_achievements == 0 => {
                    lines.push("This game has no achievements yet.".to_string())
                }
                None => lines.push(NO_ACCOUNT.to_string()),
            }
            lines.push(NOT_VERIFICATION.to_string());
            lines
        }
    }
}

fn show_outcome(ui: &mut egui::Ui, outcome: &CheckOutcome) {
    let lines = outcome_lines(outcome);
    for line in &lines {
        if line == NOT_VERIFICATION {
            continue;
        }
        ui.add(egui::Label::new(line.as_str()).wrap());
    }
    if let CheckOutcome::Recognised { game, progress } = outcome {
        ui.hyperlink_to("Open on RetroAchievements", lookup::game_page_url(game.id));
        if let Some(progress) = progress
            && !progress.achievements.is_empty()
        {
            egui::CollapsingHeader::new(format!("Achievements ({})", progress.achievements.len()))
                .id_salt(("retroachievements-list", game.id))
                .default_open(false)
                .show(ui, |ui| {
                    for achievement in &progress.achievements {
                        let earned =
                            achievement.earned.is_some() || achievement.earned_hardcore.is_some();
                        let mark = if earned { "✔" } else { "○" };
                        let mut text = format!(
                            "{mark} {} ({} points)",
                            achievement.title, achievement.points
                        );
                        if let Some(description) = &achievement.description {
                            text.push_str(&format!(" — {description}"));
                        }
                        let label = egui::RichText::new(text);
                        ui.add(
                            egui::Label::new(if earned { label.strong() } else { label }).wrap(),
                        );
                    }
                });
        }
        ui.weak(NOT_VERIFICATION);
    }
}

#[cfg(test)]
#[path = "retroachievements_panel_tests.rs"]
mod tests;
