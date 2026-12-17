//! "Graphics and enhancements" on a game's page: what the installed RetroArch
//! core for this game can do, applied to THIS game only.
//!
//! Only the game's own `config/<core>/<game>.opt` file is written, through
//! [`archivefs_core::retroarch_game_options`] (journal, backup, Undo). Never
//! `retroarch.cfg`, never the core-wide options, never game or save files.
//! All file work runs on a worker thread. The whole card is hidden when no
//! installed emulator for the game has anything to offer.
use super::{game_detail_blue::side_card, library::Game};
use archivefs_core::game_enhancements::{self as presets, Preset, Widescreen};
use archivefs_core::retroarch_game_options as writer;
use eframe::egui;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Core stem (as in `<stem>_libretro.so`) and the names RetroArch may use for
/// its `config/<name>/` folder, most likely first.
struct CoreInfo {
    stem: &'static str,
    folders: &'static [&'static str],
}

const CORES: &[CoreInfo] = &[
    CoreInfo {
        stem: "swanstation",
        folders: &["SwanStation"],
    },
    CoreInfo {
        stem: "mednafen_psx_hw",
        folders: &["Beetle PSX HW"],
    },
    CoreInfo {
        stem: "pcsx2",
        folders: &["LRPS2", "PCSX2", "pcsx2"],
    },
    CoreInfo {
        stem: "dolphin",
        folders: &["dolphin-emu", "Dolphin"],
    },
    CoreInfo {
        stem: "flycast",
        folders: &["Flycast"],
    },
    CoreInfo {
        stem: "mupen64plus_next",
        folders: &["Mupen64Plus-Next"],
    },
    CoreInfo {
        stem: "parallel_n64",
        folders: &["ParaLLEl N64", "ParaLLEl-N64"],
    },
    CoreInfo {
        stem: "melonds",
        folders: &["melonDS"],
    },
    CoreInfo {
        stem: "snes9x",
        folders: &["Snes9x"],
    },
];

/// The core stems that play a system, in the order they are offered.
fn stems_for(platform: &str) -> &'static [&'static str] {
    match platform {
        "PSX" => &["swanstation", "mednafen_psx_hw"],
        "PS2" => &["pcsx2"],
        "GameCube" | "Wii" => &["dolphin"],
        "Dreamcast" => &["flycast"],
        "N64" => &["mupen64plus_next", "parallel_n64"],
        "Nintendo DS" => &["melonds"],
        "SNES" => &["snes9x"],
        _ => &[],
    }
}

/// One installed RetroArch core that can do something for this game.
#[derive(Clone, Debug)]
struct Install {
    label: String,
    key: String,
    config_dir: PathBuf,
    core_folder: String,
    stem: String,
    journal_dir: PathBuf,
    current: BTreeMap<String, String>,
    presets: Vec<Preset>,
    widescreen: Option<Widescreen>,
    /// Changes EmuWiz made to this game's file that Undo would put back.
    undoable: usize,
}

impl Install {
    fn state_line(&self) -> String {
        if let Some(preset) = presets::matching_preset(&self.key, &self.current) {
            return preset.label().to_string();
        }
        if self.undoable > 0 {
            "Custom settings (changed by EmuWiz)".to_string()
        } else if self.current.is_empty() {
            "Standard (this game has no settings of its own)".to_string()
        } else {
            "Custom settings".to_string()
        }
    }

    fn widescreen_on(&self) -> bool {
        self.widescreen
            .as_ref()
            .is_some_and(|w| self.current.get(&w.option_key) == Some(&w.value_on))
    }
}

/// Where RetroArch keeps its files, and how to tell which installs exist.
struct Roots {
    native: PathBuf,
    flatpak: PathBuf,
    system_core_dirs: Vec<PathBuf>,
    data_root: PathBuf,
}

impl Roots {
    fn from_environment() -> Option<Self> {
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        Some(Self {
            native: config.join("retroarch"),
            flatpak: home.join(".var/app/org.libretro.RetroArch/config/retroarch"),
            system_core_dirs: [
                "/usr/lib/libretro",
                "/usr/lib64/libretro",
                "/usr/lib/x86_64-linux-gnu/libretro",
            ]
            .into_iter()
            .map(PathBuf::from)
            .collect(),
            data_root: archivefs_core::app_dirs::data_path("game-enhancements").ok()?,
        })
    }
}

fn is_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

fn safe_name(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let clean: String = text
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(48)
        .collect();
    format!("{clean}-{hash:016x}")
}

