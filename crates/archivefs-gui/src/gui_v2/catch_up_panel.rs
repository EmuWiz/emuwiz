//! "Automatic artwork": the on/off switch, Pause, progress and daily limits
//! for the catch-up, on Sources & Providers.

use super::get_artwork::{Progress, catch_up_left};
use archivefs_core::metadata_aggregation::Provider;
use archivefs_core::metadata_engine::{
    catch_up::{CatchUpSettings, DAILY_TOTAL},
    now_unix,
    policy::{load_policy, save_policy},
    provider_registry::is_free,
    runner::engine_root,
};
use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static RESUME: AtomicBool = AtomicBool::new(false);

/// True once after the person asked for the catch-up to carry on.
pub(super) fn take_resume() -> bool {
    RESUME.swap(false, Ordering::AcqRel)
}

const PROVIDERS: [(Provider, &str); 5] = [
    (Provider::Hasheous, "Hasheous"),
    (Provider::LibretroThumbnails, "Libretro thumbnails"),
    (Provider::SteamGridDb, "SteamGridDB"),
    (Provider::Igdb, "IGDB"),
    (Provider::TheGamesDb, "TheGamesDB"),
];

/// What a limit starts at when the person turns one on.
const FIRST_LIMIT: u32 = 100;

#[derive(Default)]
pub(super) struct State {
    loaded: Option<Loaded>,
    error: Option<String>,
}

struct Loaded {
    root: PathBuf,
    settings: CatchUpSettings,
    /// Days before something not found is looked for again.
    again_after: u32,
    left: (usize, u64),
    read: Instant,
}

impl State {
    pub(super) fn show(&mut self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new("Automatic artwork").show(ui, |ui| self.body(ui));
    }

