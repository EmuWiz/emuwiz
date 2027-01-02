//! Emulators: one tile per emulator with its version, status and game
//! systems, and one clear action. This is the view model only; it reads the
//! existing lifecycle projections and decides nothing about launching,
//! installing or updating (those stay with the existing pages and core).

use archivefs_core::emulator_lifecycle::{EmulatorLifecycleProjection, LifecycleState};
use archivefs_core::launch::platform_map::platforms_for_standalone_adapter;
use eframe::egui;

use super::App;
use super::routes::{FeatureFamily, Route, Section, family_children};
use crate::ui::components::collapsible_section;
use crate::ui::page_kit::{self, Chip, status_chip};

/// What a person needs to know at a glance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum TileStatus {
    Ready,
    UpdateAvailable,
    ChooseInstall,
    NeedsSetup,
    NotInstalled,
}

impl TileStatus {
    pub(super) fn label(self) -> &'static str {
        match self {
            // Nothing is wrong with it, which is not yet a game that plays:
            // that is said per system, once the person confirmed one.
            Self::Ready => "Installed",
            Self::UpdateAvailable => "Update available",
            Self::ChooseInstall => "Several installs found",
            Self::NeedsSetup => "Needs setup",
            Self::NotInstalled => "Not installed",
        }
    }

    pub(super) fn is_installed(self) -> bool {
        self != Self::NotInstalled
    }
}

/// The one button a tile leads with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TileAction {
    SetUp,
    Check,
}

impl TileAction {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::SetUp => "Set up",
            Self::Check => "Open",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EmulatorTile {
    pub id: String,
    pub name: String,
    pub version: Option<String>,
    pub status: TileStatus,
    /// Game systems EmuWiz plays with this emulator (empty when it plays
    /// through a shared adapter such as RetroArch cores).
    pub systems: Vec<String>,
    pub installs: usize,
    /// Which install is used, in plain words (shown when several exist).
    pub active: Option<String>,
    pub primary: TileAction,
    /// Picture styles (APOLLO) exist for this emulator.
    pub has_presets: bool,
    /// How the install in use was put on this computer, in plain words.
    pub method: Option<&'static str>,
}

/// Where a tile's button leads: that emulator's own page,
/// which keeps every per-emulator control and safeguard.
const DETAIL: Route = Route::Section(Section::Emulators);

fn chip(status: TileStatus) -> Chip {
    match status {
        TileStatus::Ready | TileStatus::UpdateAvailable | TileStatus::ChooseInstall => {
            Chip::Neutral
        }
        TileStatus::NeedsSetup => Chip::Attention,
        TileStatus::NotInstalled => Chip::Neutral,
    }
}

/// "Dolphin, GameCube, Wii" style summary; long lists are cut with a count.
pub(super) fn systems_text(systems: &[String]) -> Option<String> {
    if systems.is_empty() {
        return None;
    }
    let shown: Vec<&str> = systems.iter().take(4).map(String::as_str).collect();
    let more = systems.len().saturating_sub(shown.len());
    Some(if more > 0 {
        format!("{} +{more} more", shown.join(", "))
    } else {
        shown.join(", ")
    })
}

const SCROLL_TARGET: &str = "emulator_centre_scroll_target";

/// "FS-UAE needs attention", "FS-UAE and Hatari need attention", and so on.
pub(super) fn attention_sentence(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => format!("{one} needs attention"),
        [a, b] => format!("{a} and {b} need attention"),
        [first @ .., last] if first.len() <= 3 => {
            format!("{} and {last} need attention", first.join(", "))
        }
        [a, b, c, rest @ ..] => {
            format!("{a}, {b}, {c} and {} more need attention", rest.len())
        }
    }
}

