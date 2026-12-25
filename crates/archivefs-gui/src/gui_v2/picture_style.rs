//! APOLLO picture styles in Browse & Play: pick a friendly style, see what
//! it changes, apply it to one game or every game of the system, restore
//! the emulator's own settings, and undo.
//!
//! The panel follows the emulator Play really uses for the game: RetroArch
//! (any core) or FS-UAE. Only styles that installation supports are offered
//! (core [`archivefs_core::apollo`] decides). Choices are EmuWiz's own small
//! settings file; the emulator's configuration is never edited, and Play
//! hands the style to the emulator for that launch only. The panel never
//! changes which emulator plays the game.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::apollo::dolphin::{
    DOLPHIN_EMULATOR_ID, DRIVER_NOTICE as DOLPHIN_DRIVER_NOTICE, DolphinDisplayCapabilities,
    FLATPAK_NOTICE as DOLPHIN_FLATPAK_NOTICE, SESSION_NOTICE as DOLPHIN_SESSION_NOTICE,
    game_file_note, game_settings_folder, installed_version_text, read_game_file,
    settings_for as dolphin_settings, shadowed_by_game_file,
};
use archivefs_core::apollo::fsuae::{
    FsUaeDisplayCapabilities, detect_fsuae_capabilities, fsuae_preset_options,
};
use archivefs_core::apollo::mame::{MAME_EMULATOR_ID, MameDisplayCapabilities, style_arguments};
use archivefs_core::apollo::retroarch::{
    CORE_PROVIDED_ASPECT_INDEX, RetroArchInstallDisplay, discover_retroarch_display,
};
use archivefs_core::apollo::store::{
    DisplayChoice, DisplayChoiceScope, DisplayChoiceSource, DisplayPresetsFile, Slot, can_undo,
    clear_display_choice_at, default_display_presets_path, effective_display_choice,
    load_display_presets_at, set_display_choice_at, undo_display_change_at,
};
use archivefs_core::apollo::{FSUAE_EMULATOR_ID, RETROARCH_EMULATOR_ID, VisualPreset};
use archivefs_core::emulator_environment::retroarch::ProfileRef;
use archivefs_core::launch::{LaunchCandidate, LaunchPlan, LaunchTarget};
use archivefs_core::patch_manager::{
    AmigaEmulatorKind, AmigaProfileDiscoveryRoots, discover_amiga_profiles,
};
use eframe::egui;

use crate::ui::components::{StatusTone, banner, technical_details};

/// The platform FS-UAE styles are saved under when no launch plan names one.
const AMIGA: &str = "Amiga";

/// What Play would use for the selected game, from its current launch plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DisplayTarget {
    pub platform_id: String,
    pub game_key: Option<String>,
    pub adapter_id: String,
    pub profile_id: Option<String>,
    /// Set when Play uses RetroArch: the profile it uses.
    pub retroarch_profile: Option<ProfileRef>,
}

impl DisplayTarget {
    pub(super) fn from_plan(plan: &LaunchPlan, candidate: &LaunchCandidate) -> Option<Self> {
        let platform_id = plan.platform_id.clone()?;
        let (adapter_id, profile_id, retroarch_profile) = match &candidate.target {
            LaunchTarget::Standalone {
                adapter_id,
                profile_id,
                ..
            } => (adapter_id.to_string(), Some(profile_id.clone()), None),
            LaunchTarget::RetroArchCore {
                core_stem, profile, ..
            } => (format!("RetroArch ({core_stem})"), None, Some(*profile)),
        };
        Some(Self {
            platform_id,
            game_key: plan.game_key.clone().filter(|key| !key.is_empty()),
            adapter_id,
            profile_id,
            retroarch_profile,
        })
    }
}

/// One FS-UAE installation and what it can show.
#[derive(Debug, Clone)]
struct FsUaeInstall {
    profile_id: String,
    executable: PathBuf,
    capabilities: FsUaeDisplayCapabilities,
}

#[derive(Default)]
enum Discovery {
    #[default]
    NotStarted,
    Running(Receiver<Vec<FsUaeInstall>>),
    Done(Vec<FsUaeInstall>),
}

#[derive(Default)]
enum MameDiscovery {
    #[default]
    NotStarted,
    Running(Receiver<MameDisplayCapabilities>),
    Done(MameDisplayCapabilities),
}

#[derive(Default)]
enum RetroArchDiscovery {
    #[default]
    NotStarted,
    Running(ProfileRef, Receiver<Option<RetroArchInstallDisplay>>),
    Done(ProfileRef, Option<RetroArchInstallDisplay>),
}

/// What the Dolphin panel needs, read off the interface thread.
#[derive(Debug, Clone, Default)]
struct DolphinPanel {
    capabilities: Option<DolphinDisplayCapabilities>,
    /// A Flatpak Dolphin: the styles are not proven there, so none is offered.
    flatpak: bool,
    /// The text of the player's own file for this game, when it exists.
    game_ini: Option<String>,
}