    fn body(&mut self, ui: &mut egui::Ui) {
        if self.loaded.is_none() {
            let Ok(root) = engine_root() else {
                ui.label("The settings folder could not be found.");
                return;
            };
            self.loaded = Some(Loaded {
                settings: CatchUpSettings::load(&root),
                again_after: load_policy(&root).unwrap_or_default().not_found_days,
                left: catch_up_left(&root),
                read: Instant::now(),
                root,
            });
        }
        let Some(loaded) = self.loaded.as_mut() else {
            return;
        };
        if loaded.read.elapsed() > Duration::from_secs(5) {
            loaded.left = catch_up_left(&loaded.root);
            loaded.read = Instant::now();
        }
        ui.label(
            "When a game becomes verified, EmuWiz looks again at the pictures it held \
             back for it. Verified games with no cover are looked up with the providers you \
             allow, slowly and a few at a time. Your own pictures and details are never \
             replaced.",
        );
        let before = loaded.settings.clone();
        ui.checkbox(&mut loaded.settings.enabled, "Do this automatically");
        let mut resumed = !before.enabled && loaded.settings.enabled;
        if loaded.settings.enabled {
            let label = if loaded.settings.paused {
                "Resume"
            } else {
                "Pause"
            };
            if ui.button(label).clicked() {
                loaded.settings.paused = !loaded.settings.paused;
                resumed = !loaded.settings.paused;
            }
        }
        ui.label(describe(
            &loaded.settings,
            Progress::now(),
            loaded.left,
            now_unix(),
        ));
        let covers = super::artwork_fill::line();
        if loaded.settings.may_run() && !covers.is_empty() {
            ui.label(covers);
        }
        ui.add_space(4.0);
        ui.strong("Most requests in a day");
        ui.label("Counts all of today's requests. Only the automatic work stops at the limit.");
        ui.horizontal(|ui| {
            let total = &mut loaded.settings.daily_total;
            let mut limited = total.is_some();
            if ui
                .checkbox(&mut limited, "All providers together")
                .changed()
            {
                *total = limited.then_some(DAILY_TOTAL);
            }
            match total {
                Some(total) => {
                    ui.add(egui::DragValue::new(total).range(0..=100_000));
                }
                None => {
                    ui.label("no limit");
                }
            }
        });
        for (provider, name) in PROVIDERS {
            ui.horizontal(|ui| {
                let mut limited = loaded.settings.daily_limits.contains_key(&provider);
                if ui.checkbox(&mut limited, name).changed() {
                    if limited {
                        loaded.settings.daily_limits.insert(provider, FIRST_LIMIT);
                    } else {
                        loaded.settings.daily_limits.remove(&provider);
                    }
                }
                if let Some(limit) = loaded.settings.daily_limits.get_mut(&provider) {
                    ui.add(egui::DragValue::new(limit).range(0..=100_000));
                }
            });
        }
        ui.add_space(4.0);
        let days = loaded.again_after;
        ui.horizontal(|ui| {
            ui.label("Look again for what was not found after");
            ui.add(egui::DragValue::new(&mut loaded.again_after).range(1..=3650));
            ui.label("days");
        });
        if loaded.again_after != days {
            self.error = load_policy(&loaded.root)
                .and_then(|mut policy| {
                    policy.not_found_days = loaded.again_after;
                    save_policy(&loaded.root, &policy)
                })
                .err();
        }
        ui.add_space(4.0);
        ui.label(
            "Automatic artwork asks the providers you allow. Hasheous, Libretro \
             thumbnails, SteamGridDB, IGDB and TheGamesDB cannot charge you through \
             EmuWiz. Extra TheGamesDB requests you may have bought are kept for your \
             own use.",
        );
        for (provider, name) in PROVIDERS {
            if is_free(provider) {
                continue;
            }
            let mut agreed = loaded.settings.cost_agreed.contains(&provider);
            if ui
                .checkbox(
                    &mut agreed,
                    format!("Ask {name} automatically (it may cost money)"),
                )
                .changed()
            {
                if agreed {
                    loaded.settings.cost_agreed.insert(provider);
                } else {
                    loaded.settings.cost_agreed.remove(&provider);
                }
            }
        }
        if loaded.settings != before {
            self.error = loaded.settings.save(&loaded.root).err();
            if resumed && self.error.is_none() {
                RESUME.store(true, Ordering::Release);
                ui.ctx().request_repaint();
            }
        }
        if let Some(error) = &self.error {
            ui.label(format!("Not saved: {error}"));
        }
        if Progress::now().is_some() {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
    }
}

/// The one line that says what the catch-up is doing.
fn describe(
    settings: &CatchUpSettings,
    running: Option<(usize, usize)>,
    (left, not_before): (usize, u64),
    now: u64,
) -> String {
    let games = |count: usize| {
        if count == 1 {
            "1 game".to_string()
        } else {
            format!("{count} games")
        }
    };
    if !settings.enabled {
        return "Off.".to_string();
    }
    if settings.paused {
        return match running {
            Some(_) => "Pausing after the game in hand.".to_string(),
            None => format!("Paused. {} unfinished.", games(left)),
        };
    }
    if let Some((done, total)) = running {
        return format!("Working: {done} of {}.", games(total));
    }
    if left == 0 {
        return "Nothing waiting.".to_string();
    }
    if not_before > now {
        let minutes = (not_before - now).div_ceil(60);
        return format!(
            "{} unfinished. Trying again in about {minutes} minutes.",
            games(left)
        );
    }
    format!("{} unfinished.", games(left))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catch_up_line_says_what_is_happening() {
        let mut settings = CatchUpSettings::default();
        assert_eq!(describe(&settings, None, (0, 0), 10), "Nothing waiting.");
        assert_eq!(
            describe(&settings, Some((3, 10)), (10, 0), 10),
            "Working: 3 of 10 games."
        );
        assert_eq!(
            describe(&settings, None, (1, 3610), 10),
            "1 game unfinished. Trying again in about 60 minutes."
        );
        settings.paused = true;
        assert_eq!(
            describe(&settings, None, (2, 0), 10),
            "Paused. 2 games unfinished."
        );
        settings.enabled = false;
        assert_eq!(describe(&settings, None, (2, 0), 10), "Off.");
    }
}
