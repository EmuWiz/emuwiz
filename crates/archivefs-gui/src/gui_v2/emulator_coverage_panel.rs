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
        // An emulator that is there is not yet a game that plays.
        CoverageState::Working { .. } | CoverageState::Alternative { .. } => {
            ("Not confirmed yet", Chip::Neutral)
        }
        CoverageState::NeedsBios { .. } => ("Needs BIOS", Chip::Attention),
        CoverageState::Available { .. } => ("Not set up", Chip::Attention),
        CoverageState::NotStarted { .. } => ("Open it once", Chip::Attention),
        CoverageState::SettingsRefused { .. } => ("Needs attention", Chip::Attention),
        CoverageState::Unsupported => ("No emulator known", Chip::Neutral),
        CoverageState::NoLaunchSupport => ("EmuWiz can't start it yet", Chip::Neutral),
    }
}

/// The newest word of the person that a game of one system worked.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Tested {
    unix: i64,
    emulator: String,
    version: Option<String>,
    /// The emulator or core is another one now than it was then.
    changed: bool,
}

/// The newest such word per system. One that still holds for the emulator in
/// use comes before a newer one that does not.
fn tested_systems<'a>(
    confirmed: impl Iterator<Item = (&'a str, &'a super::save_continuity_page::Plays)>,
) -> BTreeMap<String, Tested> {
    use archivefs_core::save_continuity::ran_with::Standing;
    let mut found: BTreeMap<String, Tested> = BTreeMap::new();
    for (system, plays) in confirmed {
        let Some(word) = &plays.confirmed else {
            continue;
        };
        let tested = Tested {
            unix: word.confirmed_unix,
            emulator: word.setup.emulator.clone(),
            version: word.setup.version.clone(),
            changed: plays.standing == Standing::Changed,
        };
        let better = found
            .get(system)
            .is_none_or(|known| (!tested.changed, tested.unix) > (!known.changed, known.unix));
        if better {
            found.insert(system.to_string(), tested);
        }
    }
    found
}

fn has_emulator(state: &CoverageState) -> bool {
    matches!(
        state,
        CoverageState::Working { .. } | CoverageState::Alternative { .. }
    )
}

/// The line of one system: what is there, and what is missing and where it
/// belongs.
fn row_line(row: &SystemCoverage, rom_folder: Option<&std::path::Path>) -> String {
    let words = match &row.state {
        CoverageState::NeedsBios { .. } => format!(
            "{}. {}",
            describe(&row.state),
            super::mame_software_setup::where_it_belongs(rom_folder)
        ),
        CoverageState::Unsupported if row.system == DRAGON => {
            "EmuWiz can start this system's .cas tapes in XRoar, once XRoar and the computer's own ROM file are set up. It cannot start other file types yet.".to_string()
        }
        state => describe(state),
    };
    format!("{} ({}): {words}", row.system, row.items)
}

/// Has a route of its own (XRoar, tapes only), which the table does not list.
const DRAGON: &str = "Dragon / Tandy CoCo";

/// What Play says is wrong with the emulator a system uses, if anything is.
/// Only where no RetroArch core could play the system either: a system that
/// plays is never marked for an emulator it does not need.
fn not_ready<'a>(system: &str, play: Option<&'a super::environment::PlayState>) -> Option<&'a str> {
    let only_this = archivefs_core::emulator_coverage::SYSTEM_PREFERENCES
        .iter()
        .any(|row| row.system.eq_ignore_ascii_case(system) && row.cores.is_empty());
    play.filter(|_| only_this)
        .filter(|play| play.kind != super::environment::PlayStateKind::Ready)
        .map(|play| play.sentence.as_str())
}

/// The chip of one system: "Launch-tested" only on the person's own word, and
/// only while the emulator it was given for is the one there now.
fn row_chip(state: &CoverageState, tested: Option<&Tested>) -> (&'static str, Chip) {
    match tested {
        Some(tested) if has_emulator(state) && !tested.changed => ("Launch-tested", Chip::Good),
        Some(_) if has_emulator(state) => ("Tested before a change", Chip::Neutral),
        _ => chip(state),
    }
}

/// Whether `wrong` is only a hint: the person saw a game work with this very
/// emulator, and Play still starts it.
fn only_a_hint(play: Option<&super::environment::PlayState>, tested: Option<&Tested>) -> bool {
    play.is_some_and(|play| play.kind == super::environment::PlayStateKind::LacksFiles)
        && tested.is_some_and(|tested| !tested.changed)
}

