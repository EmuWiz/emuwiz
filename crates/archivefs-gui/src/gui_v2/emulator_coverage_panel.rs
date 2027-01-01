//! "What your emulators cover": one line per game system in the library
//! (ready, plays through a lesser option, can be set up, unsupported) and a
//! preview of the missing emulators EmuWiz could add. Read-only: the actual
//! download keeps its existing confirmation on the Emulator Setup page.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use archivefs_core::emulator_coverage::{
    BulkSetupItem, CoverageState, FetchedCopy, InstalledSet, SystemCoverage, bulk_setup_plan,
    coverage, describe, manual_line, manual_suggestions, with_fetched_copies,
};
use archivefs_core::managed_emulator_install::first_start::{
    FirstStartSettings, first_start_settings,
};
use eframe::egui;

use super::App;
use super::environment::EnvironmentSnapshot;
use super::routes::{Route, Section};
use crate::ui::components::collapsible_section;
use crate::ui::page_kit::{self, Chip, status_chip};

/// What is installed, from the lifecycle view the Emulators page already uses.
pub(super) fn installed_set(environment: &EnvironmentSnapshot) -> InstalledSet {
    let standalone = environment
        .lifecycle
        .iter()
        .filter(|projection| !projection.installations.is_empty())
        .map(|projection| projection.emulator_id.clone())
        .collect();
    let retroarch = environment.lifecycle.iter().any(|projection| {
        projection.emulator_id == "RetroArch" && !projection.installations.is_empty()
    });
    let installed = InstalledSet {
        standalone,
        retroarch,
        // Only the cores the RetroArch EmuWiz starts can load.
        cores: archivefs_core::emulator_candidates::cores_of_used_retroarch(
            &environment.lifecycle,
            &environment.retroarch_cores_by_install,
        ),
        missing_rom_zip: missing_rom_zips(),
        unstarted: BTreeMap::new(),
        settings_refused: BTreeSet::new(),
    };
    // A copy the one-click setup fetched is not in the lifecycle list. Play
    // finds it, but only once the emulator has made its own settings.
    with_fetched_copies(installed, &fetched_copies().unwrap_or_default())
}

/// The remembered look at the fetched copies. The look itself runs on a worker:
/// the finders ask for programs in every PATH folder and for the chosen one,
/// which may be on a drive that does not answer.
#[derive(Default)]
struct Look {
    copies: Option<Vec<FetchedCopy>>,
    /// When the last look ended; `None` when another one is wanted now.
    at: Option<Instant>,
    running: bool,
    /// Asked again while a look was under way: that one may have been too early.
    again: bool,
    /// Emulators whose settings came or went between two looks, not yet told.
    changed: Vec<String>,
}

impl Look {
    fn due(&self) -> bool {
        !self.running && self.at.is_none_or(|at| at.elapsed() >= LOOK_EVERY)
    }

    fn answer(&mut self, copies: Vec<FetchedCopy>) {
        if let Some(before) = &self.copies {
            for copy in &copies {
                let had = before
                    .iter()
                    .any(|old| old.emulator == copy.emulator && old.has_settings);
                if had != copy.has_settings {
                    self.changed.push(copy.emulator.to_ascii_lowercase());
                }
            }
        }
        self.copies = Some(copies);
        self.running = false;
        self.at = (!std::mem::take(&mut self.again)).then(Instant::now);
    }

    fn refresh(&mut self) {
        self.at = None;
        self.again = self.running;
    }

    /// Whether a copy waits for its first start, by whatever way it comes.
    fn waiting(&self) -> bool {
        self.copies.as_ref().is_none_or(|copies| {
            copies
                .iter()
                .any(|copy| !copy.has_settings && !copy.settings_refused)
        })
    }
}

const LOOK_EVERY: Duration = Duration::from_secs(3);

static LOOK: Mutex<Look> = Mutex::new(Look {
    copies: None,
    at: None,
    running: false,
    again: false,
    changed: Vec::new(),
});

fn look() -> std::sync::MutexGuard<'static, Look> {
    LOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Forgets the remembered look, so whether each fetched emulator has made its
/// settings is asked again (after one was opened and closed, or installed).
pub(super) fn refresh_fetched_copies() {
    look().refresh();
}

/// Starts a look on a worker when the last one is older than a few seconds.
pub(super) fn look_at_fetched_copies(context: &egui::Context) {
    // Test builds never look at the machine's own files.
    if cfg!(test) || !look().due() {
        return;
    }
    look().running = true;
    let context = context.clone();
    std::thread::spawn(move || {
        let copies = read_fetched_copies();
        look().answer(copies);
        context.request_repaint();
    });
}

/// The copies as last seen; `None` until the first look answered.
pub(super) fn fetched_copies() -> Option<Vec<FetchedCopy>> {
    if cfg!(test) {
        return Some(Vec::new());
    }
    look().copies.clone()
}

/// Whether what [`fetched_copies`] says is being asked again.
pub(super) fn fetched_copies_in_doubt() -> bool {
    look().at.is_none()
}

