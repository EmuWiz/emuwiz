//! "Setting up for <game>": the panel at the top of Emulators and Firmware
//! when the player arrived from a game's "Set up emulator" or "Check BIOS /
//! Firmware". It names the game, lists what plays its system (best first,
//! from the shared candidate list), says plainly how to get each missing
//! option, and leads back to the game, where readiness is checked again.
//!
//! Read-only: nothing is installed, downloaded or written from here. Links
//! open the emulator's official page in the browser; the existing Download
//! emulator section keeps its own confirmation.

use archivefs_core::emulator_candidates::{
    RetroArchCores, candidates_for, core_only_in_other_retroarch, cores_of_used_retroarch,
};
use archivefs_core::emulator_download::{EmulatorDistribution, emulator_download_spec};
use archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection;
use archivefs_core::emulator_recommendation::Choice;
use archivefs_core::launch::LAUNCH_COMPATIBILITY;
use eframe::egui;

/// The game the player came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SetupGame {
    pub id: i64,
    pub title: String,
    pub platform: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    BackToGame(i64),
    CheckAgain,
    Dismiss,
    /// Start EmuWiz's own download of this emulator (managed id).
    Download(&'static str),
    /// Open BIOS / Firmware for this game's system.
    OpenFirmware,
}

/// How the player gets one option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum How {
    Ready,
    /// Found on this computer, but the game's own launch check cannot start it
    /// (Amiga: no program it accepts); never called "installed".
    FoundNotStartable,
    /// EmuWiz can download it on this page (Download emulator, below).
    DownloadBelow,
    /// Install it from the official page, then check again.
    Official {
        url: &'static str,
    },
    /// No download EmuWiz knows: install it the usual way for this computer.
    Manual,
    /// The core needs RetroArch, which is not installed.
    RetroArchFirst {
        url: &'static str,
    },
    /// RetroArch is installed; the core comes from its Core Downloader.
    CoreDownloader,
    /// The other installed RetroArch has this core, not the one EmuWiz uses.
    InOtherRetroArch {
        name: &'static str,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub name: String,
    pub how: How,
    /// The managed-download id when EmuWiz can download this emulator itself:
    /// the panel then has a button that starts it (the install still asks the
    /// person its usual questions).
    pub download: Option<&'static str>,
}

/// Emulators the Download emulator section offers today (the bootstrap
/// lanes); others are installed outside EmuWiz.
const DOWNLOAD_HERE: &[&str] = &["pcsx2", "ppsspp"];

/// One row per option for `platform`, best first.
pub(super) fn rows(
    platform: &str,
    lifecycle: &[EmulatorLifecycleProjection],
    retroarch_cores: &RetroArchCores,
) -> Vec<Row> {
    let mut candidates = candidates_for(platform, lifecycle, retroarch_cores);
    if candidates.is_empty() {
        candidates = launchable(platform, lifecycle, retroarch_cores);
    }
    let retroarch_installed = lifecycle
        .iter()
        .any(|p| p.emulator_id.eq_ignore_ascii_case("RetroArch") && !p.installations.is_empty());
    candidates
        .iter()
        .map(|choice| {
            let elsewhere = choice
                .core
                .as_deref()
                .and_then(|core| core_only_in_other_retroarch(lifecycle, retroarch_cores, core));
            row(choice, retroarch_installed, elsewhere)
        })
        .collect()
}

/// What EmuWiz can start for a system that has no written order of preference
/// (Wii U: Cemu), so the panel never says that none is known.
fn launchable(
    platform: &str,
    lifecycle: &[EmulatorLifecycleProjection],
    retroarch_cores: &RetroArchCores,
) -> Vec<Choice> {
    let Some(system) = LAUNCH_COMPATIBILITY
        .iter()
        .find(|system| system.platform_id.eq_ignore_ascii_case(platform))
    else {
        return Vec::new();
    };
    let cores = cores_of_used_retroarch(lifecycle, retroarch_cores);
    let choice = |emulator: &str, core: Option<&str>, installed| Choice {
        emulator: emulator.to_string(),
        core: core.map(str::to_string),
        install_id: None,
        installed,
        needs_update: false,
    };
    let standalone = system.standalone_adapters.iter().map(|adapter| {
        let name = match *adapter {
            "mame_software" => "MAME",
            adapter => crate::emulator_setup_page::adapter_name(adapter),
        };
        let installed = lifecycle.iter().any(|projection| {
            !projection.installations.is_empty()
                && [name, *adapter]
                    .iter()
                    .any(|id| projection.emulator_id.eq_ignore_ascii_case(id))
        });
        choice(name, None, installed)
    });
    let in_retroarch = system
        .retroarch_core_hints
        .iter()
        .map(|core| choice("RetroArch", Some(core), cores.contains(*core)));
    standalone.chain(in_retroarch).collect()
}