/// The four steps of one system, each said only as far as it is known.
/// `configured`: Play's own answer for that emulator, where it has one.
fn steps_line(
    state: &CoverageState,
    configured: Option<bool>,
    tested: Option<&Tested>,
) -> Option<String> {
    if !has_emulator(state) {
        return None;
    }
    let configured = match configured {
        Some(true) => "yes",
        Some(false) if tested.is_some_and(|tested| !tested.changed) => {
            "enough for the game you confirmed"
        }
        Some(false) => "no, see the Emulators page",
        None => "checked when you open a game",
    };
    let launch = tested.map_or_else(
        || "not confirmed yet. Play works as usual; after a game worked, press \"It worked\" on its page".to_string(),
        |tested| {
            let mut words = super::played_page::when_local(tested.unix);
            if !tested.emulator.is_empty() {
                words.push_str(&format!(" with {}", tested.emulator));
                if let Some(version) = &tested.version {
                    words.push_str(&format!(" {version}"));
                }
            }
            if tested.changed {
                words.push_str(", but the emulator has changed since");
            }
            words
        },
    );
    Some(format!(
        "Installed: yes. Configured: {configured}. Compatible: EmuWiz can start this system with it; each game's file type is checked when you open the game. Launch-tested: {launch}."
    ))
}

/// Play's answer for the emulator a system uses: `None` where Play has none
/// of its own (RetroArch cores, for example).
fn play_of<'a>(
    state: &CoverageState,
    environment: &'a EnvironmentSnapshot,
) -> Option<&'a super::environment::PlayState> {
    let (CoverageState::Working { via } | CoverageState::Alternative { via, .. }) = state else {
        return None;
    };
    environment.play_states.get(&via.to_ascii_lowercase())
}