fn show_tile(ui: &mut egui::Ui, tile: &EmulatorTile) -> Option<Route> {
    let mut route = None;
    let target = egui::Id::new(SCROLL_TARGET);
    if ui.data(|d| d.get_temp::<String>(target)).as_deref() == Some(tile.id.as_str()) {
        ui.data_mut(|d| d.remove_temp::<String>(target));
        ui.scroll_to_cursor(Some(egui::Align::TOP));
    }
    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(&tile.name).size(page_kit::H3).strong());
        status_chip(ui, tile.status.label(), chip(tile.status));
    });
    if let Some(version) = &tile.version {
        ui.label(egui::RichText::new(format!("Version {version}")).size(page_kit::SMALL));
    }
    let plays = match systems_text(&tile.systems) {
        Some(text) => format!("Plays: {text}"),
        None => "Plays games through its own settings".to_string(),
    };
    ui.label(egui::RichText::new(plays).size(page_kit::BODY));
    if tile.installs > 1 {
        let note = match &tile.active {
            Some(active) => format!("{} installations found. {active}.", tile.installs),
            None => format!(
                "{} installations found. Open Set up to choose the one EmuWiz uses.",
                tile.installs
            ),
        };
        ui.label(egui::RichText::new(note).size(page_kit::SMALL));
    }
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        if page_kit::primary_button(ui, tile.primary.label())
            .on_hover_text(
                "Its copies, settings, BIOS files and updates. Nothing changes until you confirm.",
            )
            .clicked()
        {
            super::setup_target::request(ui.ctx(), &tile.id);
            route = Some(DETAIL);
        }
        if tile.has_presets
            && page_kit::secondary_button(ui, "Presets")
                .on_hover_text("Picture styles and graphics options for this emulator.")
                .clicked()
        {
            route = Some(Route::Tool(super::routes::ToolPage::Graphics));
        }
    });
    route
}

/// The top of one emulator's own page: the way back to all of them, its name
/// and its one status, the same words its tile has.
pub(super) fn one_emulator_header(
    ui: &mut egui::Ui,
    emulator: &str,
    environment: Option<&super::environment::EnvironmentSnapshot>,
) -> Option<Route> {
    let tile = environment.and_then(|environment| {
        tiles(&environment.lifecycle, &environment.play_states)
            .into_iter()
            .find(|tile| super::setup_target::about(emulator, &tile.id))
    });
    super::setup_target::note_found(
        ui,
        tile.as_ref().is_some_and(|tile| tile.status.is_installed()),
    );
    let back = page_kit::secondary_button(ui, "All emulators").clicked();
    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        let name = tile
            .as_ref()
            .map_or_else(|| display_name(emulator), |tile| tile.name.clone());
        ui.label(egui::RichText::new(name).size(page_kit::H2).strong());
        if let Some(tile) = &tile {
            status_chip(ui, tile.status.label(), chip(tile.status));
        }
    });
    let systems = tile
        .as_ref()
        .map_or_else(|| systems_for(emulator), |tile| tile.systems.clone());
    if let Some(text) = systems_text(&systems) {
        ui.label(egui::RichText::new(format!("Plays: {text}")).size(page_kit::BODY));
    }
    if let Some(version) = tile.as_ref().and_then(|tile| tile.version.as_deref()) {
        ui.label(egui::RichText::new(format!("Version {version}")).size(page_kit::SMALL));
    }
    ui.add_space(page_kit::GAP);
    back.then_some(Route::Section(Section::EmulatorsFamily))
}