/// The emulators whose settings came or went since the last call. Asked on
/// every frame of every page, because the person may open the downloaded
/// program without EmuWiz: Play must follow then too.
pub(super) fn settings_changed_now(context: &egui::Context) -> Vec<String> {
    if look().waiting() {
        look_at_fetched_copies(context);
        if !cfg!(test) {
            context.request_repaint_after(LOOK_EVERY);
        }
    }
    std::mem::take(&mut look().changed)
}

/// Worker only.
fn read_fetched_copies() -> Vec<FetchedCopy> {
    archivefs_core::diagnostics::profiles::discover_managed_appimage_installations()
        .into_iter()
        .map(|found| {
            let settings = first_start_settings(&found.emulator);
            FetchedCopy {
                has_settings: settings == FirstStartSettings::Exist,
                settings_refused: settings == FirstStartSettings::CannotTell,
                program: found
                    .executable
                    .as_ref()
                    .map(|path| path.display.clone())
                    .unwrap_or_default(),
                emulator: found.emulator,
            }
        })
        .collect()
}

/// Systems MAME plays through a machine whose ROM zip is not in a ROM folder,
/// from the cached background check the Play card uses (nothing is scanned
/// here).
fn missing_rom_zips() -> BTreeMap<String, String> {
    use archivefs_core::launch::mame_software::{SOFTWARE_MACHINES, SoftwareSetup};
    SOFTWARE_MACHINES
        .iter()
        .filter_map(
            |machine| match super::mame_software_setup::setup(machine.platform)?? {
                SoftwareSetup::BiosMissing(file) => {
                    Some((machine.platform.to_ascii_lowercase(), file))
                }
                _ => None,
            },
        )
        .collect()
}

/// Games per system, from what the library already holds in memory. Games
/// whose system is not known yet are no system of their own.
pub(super) fn library_counts<'a>(
    platforms: impl Iterator<Item = &'a str>,
) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for platform in platforms.filter(|p| !p.is_empty() && *p != super::library::UNKNOWN_PLATFORM) {
        *counts.entry(platform.to_string()).or_default() += 1;
    }
    counts
}

fn chip(state: &CoverageState) -> (&'static str, Chip) {
    match state {
        CoverageState::Working { .. } => ("Ready", Chip::Good),
        CoverageState::Alternative { .. } => ("Plays", Chip::Neutral),
        CoverageState::NeedsBios { .. } => ("Needs BIOS", Chip::Attention),
        CoverageState::Available { .. } => ("Not set up", Chip::Attention),
        CoverageState::NotStarted { .. } => ("Open it once", Chip::Attention),
        CoverageState::SettingsRefused { .. } => ("Needs attention", Chip::Attention),
        CoverageState::Unsupported => ("No emulator known", Chip::Neutral),
        CoverageState::NoLaunchSupport => ("EmuWiz can't start it yet", Chip::Neutral),
    }
}

fn summary(rows: &[SystemCoverage]) -> String {
    let ready = rows
        .iter()
        .filter(|r| {
            matches!(
                r.state,
                CoverageState::Working { .. } | CoverageState::Alternative { .. }
            )
        })
        .count();
    format!("{ready} of {} game systems can be played now.", rows.len())
}

fn plan_line(item: &BulkSetupItem) -> String {
    let games: usize = item.systems.iter().map(|s| s.1).sum();
    let names: Vec<&str> = item.systems.iter().map(|s| s.0.as_str()).collect();
    let games_text = if games == 1 {
        "1 game".to_string()
    } else {
        format!("{games} games")
    };
    format!("{} for {} ({games_text})", item.emulator, names.join(", "))
}

/// The plan items the one-click setup will really fetch (their system has no
/// working option today). The rest are optional extras: offered one at a
/// time, never listed as something the one-click setup does.
pub(super) fn offered_by_one_click(plan: &[BulkSetupItem]) -> Vec<&BulkSetupItem> {
    plan.iter().filter(|item| item.fills_a_gap).collect()
}