fn summary(rows: &[SystemCoverage], tested: &BTreeMap<String, Tested>) -> String {
    let there = rows.iter().filter(|row| has_emulator(&row.state)).count();
    let proven = rows
        .iter()
        .filter(|row| row_chip(&row.state, tested.get(&row.system)).0 == "Launch-tested")
        .count();
    let first = format!(
        "You have seen a game work on {proven} of your {} game systems.",
        rows.len()
    );
    match there - proven {
        0 => first,
        1 => format!("{first} 1 other has an emulator installed, but no confirmed game yet."),
        n => format!("{first} {n} others have an emulator installed, but no confirmed game yet."),
    }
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
        let tested = self
            .tools
            .save_continuity
            .loaded
            .as_ref()
            .map(|loaded| {
                tested_systems(self.library.games.iter().filter_map(|game| {
                    Some((game.platform.as_str(), loaded.plays.get(&game.archive.id)?))
                }))
            })
            .unwrap_or_default();
        // Nothing is called untried before that was read.
        let history = &self.tools.save_continuity;
        let unread = (history.loaded.is_none() && !history.is_inert()).then(|| {
            history.error.as_ref().map_or_else(
                || "Checking which games you confirmed as working…".to_string(),
                |why| format!("Which games you confirmed as working could not be read: {why}"),
            )
        });
        let mut go = None;
        ui.add_space(page_kit::GAP);
        collapsible_section(
            ui,
            "emulator_centre_coverage",
            "What your emulators cover",
            !offered.is_empty(),
            |ui| {
                let first = unread.clone().unwrap_or_else(|| summary(&rows, &tested));
                ui.label(egui::RichText::new(first).size(page_kit::BODY));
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
                        let rom_folder = super::mame_software_setup::rom_folder();
                        for row in &rows {
                            let play = play_of(&row.state, environment);
                            let wrong = not_ready(&row.system, play);
                            ui.horizontal_wrapped(|ui| {
                                let (label, kind) = if wrong.is_some()
                                    && !only_a_hint(play, tested.get(&row.system))
                                {
                                    ("Needs attention", Chip::Attention)
                                } else if row.state == CoverageState::Unsupported
                                    && row.system == DRAGON
                                {
                                    ("Tapes only", Chip::Neutral)
                                } else if unread.is_some() && has_emulator(&row.state) {
                                    ("Emulator installed", Chip::Neutral)
                                } else {
                                    row_chip(&row.state, tested.get(&row.system))
                                };
                                status_chip(ui, label, kind);
                                ui.label(
                                    egui::RichText::new(row_line(row, rom_folder.as_deref()))
                                        .size(page_kit::SMALL),
                                );
                            });
                            if let Some(wrong) = wrong.filter(|words| !words.is_empty()) {
                                ui.label(egui::RichText::new(wrong).size(page_kit::SMALL));
                            }
                            if unread.is_none()
                                && let Some(steps) = steps_line(
                                    &row.state,
                                    play.map(|play| {
                                        play.kind == super::environment::PlayStateKind::Ready
                                    }),
                                    tested.get(&row.system),
                                )
                            {
                                ui.label(egui::RichText::new(steps).size(page_kit::SMALL));
                            }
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

    /// The owner, 2027-01-01: never playable solely because an emulator exists.
    #[test]
    fn only_a_confirmed_game_makes_a_system_launch_tested() {
        use super::super::save_continuity_page::Plays;
        use archivefs_core::confirmed_playback::{Confirmation, Setup};
        use archivefs_core::save_continuity::ran_with::Standing;
        let row = |system: &str| SystemCoverage {
            system: system.into(),
            items: 3,
            state: CoverageState::Working {
                via: "PPSSPP".into(),
            },
        };
        let rows = [row("PSP"), row("Xbox"), row("PS2")];
        let plays = |unix: Option<i64>, standing| Plays {
            count: 1,
            confirmed: unix.map(|confirmed_unix| Confirmation {
                setup: Setup {
                    emulator: "PPSSPP".into(),
                    version: Some("1.19".into()),
                    ..Setup::default()
                },
                confirmed_unix,
            }),
            standing,
            ..Plays::default()
        };
        let given = [
            ("PSP", plays(Some(100), Standing::Same)),
            // Newer, but for an emulator that has changed.
            ("PSP", plays(Some(900), Standing::Changed)),
            ("Xbox", plays(Some(100), Standing::Changed)),
            // Played, never confirmed.
            ("PS2", plays(None, Standing::Unknown)),
        ];
        let tested = tested_systems(given.iter().map(|(system, plays)| (*system, plays)));
        let label = |row: &SystemCoverage| row_chip(&row.state, tested.get(&row.system)).0;
        assert_eq!(label(&rows[0]), "Launch-tested");
        assert_eq!(label(&rows[1]), "Tested before a change");
        assert_eq!(label(&rows[2]), "Not confirmed yet");
        let said = summary(&rows, &tested);
        assert!(
            said.starts_with("You have seen a game work on 1 of your 3 game systems."),
            "{said}"
        );
        assert!(said.contains("2 others have an emulator"), "{said}");
        let steps = steps_line(&rows[2].state, Some(false), None).unwrap();
        assert!(steps.contains("Configured: no"), "{steps}");
        assert!(
            steps.contains("Launch-tested: not confirmed yet"),
            "{steps}"
        );
        // No emulator any more: an old word does not make it ready.
        let gone = CoverageState::NoLaunchSupport;
        assert_eq!(
            row_chip(&gone, tested.get("PSP")).0,
            "EmuWiz can't start it yet"
        );
        assert_eq!(steps_line(&gone, None, tested.get("PSP")), None);
    }

    /// The owner's Archimedes, Dragon and Switch: what is missing, and where.
    #[test]
    fn a_system_that_cannot_start_says_what_is_missing_and_where_it_belongs() {
        use super::super::environment::{PlayState, PlayStateKind};
        let needs = SystemCoverage {
            system: "Acorn Archimedes".into(),
            items: 588,
            state: CoverageState::NeedsBios {
                via: "MAME".into(),
                file: "aa310.zip".into(),
            },
        };
        let said = row_line(&needs, Some(std::path::Path::new("/games/mame/roms")));
        assert!(said.contains("Needs BIOS: aa310.zip"), "{said}");
        assert!(said.contains("Put it in /games/mame/roms"), "{said}");
        assert!(row_line(&needs, None).contains("the ROM folder MAME is set to use"));
        let dragon = SystemCoverage {
            system: DRAGON.into(),
            items: 2,
            state: CoverageState::Unsupported,
        };
        assert!(row_line(&dragon, None).contains(".cas tapes in XRoar"));

        let switch = CoverageState::Working {
            via: "Ryujinx".into(),
        };
        let mut environment = EnvironmentSnapshot::default();
        assert_eq!(not_ready("Switch", play_of(&switch, &environment)), None);
        environment.play_states.insert(
            "ryujinx".into(),
            PlayState {
                kind: PlayStateKind::NeedsAttention,
                sentence: "no keys yet".into(),
                starts: None,
            },
        );
        assert_eq!(
            not_ready("Switch", play_of(&switch, &environment)),
            Some("no keys yet")
        );
        // RetroArch plays the C64 too: nothing is marked there.
        let play = environment.play_states.get("ryujinx");
        assert_eq!(not_ready("Commodore 64", play), None);
    }

    /// A setup in which a game worked is not questioned for a file its
    /// settings do not name; an untried one is, and so is a changed one.
    #[test]
    fn a_missing_file_is_only_a_hint_where_a_game_worked() {
        use super::super::environment::{PlayState, PlayStateKind};
        let state = |kind| PlayState {
            kind,
            sentence: "no hard drive named".into(),
            starts: None,
        };
        let tested = |changed| Tested {
            unix: 1,
            emulator: "xemu".into(),
            version: None,
            changed,
        };
        let lacks = state(PlayStateKind::LacksFiles);
        assert!(only_a_hint(Some(&lacks), Some(&tested(false))));
        assert!(!only_a_hint(Some(&lacks), Some(&tested(true))));
        assert!(!only_a_hint(Some(&lacks), None));
        // Play itself refuses here, so the old word does not hide it.
        let refused = state(PlayStateKind::NeedsAttention);
        assert!(!only_a_hint(Some(&refused), Some(&tested(false))));

        let xbox = CoverageState::Working { via: "xemu".into() };
        assert_eq!(row_chip(&xbox, Some(&tested(false))).0, "Launch-tested");
        let steps = steps_line(&xbox, Some(false), Some(&tested(false))).unwrap();
        assert!(!steps.contains("Configured: no"), "{steps}");
        let untried = steps_line(&xbox, Some(false), None).unwrap();
        assert!(untried.contains("Configured: no"), "{untried}");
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