impl App {
    /// The Emulators destination: every emulator as a tile with its status,
    /// version and game systems, and one clear action each. The full
    /// per-emulator setup stays on the existing emulator page.
    pub(super) fn emulator_centre(&mut self, ui: &mut egui::Ui) {
        // The page that holds the installed versions is open: the engine's
        // clean-up of an interrupted install runs now (not minutes later), and
        // what it did is said here, at the very top, until it is closed.
        let context = ui.ctx().clone();
        let workflows = self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                context.clone(),
            ))
        });
        workflows.app.emulator_download_page.poll(&context);
        super::native_workflows::lifecycle_beside_recovery_notice(ui, &mut workflows.app);
        let all = match &self.environment {
            Some(environment) => tiles(&environment.lifecycle, &environment.play_states),
            None => Vec::new(),
        };
        let (installed, mut rest): (Vec<&EmulatorTile>, Vec<&EmulatorTile>) =
            all.iter().partition(|t| t.status.is_installed());
        // Emulators EmuWiz downloaded have no tile of their own yet: they are
        // named in the first line, and never called "not installed".
        let downloaded: Vec<String> = super::emulator_coverage_panel::fetched_copies()
            .unwrap_or_default()
            .into_iter()
            .map(|copy| copy.emulator)
            .filter(|name| !installed.iter().any(|t| t.id.eq_ignore_ascii_case(name)))
            .collect();
        rest.retain(|t| {
            !downloaded
                .iter()
                .any(|name| t.id.eq_ignore_ascii_case(name))
        });
        let attention = installed
            .iter()
            .filter(|t| !matches!(t.status, TileStatus::Ready | TileStatus::ChooseInstall))
            .count();
        let needing: Vec<&EmulatorTile> = installed
            .iter()
            .copied()
            .filter(|t| !matches!(t.status, TileStatus::Ready | TileStatus::ChooseInstall))
            .collect();
        let names: Vec<&str> = needing.iter().map(|t| t.name.as_str()).collect();
        let subtitle = if self.environment.is_none() {
            "Checking which emulators are installed…".to_string()
        } else if attention == 0 {
            ready_line(installed.len(), &downloaded)
        } else {
            let mut line = format!(
                "{} installed; {}.",
                installed.len(),
                attention_sentence(&names)
            );
            if !downloaded.is_empty() {
                line.push(' ');
                line.push_str(&downloaded_line(&downloaded));
            }
            line
        };
        ui.label(egui::RichText::new(subtitle).size(page_kit::BODY));
        if attention > 0 && self.environment.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Go to:").size(page_kit::SMALL));
                for tile in &needing {
                    if ui.link(&tile.name).clicked() {
                        ui.data_mut(|d| {
                            d.insert_temp(egui::Id::new(SCROLL_TARGET), tile.id.clone());
                        });
                        ui.ctx().request_repaint();
                    }
                }
            });
        }
        ui.add_space(page_kit::GAP);
        if self
            .library
            .games
            .iter()
            .any(|game| game.platform == "Xbox")
            && let Some(workflows) = self.native_workflows.as_mut()
        {
            workflows.app.emulator_readiness.show_xemu_drive(ui);
            ui.add_space(page_kit::GAP);
        }
        // A downloaded emulator that was never opened has no tile yet.
        let mut go = self.fetched_first_start_section(ui);
        page_kit::card_grid(
            ui,
            "emulator_centre_installed",
            380.0,
            installed.len(),
            |ui, i| {
                if let Some(route) = show_tile(ui, installed[i]) {
                    go = Some(route);
                }
            },
        );
        if installed.iter().any(|t| t.name == display_name("mame")) {
            ui.add_space(page_kit::GAP);
            crate::mame_folders::show(ui);
        }
        if !installed.is_empty() {
            ui.add_space(page_kit::GAP);
            collapsible_section(
                ui,
                "emulator_centre_versions",
                "Installed emulators and versions",
                false,
                |ui| {
                    egui::Grid::new("emulator_centre_versions_grid")
                        .num_columns(4)
                        .striped(true)
                        .show(ui, |ui| {
                            for head in ["Emulator", "Version", "Installed as", ""] {
                                ui.label(egui::RichText::new(head).strong().size(page_kit::SMALL));
                            }
                            ui.end_row();
                            for row in version_rows(&all) {
                                for cell in row {
                                    ui.label(egui::RichText::new(cell).size(page_kit::SMALL));
                                }
                                ui.end_row();
                            }
                        });
                },
            );
        }
        if !rest.is_empty() {
            collapsible_section(
                ui,
                "emulator_centre_not_installed",
                &format!("Not installed ({})", rest.len()),
                false,
                |ui| {
                    page_kit::card_grid(ui, "emulator_centre_rest", 380.0, rest.len(), |ui, i| {
                        if let Some(route) = show_tile(ui, rest[i]) {
                            go = Some(route);
                        }
                    });
                },
            );
        }
        if !self.tools.save_continuity.is_inert() {
            // Read on a worker: which games the person confirmed as working.
            self.tools.save_continuity.poll(ui.ctx());
        }
        if let Some(route) = self.emulator_coverage_section(ui) {
            go = Some(route);
        }
        if let Some(summary) = self.bulk_setup.take_finished() {
            let job =
                self.activity
                    .queue("Emulator setup", Route::Section(Section::Emulators), false);
            self.activity.not_library_work(job);
            self.activity.start(job);
            self.activity.finish(job, summary, None);
            let context = ui.ctx().clone();
            super::emulator_coverage_panel::refresh_fetched_copies();
            self.refresh_environment(&context);
        }
        if self.environment.is_some() {
            let known: Vec<String> = all.iter().map(|t| t.id.clone()).collect();
            let flatpaks: Vec<String> = self
                .environment
                .iter()
                .flat_map(|environment| environment.lifecycle.iter())
                .flat_map(|projection| projection.installations.iter())
                .filter_map(|installation| match &installation.exact_binding {
                    archivefs_core::emulator_lifecycle::ExactBinding::FlatpakApp { app_id } => {
                        Some(app_id.clone())
                    }
                    _ => None,
                })
                .collect();
            ui.add_space(page_kit::GAP);
            super::custom_emulators::show(ui, &known, &flatpaks);
        }
        // Every shortcut the old overview offered stays reachable.
        ui.add_space(page_kit::GAP);
        collapsible_section(
            ui,
            "emulator_centre_more",
            "More emulator tools",
            false,
            |ui| {
                for action in family_children(FeatureFamily::Emulators) {
                    ui.horizontal_wrapped(|ui| {
                        if page_kit::secondary_button(ui, action.label).clicked() {
                            go = Some(action.route.clone());
                        }
                        ui.label(egui::RichText::new(action.description).size(page_kit::SMALL));
                    });
                }
            },
        );
        if let Some(route) = go {
            self.go(route);
        }
    }
}