#[derive(Default)]
enum DolphinDiscovery {
    #[default]
    NotStarted,
    Running(String, Receiver<DolphinPanel>),
    Done(String, DolphinPanel),
}

/// Shown with every RetroArch style: what happens to the person's RetroArch
/// settings during a styled game.
pub(super) const SESSION_SETTINGS_NOTICE: &str = "Settings you change in RetroArch's own menu during a styled game are saved when you quit, as usual. The picture style itself is never saved into RetroArch's settings, so your other games are not affected. If you close EmuWiz while the game is running, that session's menu changes are not saved.";

/// The emulator the panel is drawn for.
enum Route<'a> {
    FsUae(&'a FsUaeInstall),
    RetroArch(&'a RetroArchInstallDisplay),
    Mame(&'a MameDisplayCapabilities),
    Dolphin(&'a DolphinPanel),
}

impl Route<'_> {
    fn emulator_id(&self) -> &'static str {
        match self {
            Route::FsUae(_) => FSUAE_EMULATOR_ID,
            Route::RetroArch(_) => RETROARCH_EMULATOR_ID,
            Route::Mame(_) => MAME_EMULATOR_ID,
            Route::Dolphin(_) => DOLPHIN_EMULATOR_ID,
        }
    }

    fn own_settings_label(&self) -> &'static str {
        match self {
            Route::FsUae(_) => "FS-UAE's own settings",
            Route::RetroArch(_) => "RetroArch's own settings",
            Route::Mame(_) => "MAME's own settings",
            Route::Dolphin(_) => "Dolphin's own settings",
        }
    }

    fn describe(&self, preset: Option<VisualPreset>) -> &'static str {
        preset.map_or(self.own_settings_label(), VisualPreset::label)
    }

    fn support(&self, preset: VisualPreset) -> Result<(), String> {
        match self {
            Route::FsUae(install) => fsuae_preset_options(preset, &install.capabilities)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            Route::RetroArch(install) => install
                .capabilities
                .support(preset)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            Route::Mame(capabilities) => capabilities.support(preset).map(|_| ()),
            Route::Dolphin(panel) if panel.flatpak => Err(DOLPHIN_FLATPAK_NOTICE.to_string()),
            Route::Dolphin(panel) => match &panel.capabilities {
                Some(caps) if caps.supports(preset) => Ok(()),
                Some(caps) if caps.version.is_some() && dolphin_settings(preset).is_none() => Err(
                    "Dolphin shows this style through its own shader settings, which EmuWiz does not set yet."
                        .to_string(),
                ),
                _ => Err("Not available for this Dolphin yet: EmuWiz could not confirm a Dolphin version (2503 or newer) it knows these options for.".to_string()),
            },
        }
    }

    fn details(&self, ui: &mut egui::Ui, selected: Option<VisualPreset>) {
        match self {
            Route::FsUae(install) => {
                ui.label(format!("FS-UAE: {}", install.executable.display()));
                match &install.capabilities.source {
                    Some(source) => ui.label(format!(
                        "{} shaders found in {}",
                        install.capabilities.shaders.len(),
                        source.display()
                    )),
                    None => ui.label("This installation's shader list could not be read; only styles without shaders are offered."),
                };
                match selected.map(|p| fsuae_preset_options(p, &install.capabilities)) {
                    Some(Ok(options)) => {
                        let text = options
                            .iter()
                            .map(|o| format!("{} = {}", o.key, o.value))
                            .collect::<Vec<_>>()
                            .join("\n");
                        ui.label(
                            "FS-UAE options added at launch (your configuration file is not changed):",
                        );
                        ui.monospace(text);
                    }
                    Some(Err(_)) => {}
                    None => {
                        ui.label("No options are added: FS-UAE uses its own configuration.");
                    }
                }
            }
            Route::RetroArch(install) => {
                ui.label(format!("RetroArch settings: {}", install.config.display()));
                ui.label(format!(
                    "Video driver: {}",
                    install
                        .capabilities
                        .video_driver
                        .as_deref()
                        .unwrap_or("unknown")
                ));
                match selected.map(|p| install.capabilities.support(p)) {
                    Some(Ok(shader)) => {
                        ui.label(
                            "Added at launch only (your retroarch.cfg and shader presets are not changed):",
                        );
                        ui.monospace(format!(
                            "shader preset = {}\naspect_ratio_index = {CORE_PROVIDED_ASPECT_INDEX} (Core provided: the Amiga's real shape)\nconfig_save_on_exit = false (for this launch, so nothing is written back)",
                            shader.display()
                        ));
                    }
                    Some(Err(_)) => {}
                    None => {
                        ui.label("Nothing is added: RetroArch uses its own settings.");
                    }
                }
            }
            Route::Dolphin(panel) => {
                match selected.and_then(|p| dolphin_settings(p).map(|s| (p, s))) {
                    Some((preset, settings))
                        if panel
                            .capabilities
                            .as_ref()
                            .is_some_and(|c| c.supports(preset)) =>
                    {
                        let text = settings
                            .iter()
                            .map(|s| format!("{} = {}", s.name, s.value))
                            .collect::<Vec<_>>()
                            .join("\n");
                        ui.label("Dolphin options added at launch only (Dolphin's settings files are not changed):");
                        ui.monospace(text);
                    }
                    Some(_) => {}
                    None => {
                        ui.label("No options are added: Dolphin uses its own settings.");
                    }
                }
            }
            Route::Mame(capabilities) => {
                match &capabilities.source {
                    Some(source) => ui.label(format!(
                        "{} screen chains found in {}",
                        capabilities.chains.len(),
                        source.display()
                    )),
                    None => ui.label("This MAME's screen chains could not be read."),
                };
                match selected.map(|p| style_arguments(p, capabilities, "artwork")) {
                    Some(Ok(options)) => {
                        let text = options
                            .iter()
                            .map(|o| o.to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join(" ");
                        ui.label(
                            "MAME options added at launch only (your mame.ini is not changed):",
                        );
                        ui.monospace(text);
                    }
                    Some(Err(_)) => {}
                    None => {
                        ui.label("No options are added: MAME uses its own settings.");
                    }
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct PictureStyleState {
    discovery: Discovery,
    retroarch: RetroArchDiscovery,
    mame: MameDiscovery,
    dolphin: DolphinDiscovery,
    /// The style highlighted in the list; `None` = the emulator's own settings.
    selected: Option<Option<VisualPreset>>,
    all_games: bool,
    message: Option<(StatusTone, String)>,
    file: Option<Result<DisplayPresetsFile, String>>,
    /// The game the panel was last drawn for; switching games resets choices.
    game: Option<i64>,
    /// The emulator, system and game the choices on screen were made for.
    /// When Play's emulator for the same game changes (or a launch plan
    /// resolves after the panel first drew), the highlighted style and scope
    /// are dropped so a stale pick is never saved for another emulator.
    target: Option<(String, String, Option<String>)>,
}

/// Reads the installed FS-UAE profiles and their shaders. Local
/// installation folders only; runs off the interface thread.
fn discover_fsuae() -> Vec<FsUaeInstall> {
    let Some(roots) = AmigaProfileDiscoveryRoots::from_environment() else {
        return Vec::new();
    };
    discover_amiga_profiles(&roots)
        .profiles
        .into_iter()
        .filter(|profile| profile.emulator == AmigaEmulatorKind::FsUae)
        .filter_map(|profile| {
            let executable = profile
                .executable_candidates
                .iter()
                .find(|e| e.installation_type == profile.installation_type)
                .or_else(|| profile.executable_candidates.first())?
                .path
                .clone();
            let capabilities = detect_fsuae_capabilities(&executable);
            Some(FsUaeInstall {
                profile_id: profile.profile_id,
                executable,
                capabilities,
            })
        })
        .collect()
}

impl PictureStyleState {
    /// Notes what the panel is now drawn for; returns true (and resets the
    /// choices made for something else) when that changed.
    fn retarget(&mut self, emulator: &str, platform: &str, game_key: Option<&str>) -> bool {
        let now = (
            emulator.to_string(),
            platform.to_string(),
            game_key.map(str::to_string),
        );
        if self.target.as_ref() == Some(&now) {
            return false;
        }
        let first = self.target.is_none();
        self.target = Some(now);
        if !first {
            self.selected = None;
            self.all_games = false;
            self.message = None;
        }
        !first
    }

    fn poll(&mut self, ctx: &egui::Context) {
        match &self.discovery {
            Discovery::NotStarted => {
                let (tx, rx) = mpsc::channel();
                let repaint = ctx.clone();
                std::thread::Builder::new()
                    .name("apollo-fsuae-discovery".into())
                    .spawn(move || {
                        let _ = tx.send(discover_fsuae());
                        repaint.request_repaint();
                    })
                    .ok();
                self.discovery = Discovery::Running(rx);
            }
            Discovery::Running(rx) => match rx.try_recv() {
                Ok(installs) => self.discovery = Discovery::Done(installs),
                Err(TryRecvError::Disconnected) => self.discovery = Discovery::Done(Vec::new()),
                Err(TryRecvError::Empty) => {}
            },
            Discovery::Done(_) => {}
        }
    }

    /// The RetroArch installation for `profile`, discovered off the
    /// interface thread; `None` while it is being read.
    fn retroarch(
        &mut self,
        ctx: &egui::Context,
        profile: ProfileRef,
    ) -> Option<Option<RetroArchInstallDisplay>> {
        let stale = match &self.retroarch {
            RetroArchDiscovery::NotStarted => true,
            RetroArchDiscovery::Running(p, _) | RetroArchDiscovery::Done(p, _) => *p != profile,
        };
        if stale {
            let (tx, rx) = mpsc::channel();
            let repaint = ctx.clone();
            std::thread::Builder::new()
                .name("apollo-retroarch-discovery".into())
                .spawn(move || {
                    let _ = tx.send(discover_retroarch_display(profile));
                    repaint.request_repaint();
                })
                .ok();
            self.retroarch = RetroArchDiscovery::Running(profile, rx);
        }
        if let RetroArchDiscovery::Running(p, rx) = &self.retroarch {
            match rx.try_recv() {
                Ok(found) => self.retroarch = RetroArchDiscovery::Done(*p, found),
                Err(TryRecvError::Disconnected) => {
                    self.retroarch = RetroArchDiscovery::Done(*p, None);
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        match &self.retroarch {
            RetroArchDiscovery::Done(_, found) => Some(found.clone()),
            _ => None,
        }
    }

    /// The screen chains MAME ships, read off the interface thread; `None`
    /// while that is running.
    fn mame_capabilities(&mut self, ctx: &egui::Context) -> Option<MameDisplayCapabilities> {
        if matches!(self.mame, MameDiscovery::NotStarted) {
            let (tx, rx) = mpsc::channel();
            let repaint = ctx.clone();
            std::thread::Builder::new()
                .name("apollo-mame-discovery".into())
                .spawn(move || {
                    let _ = tx.send(MameDisplayCapabilities::discover(None));
                    repaint.request_repaint();
                })
                .ok();
            self.mame = MameDiscovery::Running(rx);
        }
        if let MameDiscovery::Running(rx) = &self.mame {
            match rx.try_recv() {
                Ok(found) => self.mame = MameDiscovery::Done(found),
                Err(TryRecvError::Disconnected) => {
                    self.mame = MameDiscovery::Done(MameDisplayCapabilities::default());
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        match &self.mame {
            MameDiscovery::Done(found) => Some(found.clone()),
            _ => None,
        }
    }

    /// The Dolphin version and the player's own file for this game, read off
    /// the interface thread; `None` while that is running.
    fn dolphin_panel(
        &mut self,
        ctx: &egui::Context,
        target: &DisplayTarget,
    ) -> Option<DolphinPanel> {
        let key = format!(
            "{}|{}",
            target.profile_id.as_deref().unwrap_or(""),
            target.game_key.as_deref().unwrap_or("")
        );
        let stale = match &self.dolphin {
            DolphinDiscovery::NotStarted => true,
            DolphinDiscovery::Running(k, _) | DolphinDiscovery::Done(k, _) => *k != key,
        };
        if stale {
            let (tx, rx) = mpsc::channel();
            let repaint = ctx.clone();
            let flatpak = target.profile_id.as_deref().is_some_and(|id| {
                let id = id.to_ascii_lowercase();
                id.contains("flatpak") || id.contains("dolphinemu")
            });
            let game = target.game_key.clone().unwrap_or_default();
            std::thread::Builder::new()
                .name("apollo-dolphin-discovery".into())
                .spawn(move || {
                    let home = std::env::var_os("HOME").map(PathBuf::from);
                    let version = installed_version_text(
                        flatpak,
                        Path::new(if flatpak {
                            "/usr/bin/flatpak"
                        } else {
                            "/usr/bin/dolphin-emu"
                        }),
                        home.as_deref(),
                    );
                    let game_ini = home
                        .as_deref()
                        .and_then(|h| read_game_file(&game_settings_folder(flatpak, h), &game));
                    let _ = tx.send(DolphinPanel {
                        flatpak,
                        capabilities: Some(DolphinDisplayCapabilities::from_version_text(
                            version.as_deref(),
                        )),
                        game_ini,
                    });
                    repaint.request_repaint();
                })
                .ok();
            self.dolphin = DolphinDiscovery::Running(key.clone(), rx);
        }
        if let DolphinDiscovery::Running(k, rx) = &self.dolphin {
            let k = k.clone();
            match rx.try_recv() {
                Ok(found) => self.dolphin = DolphinDiscovery::Done(k, found),
                Err(TryRecvError::Disconnected) => {
                    self.dolphin = DolphinDiscovery::Done(k, DolphinPanel::default());
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        match &self.dolphin {
            DolphinDiscovery::Done(_, found) => Some(found.clone()),
            _ => None,
        }
    }

    fn store(&self) -> Result<PathBuf, String> {
        default_display_presets_path()
    }

    fn reload(&mut self) {
        self.file = Some(self.store().and_then(|path| load_display_presets_at(&path)));
    }

    fn after_write(&mut self, result: Result<(), String>, success: String) {
        self.message = Some(match result {
            Ok(()) => (StatusTone::Success, success),
            Err(error) => (
                StatusTone::Blocked,
                format!("The picture style was not saved: {error}"),
            ),
        });
        self.reload();
    }
}

/// Whether the panel belongs on this game's card at all.
pub(super) fn applies_to_platform(platform: &str) -> bool {
    platform.to_ascii_lowercase().contains("amiga")
}

/// Classic 2D systems played in RetroArch, where its shaders give the
/// styles (sharp pixels, CRT, scanlines, smoothing) a real effect.
pub(super) fn is_retroarch_style_system(platform: &str) -> bool {
    let name: String = platform
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    const EXACT: &[&str] = &["nes", "snes", "gb", "gbc", "gba"];
    const CONTAINS: &[&str] = &[
        "nintendoentertainmentsystem",
        "famicom",
        "supernintendo",
        "gameboy",
        "megadrive",
        "genesis",
        "mastersystem",
        "gamegear",
        "pcengine",
        "turbografx",
        "atari2600",
        "zxspectrum",
    ];
    EXACT.contains(&name.as_str()) || CONTAINS.iter().any(|word| name.contains(word))
}

/// Whether to offer the picture-style panel for this game: Amiga as before,
/// and the classic systems above only when the game really plays in
/// RetroArch (a standalone emulator has no styles yet, and the panel must
/// not talk about FS-UAE for a SNES game).
pub(super) fn offered_for(platform: &str, target: Option<&DisplayTarget>) -> bool {
    applies_to_platform(platform)
        || (is_retroarch_style_system(platform)
            && target.is_some_and(|t| t.retroarch_profile.is_some()))
        || (is_mame_style_platform(platform) && target.is_some_and(plays_in_mame))
        || (DOLPHIN_STYLES_SHOWN
            && is_dolphin_style_platform(platform)
            && target.is_some_and(plays_in_dolphin))
}

/// Dolphin's styles are shown for GameCube and Wii: a real, isolated start
/// showed the internal resolution and 4x anti-aliasing change the picture, the
/// player's own game file win, and Dolphin's settings files stay unchanged.
/// Not with the Flatpak Dolphin, which has not been measured.
///
/// OFF in dev.10.7 (ORACLE 2026-12-25): the panel is reachable only after a
/// non-author has seen it work through EmuWiz in a window; then this becomes
/// `true` in a one-line commit. The code stays in place.
pub(super) const DOLPHIN_STYLES_SHOWN: bool = false;

/// GameCube and Wii games, which standalone Dolphin can style.
pub(super) fn is_dolphin_style_platform(platform: &str) -> bool {
    matches!(platform, "GameCube" | "Wii")
}

fn plays_in_dolphin(target: &DisplayTarget) -> bool {
    target.retroarch_profile.is_none()
        && target.adapter_id.eq_ignore_ascii_case(DOLPHIN_EMULATOR_ID)
}

/// Arcade and Neo Geo games, which standalone MAME can style.
pub(super) fn is_mame_style_platform(platform: &str) -> bool {
    let name: String = platform
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase();
    matches!(name.as_str(), "arcade" | "mame" | "neogeo")
}

fn plays_in_mame(target: &DisplayTarget) -> bool {
    target.retroarch_profile.is_none() && target.adapter_id.eq_ignore_ascii_case(MAME_EMULATOR_ID)
}

/// Draws the picture-style panel for one game.
pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut PictureStyleState,
    game_id: i64,
    target: Option<&DisplayTarget>,
) {
    state.poll(ui.ctx());
    if state.game != Some(game_id) {
        state.game = Some(game_id);
        state.selected = None;
        state.message = None;
        state.all_games = false;
        state.reload();
    }
    let retroarch_install;
    let mame_capabilities;
    let dolphin_panel;
    let fsuae_installs;
    let route = if let Some(profile) = target.and_then(|t| t.retroarch_profile) {
        match state.retroarch(ui.ctx(), profile) {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking which picture styles your RetroArch supports…");
                });
                return;
            }
            Some(None) => {
                banner(
                    ui,
                    "RetroArch's settings could not be read",
                    "Picture styles need the RetroArch installation this game plays in. Check it in Emulator Setup, then come back here.",
                    StatusTone::Info,
                );
                return;
            }
            Some(Some(install)) => {
                retroarch_install = install;
                Route::RetroArch(&retroarch_install)
            }
        }
    } else if let Some(dolphin_target) = target.filter(|t| plays_in_dolphin(t)) {
        match state.dolphin_panel(ui.ctx(), dolphin_target) {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking which picture styles your Dolphin supports…");
                });
                return;
            }
            Some(found) => {
                dolphin_panel = found;
                Route::Dolphin(&dolphin_panel)
            }
        }
    } else if target.is_some_and(plays_in_mame) {
        match state.mame_capabilities(ui.ctx()) {
            None => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking which picture styles your MAME supports…");
                });
                return;
            }
            Some(found) => {
                mame_capabilities = found;
                Route::Mame(&mame_capabilities)
            }
        }
    } else {
        fsuae_installs = match &state.discovery {
            Discovery::Done(installs) => installs.clone(),
            _ => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking which picture styles your FS-UAE supports…");
                });
                return;
            }
        };
        let Some(install) = pick_install(&fsuae_installs, target) else {
            banner(
                ui,
                "FS-UAE is not set up",
                "Picture styles need an FS-UAE installation EmuWiz can use. Set it up in Emulator Setup, then come back here.",
                StatusTone::Info,
            );
            return;
        };
        if let Some(target) = target
            && !plays_in_fsuae(target, &fsuae_installs)
        {
            ui.label(format!(
                "This game currently plays in {}. Picture styles for that emulator come in a later APOLLO update; styles chosen here apply whenever an Amiga game plays in FS-UAE.",
                target.adapter_id
            ));
        }
        Route::FsUae(install)
    };
    if let Some(target) = target {
        ui.label(format!("Plays in: {}", target.adapter_id));
    }
    let emulator = route.emulator_id();
    let own = route.own_settings_label();
    let platform_id = target.map_or(AMIGA, |t| t.platform_id.as_str()).to_string();
    let game_key = target.and_then(|t| t.game_key.clone());
    state.retarget(emulator, &platform_id, game_key.as_deref());
    if game_key.is_none() {
        state.all_games = true;
    }

    let file = match state.file.clone() {
        Some(Ok(file)) => file,
        Some(Err(error)) => {
            banner(
                ui,
                "Saved picture styles can't be read",
                &format!(
                    "{error}. Games play with the emulator's own settings until this is fixed; EmuWiz will not overwrite the file."
                ),
                StatusTone::Warning,
            );
            return;
        }
        None => {
            state.reload();
            return;
        }
    };
    let current = effective_display_choice(&file, emulator, &platform_id, game_key.as_deref());
    let current_text = match current {
        Some((choice, DisplayChoiceSource::Game)) => {
            format!("{} (this game)", route.describe(choice.preset))
        }
        Some((choice, DisplayChoiceSource::System)) => {
            format!(
                "{} (all {platform_id} games)",
                route.describe(choice.preset)
            )
        }
        None => own.to_string(),
    };
    ui.label(egui::RichText::new(format!("Now using: {current_text}")).strong());
    let selected = *state
        .selected
        .get_or_insert(current.and_then(|(choice, _)| choice.preset));

    ui.add_space(4.0);
    if matches!(route, Route::RetroArch(_)) {
        ui.label(
            egui::RichText::new(SESSION_SETTINGS_NOTICE)
                .small()
                .color(ui.visuals().warn_fg_color),
        );
    }
    let mut unavailable = Vec::new();
    if ui
        .radio(selected.is_none(), own)
        .on_hover_text("Play with your own emulator settings, unchanged.")
        .clicked()
    {
        state.selected = Some(None);
    }
    for preset in VisualPreset::ALL {
        match route.support(preset) {
            Ok(()) => {
                if ui.radio(selected == Some(preset), preset.label()).clicked() {
                    state.selected = Some(Some(preset));
                }
                // Under its name, so it wraps inside a narrow side panel.
                ui.indent(preset.label(), |ui| {
                    ui.label(egui::RichText::new(preset.summary()).weak());
                });
            }
            Err(missing) => unavailable.push((preset, missing)),
        }
    }
    // Never an empty panel: when nothing can be offered, say why and what
    // to do, in front.
    if unavailable.len() == VisualPreset::ALL.len()
        && let Some((_, why)) = unavailable.first()
    {
        ui.label(format!(
            "No picture style can be offered for this game right now: {}. Check the emulator in Emulator Setup; until then the game plays with {own}.",
            why.trim_end_matches('.')
        ));
    }

    ui.add_space(4.0);
    // Wrapped: a long system name must not widen the panel past the window.
    ui.horizontal_wrapped(|ui| {
        ui.label("Use for:");
        ui.add_enabled_ui(game_key.is_some(), |ui| {
            if ui.radio(!state.all_games, "Only this game").clicked() {
                state.all_games = false;
            }
        });
        if ui
            .radio(state.all_games, format!("All {platform_id} games"))
            .clicked()
        {
            state.all_games = true;
        }
    });
    if game_key.is_none() {
        ui.small("Let this game's launch check finish to save a style for this game alone.");
    }

    let store = match state.store() {
        Ok(store) => store,
        Err(error) => {
            ui.label(format!("EmuWiz's settings folder is unavailable: {error}"));
            return;
        }
    };
    let slot_game = game_key.as_deref().filter(|_| !state.all_games);
    let selected = state.selected.flatten();
    ui.horizontal_wrapped(|ui| {
        if ui
            .button("Apply")
            .on_hover_text("Saves the style. Press Play to see it.")
            .clicked()
        {
            let choice = match slot_game {
                Some(key) => DisplayChoice::game(emulator, &platform_id, key, selected),
                None => DisplayChoice::system(emulator, &platform_id, selected),
            };
            let scope = if slot_game.is_some() {
                "this game".to_string()
            } else {
                format!("all {platform_id} games")
            };
            let result = set_display_choice_at(&store, &choice);
            state.after_write(
                result,
                format!(
                    "{} applied to {scope}. Press Play to see it.",
                    route.describe(selected)
                ),
            );
        }
        let slot = Slot::new(
            if slot_game.is_some() {
                DisplayChoiceScope::Game
            } else {
                DisplayChoiceScope::System
            },
            emulator,
            &platform_id,
            slot_game,
        );
        if ui
            .button("Restore defaults")
            .on_hover_text("Forgets the saved style here, so the game uses the next default (or the emulator's own settings).")
            .clicked()
        {
            let result = clear_display_choice_at(&store, &slot);
            state.selected = None;
            state.after_write(result, "Saved style forgotten. Undo brings it back.".into());
        }
        if ui
            .add_enabled(can_undo(&file), egui::Button::new("Undo last change"))
            .clicked()
        {
            let result = undo_display_change_at(&store).map(|_| ());
            state.selected = None;
            state.after_write(result, "Last picture-style change undone.".into());
        }
    });
    if let Some((tone, text)) = &state.message {
        let colour = match tone {
            StatusTone::Blocked | StatusTone::Warning => ui.visuals().warn_fg_color,
            _ => ui.visuals().text_color(),
        };
        ui.label(egui::RichText::new(text).color(colour));
    }

    if let Route::Dolphin(panel) = &route
        && let Some(preset) = selected
        && panel
            .capabilities
            .as_ref()
            .is_some_and(|c| c.supports(preset))
    {
        ui.label(
            "If this game starts with a Dolphin EmuWiz can confirm (2503 or newer), it is shown with this style; otherwise it starts as usual.",
        );
        let shadowed = panel
            .game_ini
            .as_deref()
            .map(|ini| shadowed_by_game_file(preset, ini))
            .unwrap_or_default();
        if let Some(note) = game_file_note(&shadowed) {
            ui.label(note);
        }
        ui.label(DOLPHIN_DRIVER_NOTICE);
        ui.label(DOLPHIN_SESSION_NOTICE);
    }

    technical_details(ui, ("apollo_picture_details", game_id), |ui| {
        route.details(ui, selected);
        for (preset, missing) in &unavailable {
            ui.label(format!("Not offered: {} ({missing}).", preset.label()));
        }
    });
}

fn plays_in_fsuae(target: &DisplayTarget, installs: &[FsUaeInstall]) -> bool {
    target.adapter_id == FSUAE_EMULATOR_ID
        || target
            .profile_id
            .as_deref()
            .is_some_and(|id| installs.iter().any(|i| i.profile_id == id))
}

/// The installation Play would use, else the first one found.
fn pick_install<'a>(
    installs: &'a [FsUaeInstall],
    target: Option<&DisplayTarget>,
) -> Option<&'a FsUaeInstall> {
    target
        .and_then(|t| t.profile_id.as_deref())
        .and_then(|id| installs.iter().find(|i| i.profile_id == id))
        .or_else(|| installs.first())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_retroarch_notice_says_menu_changes_are_kept_and_the_style_is_not() {
        assert!(SESSION_SETTINGS_NOTICE.contains("saved when you quit"));
        assert!(SESSION_SETTINGS_NOTICE.contains("never saved into RetroArch's settings"));
    }

    #[test]
    fn a_pick_made_for_one_emulator_is_dropped_when_the_target_changes() {
        let mut state = PictureStyleState::default();
        assert!(!state.retarget("fs-uae", "Amiga", Some("k")));
        state.selected = Some(Some(VisualPreset::ClassicCrt));
        state.all_games = true;
        // Same target again: nothing is reset.
        assert!(!state.retarget("fs-uae", "Amiga", Some("k")));
        assert_eq!(state.selected, Some(Some(VisualPreset::ClassicCrt)));
        // Play's emulator for the same game changes: the stale pick goes.
        assert!(state.retarget("retroarch", "Amiga", Some("k")));
        assert_eq!(state.selected, None);
        assert!(!state.all_games);
        // A launch plan resolving later (no game key -> a key) also resets.
        state.selected = Some(Some(VisualPreset::Balanced));
        assert!(state.retarget("retroarch", "Amiga", None));
        assert_eq!(state.selected, None);
    }

    #[test]
    fn the_panel_belongs_to_amiga_systems_only() {
        assert!(applies_to_platform("Amiga"));
        assert!(applies_to_platform("Commodore Amiga CD32"));
        assert!(!applies_to_platform("Atari ST"));
    }

    #[test]
    fn the_classic_systems_in_the_library_are_recognised_by_their_real_names() {
        for name in [
            "SNES",
            "NES",
            "Game Boy",
            "Game Boy Color",
            "Game Boy Advance",
            "MegaDrive",
            "MasterSystem",
            "GameGear",
            "PC Engine",
            "ZX Spectrum",
            "Atari2600",
        ] {
            assert!(is_retroarch_style_system(name), "{name}");
        }
        for name in [
            "Arcade",
            "PSX",
            "N64",
            "Nintendo DS",
            "Amiga",
            "Sharp X68000",
        ] {
            assert!(!is_retroarch_style_system(name), "{name}");
        }
    }

    fn target(profile: Option<ProfileRef>) -> DisplayTarget {
        DisplayTarget {
            platform_id: "SNES".into(),
            game_key: None,
            adapter_id: "x".into(),
            profile_id: None,
            retroarch_profile: profile,
        }
    }

    #[test]
    fn a_snes_game_gets_the_panel_only_when_it_plays_in_retroarch() {
        assert!(!offered_for("SNES", None));
        assert!(!offered_for("SNES", Some(&target(None))));
        assert!(offered_for("Amiga", None));
        assert!(!offered_for("Arcade", None));
        assert!(!offered_for("Nintendo DS", Some(&target(None))));
    }

    #[test]
    fn gamecube_and_wii_games_get_the_panel_only_when_they_play_in_standalone_dolphin() {
        let dolphin = DisplayTarget {
            platform_id: "GameCube".into(),
            game_key: Some("GALE01".into()),
            adapter_id: "dolphin".into(),
            profile_id: Some("dolphin-native".into()),
            retroarch_profile: None,
        };
        let qualifies = |platform: &str, t: Option<&DisplayTarget>| {
            is_dolphin_style_platform(platform) && t.is_some_and(plays_in_dolphin)
        };
        assert!(qualifies("GameCube", Some(&dolphin)));
        assert!(qualifies("Wii", Some(&dolphin)));
        assert!(!qualifies("GameCube", None));
        assert!(!qualifies("SNES", Some(&dolphin)));
        let other = DisplayTarget {
            adapter_id: "duckstation".into(),
            ..dolphin.clone()
        };
        assert!(!qualifies("GameCube", Some(&other)));
        // Shown only while the one constant says a non-author has seen it work.
        assert_eq!(
            offered_for("GameCube", Some(&dolphin)),
            DOLPHIN_STYLES_SHOWN
        );
        assert_eq!(offered_for("Wii", Some(&dolphin)), DOLPHIN_STYLES_SHOWN);
    }

    #[test]
    fn arcade_games_get_the_panel_only_when_they_play_in_standalone_mame() {
        let mame = DisplayTarget {
            platform_id: "Arcade".into(),
            game_key: Some("sf2".into()),
            adapter_id: "mame".into(),
            profile_id: Some("mame-native".into()),
            retroarch_profile: None,
        };
        assert!(offered_for("Arcade", Some(&mame)));
        assert!(offered_for("Neo Geo", Some(&mame)));
        // Not while the launch plan is still unknown, nor for another emulator.
        assert!(!offered_for("Arcade", None));
        let other = DisplayTarget {
            adapter_id: "fbneo".into(),
            ..mame.clone()
        };
        assert!(!offered_for("Arcade", Some(&other)));
        // A MAME adapter never makes a console game offer MAME styles.
        assert!(!offered_for("SNES", Some(&mame)));
        assert!(is_mame_style_platform("Neo-Geo"));
        assert!(!is_mame_style_platform("Neo Geo Pocket"));
    }

    #[test]
    fn a_whdload_profile_of_fsuae_counts_as_playing_in_fsuae() {
        let install = FsUaeInstall {
            profile_id: "fsuae-native".into(),
            executable: "/usr/bin/fs-uae".into(),
            capabilities: FsUaeDisplayCapabilities::default(),
        };
        let mut target = DisplayTarget {
            platform_id: "Amiga".into(),
            game_key: Some("k".into()),
            adapter_id: "amiga_whdload".into(),
            profile_id: Some("fsuae-native".into()),
            retroarch_profile: None,
        };
        assert!(plays_in_fsuae(&target, std::slice::from_ref(&install)));
        target.profile_id = Some("amiberry".into());
        assert!(!plays_in_fsuae(&target, std::slice::from_ref(&install)));
        target.adapter_id = "fsuae".into();
        assert!(plays_in_fsuae(&target, &[install]));
    }
}