/// The `config/<folder>` name RetroArch uses for this core: a folder that
/// already exists wins, then the core's own info file, then the usual name.
fn core_folder(retroarch: &Path, info: &CoreInfo) -> String {
    let config = retroarch.join("config");
    let mut names: Vec<String> = Vec::new();
    for dir in [
        retroarch.join("info"),
        PathBuf::from("/usr/share/libretro/info"),
    ] {
        if let Ok(text) = std::fs::read_to_string(dir.join(format!("{}_libretro.info", info.stem)))
            && let Some(name) = text.lines().find_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.trim() == "corename").then(|| value.trim().trim_matches('"').to_string())
            })
            && !name.is_empty()
        {
            names.push(name);
            break;
        }
    }
    names.extend(info.folders.iter().map(|f| (*f).to_string()));
    names
        .iter()
        .find(|name| is_dir(&config.join(name)))
        .or_else(|| names.first())
        .cloned()
        .unwrap_or_default()
}

/// Looks only: which installed cores can do something for this game, and
/// what the game's own file holds now.
fn discover(roots: &Roots, platform: &str, stem: &str) -> Vec<Install> {
    let mut found = Vec::new();
    for (flatpak, retroarch) in [(false, &roots.native), (true, &roots.flatpak)] {
        if !is_dir(retroarch) {
            continue;
        }
        for core_stem in stems_for(platform) {
            let Some(info) = CORES.iter().find(|c| c.stem == *core_stem) else {
                continue;
            };
            let library = format!("{core_stem}_libretro.so");
            let installed = retroarch.join("cores").join(&library).is_file()
                || (!flatpak
                    && roots
                        .system_core_dirs
                        .iter()
                        .any(|d| d.join(&library).is_file()));
            if !installed {
                continue;
            }
            let key = presets::core_key(core_stem, flatpak);
            let offered = presets::available(&key);
            let widescreen = presets::widescreen(&key);
            // A core that only has "Original" and no widescreen switch has
            // nothing to offer.
            if offered.len() < 2 && widescreen.is_none() {
                continue;
            }
            let core_folder = core_folder(retroarch, info);
            let config_dir = retroarch.join("config");
            let Ok(current) = writer::current_values(&config_dir, &core_folder, stem) else {
                continue;
            };
            let journal_dir = roots
                .data_root
                .join(if flatpak {
                    "retroarch-flatpak"
                } else {
                    "retroarch"
                })
                .join(core_stem)
                .join(safe_name(stem));
            let undoable = writer::pending(&journal_dir).map_or(0, |p| p.len());
            found.push(Install {
                label: format!(
                    "RetroArch, {core_folder}{}",
                    if flatpak { " (Flatpak)" } else { "" }
                ),
                key,
                config_dir,
                core_folder,
                stem: stem.to_string(),
                journal_dir,
                current,
                presets: offered,
                widescreen,
                undoable,
            });
        }
    }
    found
}

#[derive(Clone, Debug)]
enum Action {
    Preset(Preset),
    Widescreen(bool),
    Undo,
}

/// Does one action. Writes only this game's own file, with a journal.
fn run(install: &Install, action: &Action) -> Result<String, String> {
    match action {
        Action::Undo => match writer::restore_all(&install.journal_dir) {
            Ok(files) if files.is_empty() => Ok("Nothing to undo for this game.".into()),
            Ok(_) => Ok("Undone. This game's settings are back as they were.".into()),
            Err(error) => Err(error.to_string()),
        },
        Action::Preset(_) | Action::Widescreen(_) => {
            let (plan, label) = match action {
                Action::Preset(preset) => (
                    presets::plan(&install.key, *preset, &install.current),
                    preset.label().to_string(),
                ),
                Action::Widescreen(on) => (
                    presets::widescreen_plan(&install.key, *on, &install.current),
                    format!("Widescreen {}", if *on { "on" } else { "off" }),
                ),
                Action::Undo => unreachable!(),
            };
            let plan = plan.ok_or("EmuWiz has no settings for this emulator.")?;
            if plan.already_set {
                return Ok("Already set for this game.".into());
            }
            writer::apply(
                &install.config_dir,
                &install.core_folder,
                &install.stem,
                &plan.changes,
                &install.journal_dir,
                &label,
            )
            .map_err(|error| error.to_string())?;
            let mut done =
                format!("{label} is set for this game. Your games and saves are unchanged.");
            if plan.restart_needed {
                done.push_str(" Close the game and open it again to see it.");
            }
            Ok(done)
        }
    }
}