impl App {
    /// Returns the route to open when the player asks to set things up.
    pub(super) fn emulator_coverage_section(&self, ui: &mut egui::Ui) -> Option<Route> {
        let environment = self.environment.as_ref()?;
        if self.library.games.is_empty() {
            return None;
        }
        look_at_fetched_copies(ui.ctx());
        if fetched_copies().is_none() {
            // Without this answer a downloaded emulator would be offered again.
            ui.label("Checking which emulators EmuWiz downloaded…");
            return None;
        }
        let installed = installed_set(environment);
        let counts = library_counts(self.library.games.iter().map(|g| g.platform.as_str()));
        let rows = coverage(&counts, &installed);
        let plan = bulk_setup_plan(&rows, &installed);
        let manual = manual_suggestions(&rows, &installed);
        let offered = offered_by_one_click(&plan);
        let mut go = None;
        ui.add_space(page_kit::GAP);
        collapsible_section(
            ui,
            "emulator_centre_coverage",
            "What your emulators cover",
            !offered.is_empty(),
            |ui| {
                ui.label(egui::RichText::new(summary(&rows)).size(page_kit::BODY));
                if !plan.is_empty() {
                    if !offered.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new("EmuWiz can set these up for you:")
                                .size(page_kit::BODY)
                                .strong(),
                        );
                        for item in &offered {
                            ui.label(
                                egui::RichText::new(format!("- {}", plan_line(item)))
                                    .size(page_kit::SMALL),
                            );
                        }
                        ui.label(
                            egui::RichText::new(
                                "Only emulators you do not have yet. Nothing already installed is replaced and your settings are not touched. You see the exact releases and confirm before anything downloads.",
                            )
                            .size(page_kit::SMALL),
                        );
                    }
                    self.bulk_setup.show(ui, &plan);
                    if page_kit::secondary_button(ui, "Choose one at a time").clicked() {
                        go = Some(Route::Section(Section::Emulators));
                    }
                }
                if !manual.is_empty() {
                    ui.add_space(4.0);
                    let list: Vec<String> = manual
                        .iter()
                        .map(|(name, games)| manual_line(name, *games))
                        .collect();
                    ui.label(
                        egui::RichText::new(format!(
                            "Optional upgrades you can download yourself: {}.",
                            list.join(", ")
                        ))
                        .size(page_kit::SMALL),
                    );
                }
                ui.add_space(6.0);
                collapsible_section(
                    ui,
                    "emulator_centre_coverage_all",
                    "Every game system",
                    false,
                    |ui| {
                        for row in &rows {
                            ui.horizontal_wrapped(|ui| {
                                let (label, kind) = chip(&row.state);
                                status_chip(ui, label, kind);
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{} ({}): {}",
                                        row.system,
                                        row.items,
                                        describe(&row.state)
                                    ))
                                    .size(page_kit::SMALL),
                                );
                            });
                        }
                    },
                );
            },
        );
        go
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, games: usize, fills_a_gap: bool) -> BulkSetupItem {
        BulkSetupItem {
            emulator: name.to_string(),
            systems: vec![("Demo".to_string(), games)],
            fills_a_gap,
        }
    }

    fn copy(has_settings: bool) -> FetchedCopy {
        FetchedCopy {
            emulator: "PPSSPP".into(),
            program: "/data/emulators/x/x.AppImage".into(),
            has_settings,
            settings_refused: false,
        }
    }

    #[test]
    fn settings_that_appear_by_any_way_are_told_once() {
        let mut look = Look::default();
        assert!(look.waiting() && look.due());
        // The first look is what is, not a change.
        look.answer(vec![copy(false)]);
        assert!(look.changed.is_empty());
        assert!(look.waiting(), "looked at again on every page");
        // The person started the program outside EmuWiz: no process of ours
        // closed, only the settings are there now.
        look.answer(vec![copy(true)]);
        assert_eq!(std::mem::take(&mut look.changed), ["ppsspp"]);
        look.answer(vec![copy(true)]);
        assert!(look.changed.is_empty());
        assert!(!look.waiting());
        // And when they go again.
        look.answer(vec![copy(false)]);
        assert_eq!(look.changed, ["ppsspp"]);
    }

    #[test]
    fn a_look_that_may_have_been_too_early_is_repeated() {
        let mut look = Look {
            running: true,
            ..Look::default()
        };
        look.refresh();
        assert!(!look.due(), "one look at a time");
        look.answer(vec![copy(false)]);
        assert!(look.due(), "asked again at once");
        look.answer(vec![copy(true)]);
        assert!(!look.due());
    }

    #[test]
    fn a_plan_with_only_optional_items_offers_nothing_to_set_up() {
        let plan = [item("One", 3, false), item("Two", 1, false)];
        assert!(offered_by_one_click(&plan).is_empty());
    }

    #[test]
    fn a_mixed_plan_offers_only_the_items_that_fill_a_gap() {
        let plan = [item("One", 3, false), item("Two", 1, true)];
        let offered = offered_by_one_click(&plan);
        assert_eq!(offered.len(), 1);
        assert_eq!(offered[0].emulator, "Two");
    }

    #[test]
    fn one_game_is_not_called_one_games() {
        assert_eq!(plan_line(&item("Two", 1, true)), "Two for Demo (1 game)");
        assert_eq!(plan_line(&item("Two", 2, true)), "Two for Demo (2 games)");
    }

    #[test]
    fn counts_group_games_by_system_and_skip_blanks() {
        let counts = library_counts(
            [
                "SNES",
                "SNES",
                "",
                super::super::library::UNKNOWN_PLATFORM,
                "PSX",
            ]
            .into_iter(),
        );
        assert_eq!(counts.get("SNES"), Some(&2));
        assert_eq!(counts.get("PSX"), Some(&1));
        assert_eq!(counts.len(), 2);
    }

    #[test]
    fn nothing_known_to_be_installed_gives_an_empty_set() {
        let set = installed_set(&EnvironmentSnapshot::default());
        assert!(set.standalone.is_empty() && !set.retroarch);
    }
}