fn row(choice: &Choice, retroarch_installed: bool, elsewhere: Option<&'static str>) -> Row {
    let name = match &choice.core {
        Some(core) => format!("RetroArch with the {core} core"),
        None => choice.emulator.clone(),
    };
    let how = if choice.installed {
        How::Ready
    } else if let Some(name) = elsewhere {
        How::InOtherRetroArch { name }
    } else if choice.core.is_some() {
        if retroarch_installed {
            How::CoreDownloader
        } else {
            How::RetroArchFirst {
                url: emulator_download_spec("retroarch")
                    .map_or("https://www.retroarch.com/", |s| s.project_url),
            }
        }
    } else {
        let id = choice.emulator.to_ascii_lowercase();
        match emulator_download_spec(&id) {
            Some(spec)
                if spec.distribution == EmulatorDistribution::GithubAppImage
                    && DOWNLOAD_HERE.contains(&spec.id) =>
            {
                How::DownloadBelow
            }
            Some(spec) => How::Official {
                url: spec.project_url,
            },
            None => How::Manual,
        }
    };
    let download = match (
        &how,
        emulator_download_spec(&choice.emulator.to_ascii_lowercase()),
    ) {
        (How::DownloadBelow, Some(spec)) => Some(spec.id),
        _ => None,
    };
    Row {
        name,
        how,
        download,
    }
}

/// The BIOS file kind this system's emulators need from the player, unless
/// the last BIOS check found it. Reads only that remembered check.
fn bios_still_needed(platform: &str) -> Option<(String, bool)> {
    use archivefs_core::bios_last_check::{LastCheck, last_check};
    // The panel matches the platform without regard to case; the table by id.
    let id = LAUNCH_COMPATIBILITY
        .iter()
        .find(|system| system.platform_id.eq_ignore_ascii_case(platform))?
        .platform_id;
    let kind = archivefs_core::bios_projection::usual_bios_file_kind_for_platform(id)?;
    match last_check(&kind) {
        LastCheck::Found => None,
        LastCheck::NotFound => Some((kind, true)),
        // Never checked is not "missing": the sentence says so.
        LastCheck::NeverChecked => Some((kind, false)),
    }
}

fn how_text(how: &How) -> String {
    let text = match how {
        How::Ready => "Installed. Go back to the game to play.",
        How::FoundNotStartable => {
            "Found on this computer, but EmuWiz can't start it for this game yet. Choose the installation to use on the emulator cards below."
        }
        How::DownloadBelow => {
            "EmuWiz can download it for you. Nothing is installed until you approve it."
        }
        How::Official { .. } => "Install it from its official page, then press Check again.",
        How::Manual => "Install it the usual way for your computer, then press Check again.",
        How::RetroArchFirst { .. } => {
            "Needs RetroArch. Install RetroArch first, then download this core inside RetroArch."
        }
        How::CoreDownloader => {
            "In RetroArch open Main Menu, Online Updater, Core Downloader and download this core, then press Check again."
        }
        How::InOtherRetroArch { name } => {
            return format!(
                "Only {name} has this core, and EmuWiz uses the other RetroArch. Choose {name} for this game in Emulator Setup, or download the core in the RetroArch EmuWiz uses."
            );
        }
    };
    text.to_string()
}

/// The Emulators page panel. `rows` empty means EmuWiz knows no emulator
/// for the system.
pub(super) fn emulator_panel(ui: &mut egui::Ui, game: &SetupGame, rows: &[Row]) -> Option<Action> {
    let mut action = None;
    let answer = launch_check_answer(ui.ctx(), &game.platform);
    let rows: Vec<Row> = rows
        .iter()
        .map(|row| Row {
            download: row.download,
            name: row.name.clone(),
            how: if row.how == How::Ready && answer == Some(false) {
                How::FoundNotStartable
            } else {
                row.how.clone()
            },
        })
        .collect();
    let rows = rows.as_slice();
    reveal_once(ui, game.id, "emulators");
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.heading(format!("Setting up for {}", game.title));
        if rows.is_empty() {
            ui.label(format!(
                "EmuWiz does not know an emulator for {} yet, so it cannot suggest one.",
                game.platform
            ));
        } else if answer.is_none() {
            ui.label("Checking what EmuWiz can start for this game…");
        } else if let Some(ready) = rows.iter().find(|row| row.how == How::Ready) {
            ui.label(format!(
                "{} games can play with {}, which is installed.",
                game.platform, ready.name
            ));
        } else {
            ui.label(format!(
                "Nothing that plays {} games is installed yet. Best first:",
                game.platform
            ));
        }
        // Before the download button: a BIOS the person must bring, said only
        // when the last BIOS check did not find one (same source as the game
        // cards: `usual_bios_file_kind_for_platform` and `last_check`).
        if rows.iter().all(|row| row.how != How::Ready)
            && let Some((kind, checked)) = bios_still_needed(&game.platform)
        {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{} games also need a BIOS file from your own console ({kind}). EmuWiz can't supply it. {}",
                    game.platform,
                    if checked {
                        "It was not in your BIOS folder at the last check."
                    } else {
                        "EmuWiz hasn't checked yet whether you have it."
                    }
                ));
                if ui.button("BIOS / Firmware").clicked() {
                    action = Some(Action::OpenFirmware);
                }
            });
        }
        for row in rows {
            ui.horizontal_wrapped(|ui| {
                ui.strong(&row.name);
                ui.label(how_text(&row.how));
                match row.how {
                    How::Official { url } | How::RetroArchFirst { url } => {
                        ui.hyperlink_to("Official page", url);
                    }
                    _ => {}
                }
                if let Some(id) = row.download
                    && ui.button(format!("Download {}", row.name)).clicked()
                {
                    action = Some(Action::Download(id));
                }
            });
        }
        ui.horizontal(|ui| {
            if ui.button("Back to game").clicked() {
                forget_launch_check(ui.ctx());
                action = Some(Action::BackToGame(game.id));
            }
            if ui.button("Check again").clicked() {
                forget_launch_check(ui.ctx());
                action = Some(Action::CheckAgain);
            }
            if ui.small_button("Hide").clicked() {
                action = Some(Action::Dismiss);
            }
        });
    });
    action
}