struct Scope {
    id: i64,
    platform: String,
    stem: String,
}

type ActionReply = (Result<String, String>, Vec<Install>);

#[derive(Default)]
pub(super) struct State {
    scope: Option<Scope>,
    installs: Option<Vec<Install>>,
    loading: Option<Receiver<Vec<Install>>>,
    working: Option<Receiver<ActionReply>>,
    message: Option<Result<String, String>>,
}

const DESCRIPTIONS: [(Preset, &str); 4] = [
    (Preset::Original, "How the console showed the game."),
    (
        Preset::Enhanced,
        "Sharper and cleaner, with little risk. No widescreen.",
    ),
    (Preset::Smooth, "Steady speed on modest hardware."),
    (
        Preset::Maximum,
        "Highest quality. Needs a strong graphics card.",
    ),
];

impl State {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn retain_route(&mut self, route: &super::routes::Route) {
        if self
            .scope
            .as_ref()
            .is_some_and(|s| !matches!(route, super::routes::Route::Game(id) if *id == s.id))
        {
            *self = Self::default();
        }
    }

    fn start_load(&mut self, ctx: &egui::Context, platform: String, stem: String) {
        let (tx, rx) = mpsc::channel();
        self.loading = Some(rx);
        let ctx = ctx.clone();
        super::backend::spawn_worker(move || {
            let found = Roots::from_environment()
                .map(|roots| discover(&roots, &platform, &stem))
                .unwrap_or_default();
            let _ = tx.send(found);
            ctx.request_repaint();
        });
    }

    fn start_action(&mut self, ctx: &egui::Context, install: Install, action: Action) {
        let (tx, rx) = mpsc::channel();
        self.working = Some(rx);
        let ctx = ctx.clone();
        let platform = self
            .scope
            .as_ref()
            .map(|s| s.platform.clone())
            .unwrap_or_default();
        super::backend::spawn_worker(move || {
            let outcome = run(&install, &action);
            let installs = Roots::from_environment()
                .map(|roots| discover(&roots, &platform, &install.stem))
                .unwrap_or_default();
            let _ = tx.send((outcome, installs));
            ctx.request_repaint();
        });
    }