/// Emulators with picture styles on main today: each has a per-game panel in
/// Browse & Play. Add an id here only when its panel exists.
pub(super) const PRESET_EMULATORS: &[&str] = &["retroarch", "fs-uae", "mame", "pcsx2"];

/// A person-facing name; unknown ids are shown capitalised, never raw.
/// The game systems an emulator plays: the launch table where it names the
/// emulator, else the well-known systems of the dedicated emulators.
pub(super) fn systems_for(id: &str) -> Vec<String> {
    let id = id.to_lowercase();
    let from_table: Vec<String> = platforms_for_standalone_adapter(&id)
        .into_iter()
        .map(|system| archivefs_core::platform::display_name_for(system).to_string())
        .collect();
    if !from_table.is_empty() {
        return from_table;
    }
    let known: &[&str] = match id.as_str() {
        "pcsx2" => &["PlayStation 2"],
        "rpcs3" => &["PlayStation 3"],
        "ppsspp" => &["PSP"],
        "duckstation" => &["PlayStation"],
        "dolphin" => &["GameCube", "Wii"],
        "fs-uae" => &["Amiga"],
        "flycast" => &["Dreamcast"],
        "hatari" => &["Atari ST"],
        "mame" | "fbneo" => &["Arcade"],
        "retroarch" => &["Many classic systems"],
        "dosbox" => &["DOS"],
        "eden" => &["Switch"],
        "retrodeck" => &["Many classic systems"],
        _ => &[],
    };
    known.iter().map(|s| s.to_string()).collect()
}

pub(super) fn display_name(id: &str) -> String {
    match id.to_lowercase().as_str() {
        "pcsx2" => "PCSX2".into(),
        "retroarch" => "RetroArch".into(),
        "fs-uae" => "FS-UAE".into(),
        "duckstation" => "DuckStation".into(),
        "ppsspp" => "PPSSPP".into(),
        "rpcs3" => "RPCS3".into(),
        "mame" => "MAME".into(),
        "dolphin" => "Dolphin".into(),
        "xemu" => "xemu".into(),
        "mgba" => "mGBA".into(),
        "rmg" => "RMG".into(),
        "openmsx" => "openMSX".into(),
        "vita3k" => "Vita3K".into(),
        "scummvm" => "ScummVM".into(),
        "dosbox" => "DOSBox".into(),
        "vice" => "VICE".into(),
        "shadps4" => "shadPS4".into(),
        "beebjit" => "beebjit".into(),
        "retrodeck" => "RetroDECK".into(),
        _ => {
            let mut chars = id.chars();
            chars.next().map_or_else(String::new, |first| {
                first.to_uppercase().chain(chars).collect()
            })
        }
    }
}

pub(super) fn tile_status(
    state: LifecycleState,
    installs: usize,
    has_selection: bool,
    stale_selected: bool,
) -> TileStatus {
    if installs == 0 {
        return TileStatus::NotInstalled;
    }
    if stale_selected {
        return TileStatus::NeedsSetup;
    }
    if installs > 1 && !has_selection {
        return TileStatus::ChooseInstall;
    }
    match state {
        LifecycleState::Broken | LifecycleState::InstalledUnsupportedVersion => {
            TileStatus::NeedsSetup
        }
        LifecycleState::InstalledUpdateAvailable => TileStatus::UpdateAvailable,
        _ => TileStatus::Ready,
    }
}