/// The Firmware page panel: which game, and the way back.
pub(super) fn firmware_panel(ui: &mut egui::Ui, game: &SetupGame) -> Option<Action> {
    let mut action = None;
    reveal_once(ui, game.id, "firmware");
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.heading(format!("Firmware for {}", game.title));
        match firmware_key(&game.platform) {
            Some(_) => ui.label(format!(
                "Showing {} firmware. When it is in place, go back to the game: EmuWiz checks again before it starts.",
                game.platform
            )),
            None => ui.label(format!(
                "EmuWiz has no firmware list for {}; choose the platform below if it needs one.",
                game.platform
            )),
        };
        ui.horizontal(|ui| {
            if ui.button("Back to game").clicked() {
                action = Some(Action::BackToGame(game.id));
            }
            if ui.small_button("Hide").clicked() {
                action = Some(Action::Dismiss);
            }
        });
    });
    action
}

/// Scrolls the page to this panel the first time it is shown for a game,
/// so the player sees it even when the page was left scrolled down. A card
/// focus later in the same frame (the native emulator cards) still wins.
fn launch_check_key() -> egui::Id {
    egui::Id::new("setup-for-game-launch-check")
}

fn forget_launch_check(context: &egui::Context) {
    context.data_mut(|data| {
        data.remove::<bool>(launch_check_key());
        data.remove::<bool>(launch_check_key().with("busy"));
    });
}

/// What the game's own launch check finds: `Some(true)` when a program it
/// accepts exists (or the system has no such check here), `Some(false)` when
/// it finds none, `None` while it is being looked at (on a worker). The panel
/// never says "installed" from its own search when this says missing.
fn launch_check_answer(context: &egui::Context, platform: &str) -> Option<bool> {
    if archivefs_core::amiga_game_readiness::machine_for_platform(platform).is_none() {
        return Some(true);
    }
    let key = launch_check_key();
    if let Some(found) = context.data(|data| data.get_temp::<bool>(key)) {
        return Some(found);
    }
    let started = context.data_mut(|data| {
        let busy = data.get_temp::<bool>(key.with("busy")).unwrap_or(false);
        data.insert_temp(key.with("busy"), true);
        !busy
    });
    if started {
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let found =
                archivefs_core::patch_manager::AmigaProfileDiscoveryRoots::from_environment()
                    .is_some_and(|roots| {
                        archivefs_core::patch_manager::discover_amiga_profiles(&roots)
                            .profiles
                            .iter()
                            .any(|profile| !profile.executable_candidates.is_empty())
                    });
            context.data_mut(|data| {
                data.insert_temp(key, found);
                data.remove::<bool>(key.with("busy"));
            });
            context.request_repaint();
        });
    }
    None
}

fn reveal_once(ui: &mut egui::Ui, game: i64, page: &'static str) {
    let id = egui::Id::new(("setup-for-game-revealed", page));
    let shown: Option<i64> = ui.ctx().data(|data| data.get_temp(id));
    if shown != Some(game) {
        ui.ctx().data_mut(|data| data.insert_temp(id, game));
        ui.scroll_to_cursor(Some(egui::Align::TOP));
    }
}

/// The Firmware page's platform key for a library platform name.
pub(super) fn firmware_key(platform: &str) -> Option<&'static str> {
    const KEYS: &[(&str, &str)] = &[
        ("PSX", "ps1"),
        ("PS1", "ps1"),
        ("PlayStation", "ps1"),
        ("PS2", "ps2"),
        ("PS3", "ps3"),
        ("PSP", "psp"),
        ("GameCube", "gamecube"),
        ("Nintendo 3DS", "3ds"),
        ("3DS", "3ds"),
        ("Switch", "switch"),
        ("Saturn", "saturn"),
        ("Dreamcast", "dreamcast"),
        ("Xbox", "xbox"),
        ("Amiga", "amiga"),
        ("AmigaCD32", "amiga"),
        ("AtariST", "atari-st"),
        ("Atari ST", "atari-st"),
    ];
    let key = KEYS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(platform))
        .map(|(_, key)| *key)?;
    archivefs_core::retrobios_viewer::FIRMWARE_PLATFORMS
        .iter()
        .find(|p| p.key == key)
        .map(|p| p.key)
}

#[cfg(test)]
#[path = "setup_for_game_tests.rs"]
mod tests;