    fn poll(&mut self) {
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Ok(found) => {
                    self.loading = None;
                    self.installs = Some(found);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.loading = None;
                    self.installs = Some(Vec::new());
                }
            }
        }
        if let Some(rx) = &self.working {
            match rx.try_recv() {
                Ok((outcome, installs)) => {
                    self.working = None;
                    self.message = Some(outcome);
                    self.installs = Some(installs);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.working = None;
                    self.message =
                        Some(Err("The change stopped. Check this game's settings.".into()));
                }
            }
        }
    }

    /// Draws the card, or nothing when the game has nothing to offer.
    pub(super) fn show(&mut self, ui: &mut egui::Ui, game: &Game) {
        let stem = game
            .archive
            .absolute_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        if stems_for(&game.platform).is_empty() || stem.is_empty() {
            self.clear();
            return;
        }
        if self
            .scope
            .as_ref()
            .is_none_or(|s| s.id != game.archive.id || s.stem != stem)
        {
            *self = Self {
                scope: Some(Scope {
                    id: game.archive.id,
                    platform: game.platform.clone(),
                    stem: stem.clone(),
                }),
                ..Self::default()
            };
            self.start_load(ui.ctx(), game.platform.clone(), stem);
        }
        self.poll();
        let Some(installs) = self.installs.clone() else {
            return;
        };
        if installs.is_empty() {
            return;
        }
        let busy = self.working.is_some();
        let mut chosen: Option<(Install, Action)> = None;
        side_card(ui, "Graphics and enhancements", |ui| {
            ui.label("Changes this game only. Your games and saves are never touched.");
            for install in &installs {
                ui.add_space(6.0);
                ui.strong(&install.label);
                ui.label(format!("Now: {}", install.state_line()));
                ui.small("Not tested with this game");
                ui.horizontal_wrapped(|ui| {
                    for preset in &install.presets {
                        let plan = presets::plan(&install.key, *preset, &install.current);
                        let same = plan.as_ref().is_some_and(|p| p.already_set);
                        let hint = DESCRIPTIONS
                            .iter()
                            .find(|(p, _)| p == preset)
                            .map_or("", |d| d.1);
                        if ui
                            .add_enabled(!busy && !same, egui::Button::new(preset.label()))
                            .on_hover_text(hint)
                            .clicked()
                        {
                            chosen = Some((install.clone(), Action::Preset(*preset)));
                        }
                    }
                });
                if let Some(w) = &install.widescreen {
                    let on = install.widescreen_on();
                    let text = if on {
                        "Turn widescreen off"
                    } else {
                        "Turn widescreen on"
                    };
                    if ui
                        .add_enabled(!busy, egui::Button::new(text))
                        .on_hover_text(&w.risk)
                        .clicked()
                    {
                        chosen = Some((install.clone(), Action::Widescreen(!on)));
                    }
                    ui.small(format!("Widescreen: {}", if on { "on" } else { "off" }));
                }
                if ui
                    .add_enabled(!busy && install.undoable > 0, egui::Button::new("Undo"))
                    .on_hover_text(
                        "Put this game's settings back as they were before EmuWiz changed them.",
                    )
                    .clicked()
                {
                    chosen = Some((install.clone(), Action::Undo));
                }
            }
            if busy {
                ui.spinner();
            }
            match &self.message {
                Some(Ok(text)) => {
                    ui.label(text);
                }
                Some(Err(text)) => {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!("Needs attention: {text}"),
                    );
                }
                None => {}
            }
        });
        if let Some((install, action)) = chosen {
            self.message = None;
            self.start_action(ui.ctx(), install, action);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots(dir: &Path) -> Roots {
        Roots {
            native: dir.join("home/.config/retroarch"),
            flatpak: dir.join("home/.var/flatpak/retroarch"),
            system_core_dirs: Vec::new(),
            data_root: dir.join("data/game-enhancements"),
        }
    }

    fn with_core(roots: &Roots, stem: &str) {
        std::fs::create_dir_all(roots.native.join("cores")).unwrap();
        std::fs::write(
            roots
                .native
                .join("cores")
                .join(format!("{stem}_libretro.so")),
            b"x",
        )
        .unwrap();
        std::fs::create_dir_all(roots.native.join("config")).unwrap();
    }

    #[test]
    fn nothing_is_offered_without_an_installed_core() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        std::fs::create_dir_all(&roots.native).unwrap();
        assert!(discover(&roots, "Dreamcast", "Game").is_empty());
        assert!(discover(&roots, "Amiga", "Game").is_empty());
    }

    #[test]
    fn apply_writes_only_the_games_file_and_undo_puts_it_back() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        with_core(&roots, "flycast");
        let folder = roots.native.join("config/Flycast");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("Flycast.opt"),
            b"reicast_internal_resolution = \"640x480\"\n",
        )
        .unwrap();
        std::fs::write(
            roots.native.join("retroarch.cfg"),
            b"video_vsync = \"true\"\n",
        )
        .unwrap();
        let before_core = std::fs::read(folder.join("Flycast.opt")).unwrap();
        let before_cfg = std::fs::read(roots.native.join("retroarch.cfg")).unwrap();

        let found = discover(&roots, "Dreamcast", "Crazy Taxi");
        assert_eq!(found.len(), 1);
        let install = &found[0];
        assert_eq!(install.undoable, 0);
        run(install, &Action::Preset(Preset::Maximum)).unwrap();
        let game_file = std::fs::read_to_string(folder.join("Crazy Taxi.opt")).unwrap();
        assert!(game_file.contains("reicast_internal_resolution"));
        assert_eq!(
            std::fs::read(folder.join("Flycast.opt")).unwrap(),
            before_core
        );
        assert_eq!(
            std::fs::read(roots.native.join("retroarch.cfg")).unwrap(),
            before_cfg
        );

        let after = discover(&roots, "Dreamcast", "Crazy Taxi");
        assert_eq!(after[0].undoable, 1);
        assert_eq!(after[0].state_line(), Preset::Maximum.label());
        run(&after[0], &Action::Undo).unwrap();
        assert!(!folder.join("Crazy Taxi.opt").exists());
        assert_eq!(discover(&roots, "Dreamcast", "Crazy Taxi")[0].undoable, 0);
    }

    #[test]
    fn a_game_name_cannot_escape_the_core_folder() {
        let dir = tempfile::tempdir().unwrap();
        let roots = roots(dir.path());
        with_core(&roots, "flycast");
        std::fs::create_dir_all(roots.native.join("config/Flycast")).unwrap();
        let found = discover(&roots, "Dreamcast", "../evil");
        assert!(found.is_empty());
    }
}