fn install_kind_label(kind: archivefs_core::emulator_inventory::InstallationType) -> &'static str {
    use archivefs_core::emulator_inventory::InstallationType as T;
    match kind {
        T::Flatpak => "Flatpak install",
        T::AppImage | T::Portable => "AppImage",
        T::SystemPackage => "system package",
        T::Managed => "EmuWiz-managed install",
        T::Manual | T::Unknown => "program found on this computer",
    }
}

/// One line per installed emulator for the compact versions list:
/// name, version (or why there is none), how it was installed and whether
/// an update is waiting. Sorted by name; read from the tiles, no new data.
pub(super) fn version_rows(tiles: &[EmulatorTile]) -> Vec<[String; 4]> {
    let mut rows: Vec<[String; 4]> = tiles
        .iter()
        .filter(|t| t.status.is_installed())
        .map(|t| {
            [
                t.name.clone(),
                t.version
                    .clone()
                    .unwrap_or_else(|| "not reported by the program".to_string()),
                t.method.unwrap_or("found on this computer").to_string(),
                if t.status == TileStatus::UpdateAvailable {
                    "Update available".to_string()
                } else {
                    String::new()
                },
            ]
        })
        .collect();
    rows.sort_by_key(|r| r[0].to_lowercase());
    rows
}

/// How many separate installs an emulator has. VICE is one program family
/// shipped as several binaries (x64sc, x128, xvic, x64), so its binaries from
/// one kind of install are one install, not several.
fn install_count(
    id: &str,
    installations: &[archivefs_core::emulator_lifecycle::EmulatorLifecycleInstallation],
) -> usize {
    if id.eq_ignore_ascii_case("vice") {
        let mut kinds: Vec<_> = installations.iter().map(|i| i.installation_type).collect();
        kinds.dedup();
        let mut distinct = Vec::new();
        for kind in kinds {
            if !distinct.contains(&kind) {
                distinct.push(kind);
            }
        }
        return distinct.len();
    }
    installations.len()
}

/// The one state word for an emulator, used by its card in the Emulators list
/// and by its card on the setup page so the two can never disagree.
///
/// `play` is what Play itself would do (worked out on the worker); where it
/// knows the emulator it decides, otherwise the lifecycle's own answer stands.
pub(super) fn projection_status(
    p: &EmulatorLifecycleProjection,
    play: Option<&super::environment::PlayState>,
) -> TileStatus {
    let installs = install_count(&p.emulator_id, &p.installations);
    let mut status = tile_status(p.state, installs, p.selected.is_some(), p.stale_selected);
    // Found, but not yet confirmed by the user: never "Ready".
    if status == TileStatus::Ready
        && !p.installations.is_empty()
        && p.installations.iter().all(|i| {
            matches!(
                i.launch_support,
                archivefs_core::launch::installation_support::LaunchSupport::AwaitingConfirmation { .. }
            )
        })
    {
        status = TileStatus::NeedsSetup;
    }
    use super::environment::PlayStateKind as K;
    let answer = match (play.map(|play| play.kind), installs) {
        (_, 0) | (None, _) => status,
        // Ready keeps an update notice, but never hides a problem.
        (Some(K::Ready | K::LacksFiles), _) => match status {
            TileStatus::UpdateAvailable => status,
            _ => TileStatus::Ready,
        },
        (Some(K::ChooseOne), _) => TileStatus::ChooseInstall,
        (Some(K::NeedsAttention), _) => TileStatus::NeedsSetup,
        (Some(K::NotInstalled), _) => TileStatus::NotInstalled,
    };
    // A card never says "Not installed" when something was found: a copy that
    // Play cannot start is "needs setup", with Play's reason beside it.
    if answer == TileStatus::NotInstalled && !p.installations.is_empty() {
        TileStatus::NeedsSetup
    } else {
        answer
    }
}

/// Which copy Play uses, when there are several. "Using the AppImage" said
/// nothing when both are AppImages.
///
/// `separate`: the choice in force is a version EmuWiz installed beside. Its
/// program is an AppImage like any other, so the binding alone cannot say so.
fn using_text(
    binding: &archivefs_core::emulator_lifecycle::ExactBinding,
    separate: bool,
) -> String {
    match binding {
        archivefs_core::emulator_lifecycle::ExactBinding::ManagedInstall { .. } => {
            "Using the version EmuWiz installed".to_owned()
        }
        _ if separate => "Using the version EmuWiz installed".to_owned(),
        _ => "Using your own copy".to_owned(),
    }
}

/// Where the page says which systems are proven to play.
const SEE_TESTED: &str =
    "\"What your emulators cover\" below shows which game systems you have seen working.";

/// The first line when nothing needs attention. With only downloaded emulators
/// it does not say "0 installed": the count below would contradict it.
fn ready_line(installed: usize, downloaded: &[String]) -> String {
    match (installed, downloaded.is_empty()) {
        (_, true) => format!("{installed} installed. {SEE_TESTED}"),
        (0, false) => downloaded_line(downloaded),
        (_, false) => format!(
            "{installed} installed. {} {SEE_TESTED}",
            downloaded_line(downloaded)
        ),
    }
}

/// Whether each of them can play is said by its own step and by the count.
fn downloaded_line(downloaded: &[String]) -> String {
    format!("Downloaded by EmuWiz: {}.", downloaded.join(", "))
}

/// Tiles for every emulator, installed ones first, then by name.
pub(super) fn tiles(
    projections: &[EmulatorLifecycleProjection],
    play_states: &std::collections::BTreeMap<String, super::environment::PlayState>,
) -> Vec<EmulatorTile> {
    let mut out: Vec<EmulatorTile> = projections
        .iter()
        .map(|p| {
            let installs = install_count(&p.emulator_id, &p.installations);
            let status = projection_status(p, play_states.get(&p.emulator_id.to_lowercase()));
            let chosen = p
                .installations
                .iter()
                .find(|i| i.selected)
                .or_else(|| p.installations.first());
            EmulatorTile {
                id: p.emulator_id.clone(),
                name: display_name(&p.emulator_id),
                // With several copies, only the chosen one's own version is
                // shown; another copy's version never stands in for it.
                version: chosen
                    .filter(|i| i.selected || installs <= 1)
                    .and_then(|i| i.version.version.clone()),
                status,
                systems: systems_for(&p.emulator_id),
                installs,
                active: chosen.filter(|i| i.selected && installs > 1).map(|i| {
                    // Laid over every other choice, so it is the one in force.
                    let separate =
                        archivefs_core::emulator_install_choice::separate_choice(&p.emulator_id)
                            .is_some();
                    using_text(&i.exact_binding, separate)
                }),
                primary: if matches!(status, TileStatus::Ready | TileStatus::UpdateAvailable) {
                    TileAction::Check
                } else {
                    TileAction::SetUp
                },
                method: chosen.map(|i| install_kind_label(i.installation_type)),
                has_presets: status.is_installed()
                    && PRESET_EMULATORS.contains(&p.emulator_id.to_lowercase().as_str()),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        (!a.status.is_installed(), a.name.to_lowercase())
            .cmp(&(!b.status.is_installed(), b.name.to_lowercase()))
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_line_never_says_none_when_emuwiz_downloaded_one() {
        let one = ["PPSSPP".to_owned()];
        assert_eq!(ready_line(0, &one), "Downloaded by EmuWiz: PPSSPP.");
        assert_eq!(ready_line(0, &[]), format!("0 installed. {SEE_TESTED}"));
        assert_eq!(
            ready_line(2, &one),
            format!("2 installed. Downloaded by EmuWiz: PPSSPP. {SEE_TESTED}")
        );
    }

    fn s(state: LifecycleState, n: usize, sel: bool, stale: bool) -> TileStatus {
        tile_status(state, n, sel, stale)
    }

    #[test]
    fn status_follows_the_existing_lifecycle_rules() {
        use LifecycleState::*;
        assert_eq!(s(Missing, 0, false, false), TileStatus::NotInstalled);
        assert_eq!(s(InstalledCurrent, 1, true, false), TileStatus::Ready);
        assert_eq!(
            s(InstalledUpdateAvailable, 1, true, false),
            TileStatus::UpdateAvailable
        );
        assert_eq!(
            s(InstalledCurrent, 2, false, false),
            TileStatus::ChooseInstall
        );
        assert_eq!(s(InstalledCurrent, 2, true, false), TileStatus::Ready);
        assert_eq!(s(InstalledCurrent, 1, true, true), TileStatus::NeedsSetup);
        assert_eq!(s(Broken, 1, true, false), TileStatus::NeedsSetup);
    }

    #[test]
    fn the_real_capitalised_ids_still_get_names_systems_and_presets() {
        assert_eq!(display_name("PCSX2"), "PCSX2");
        assert_eq!(display_name("RetroArch"), "RetroArch");
        assert!(!systems_for("PCSX2").is_empty());
        assert!(systems_for("Unknown Thing").is_empty());
        assert!(PRESET_EMULATORS.contains(&"RetroArch".to_lowercase().as_str()));
    }

    #[test]
    fn long_system_lists_are_cut_with_a_count() {
        let many: Vec<String> = (1..=6).map(|n| format!("S{n}")).collect();
        assert_eq!(systems_text(&many).unwrap(), "S1, S2, S3, S4 +2 more");
        assert_eq!(systems_text(&many[..2]).unwrap(), "S1, S2");
        assert!(systems_text(&[]).is_none());
    }

    #[test]
    fn the_versions_list_shows_only_installed_emulators_sorted_with_plain_words() {
        let tile = |name: &str, status, version: Option<&str>| EmulatorTile {
            id: name.to_lowercase(),
            name: name.to_string(),
            version: version.map(str::to_string),
            status,
            systems: Vec::new(),
            installs: 1,
            active: None,
            primary: TileAction::Check,
            method: Some("Flatpak install"),
            has_presets: false,
        };
        let tiles = vec![
            tile("xemu", TileStatus::UpdateAvailable, Some("0.8.136")),
            tile("Dolphin", TileStatus::Ready, None),
            tile("Cemu", TileStatus::NotInstalled, None),
        ];
        let rows = version_rows(&tiles);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0], "Dolphin");
        assert_eq!(rows[0][1], "not reported by the program");
        assert_eq!(rows[1][3], "Update available");
    }

    #[test]
    fn newly_listed_emulators_have_names_and_systems() {
        assert_eq!(display_name("ScummVM"), "ScummVM");
        assert_eq!(display_name("DOSBox"), "DOSBox");
        assert_eq!(display_name("mGBA"), "mGBA");
        assert_eq!(systems_for("DOSBox"), vec!["DOS".to_string()]);
        assert!(!systems_for("Azahar").is_empty());
        assert!(!systems_for("VICE").is_empty());
    }

    #[test]
    fn the_attention_line_names_which_emulators_need_it() {
        assert_eq!(attention_sentence(&[]), "");
        assert_eq!(attention_sentence(&["FS-UAE"]), "FS-UAE needs attention");
        assert_eq!(
            attention_sentence(&["FS-UAE", "Hatari"]),
            "FS-UAE and Hatari need attention"
        );
        assert_eq!(
            attention_sentence(&["A", "B", "C"]),
            "A, B and C need attention"
        );
        assert_eq!(
            attention_sentence(&["A", "B", "C", "D", "E"]),
            "A, B, C and 2 more need attention"
        );
        assert_eq!(TileStatus::ChooseInstall.label(), "Several installs found");
        // The owner, 2027-01-01: never playable solely because it is there.
        assert_eq!(TileStatus::Ready.label(), "Installed");
        assert!(chip(TileStatus::Ready) == Chip::Neutral);
    }

    #[test]
    fn names_are_for_people() {
        assert_eq!(display_name("pcsx2"), "PCSX2");
        assert_eq!(display_name("fs-uae"), "FS-UAE");
        assert_eq!(display_name("flycast"), "Flycast");
    }

    /// Seen in the window: the chosen second version is an AppImage, and its
    /// card said "Using your own copy".
    #[test]
    fn a_chosen_second_version_is_never_called_your_own_copy() {
        use archivefs_core::emulator_lifecycle::ExactBinding;
        let binding = ExactBinding::PortableExecutable {
            path: "/games/emulators/second.AppImage".into(),
        };
        assert_eq!(
            super::using_text(&binding, true),
            "Using the version EmuWiz installed"
        );
        assert_eq!(super::using_text(&binding, false), "Using your own copy");
    }

    #[test]
    fn installed_emulators_lead_and_only_installed_restylable_ones_offer_presets() {
        use archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection;
        let mk = |id: &str, state| EmulatorLifecycleProjection {
            schema_version: 1,
            emulator_id: id.into(),
            state,
            selected: None,
            stale_selected: false,
            installations: Vec::new(),
        };
        let all = tiles(
            &[
                mk("zzz", LifecycleState::Missing),
                mk("pcsx2", LifecycleState::Missing),
            ],
            &Default::default(),
        );
        assert!(
            all.iter()
                .all(|t| !t.has_presets && t.primary == TileAction::SetUp)
        );
        assert_eq!(all[0].name, "PCSX2");
    }
}
