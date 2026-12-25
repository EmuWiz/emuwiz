//! RetroArch: which picture styles this installation can show, and the
//! launch arguments for each.
//!
//! Nothing here edits RetroArch's own files. A style is handed to one launch
//! as:
//!
//! * `--set-shader <preset>`: a shader preset the person's RetroArch already
//!   has, for this run only (RetroArch keeps shaders in preset files and
//!   saves one only when the person asks it to in its menu);
//! * the Amiga's correct picture shape (`aspect_ratio_index`, "Core
//!   provided"), which RetroArch would otherwise save into the person's
//!   `retroarch.cfg` on exit when they keep "save configuration on exit" on
//!   (`docs/research/RETROARCH_APPENDCONFIG_PERSISTENCE_TEST.md`; APOLLO
//!   repeated the check). Two ways keep it out of their file:
//!   * they save on exit: RetroArch runs on a private copy of their settings
//!     (`--config`), and once it exits the settings they changed during play
//!     are written back with the Play-with-cheats write-back
//!     (`settings_writeback`: only keys they already have, never this
//!     launch's own keys, backup first, only if their file is unchanged);
//!   * they do not: an EmuWiz-owned `--appendconfig` with
//!     `config_save_on_exit = "false"` (nothing would have been saved anyway).
//!
//! A style is offered only when the shader preset it needs exists in this
//! installation, in the shader language its video driver uses. The shader
//! choices were checked by same-frame screenshots of real Amiga games in
//! RetroArch 1.22.2 with the PUAE core (APOLLO slice 1 evidence).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::presets::VisualPreset;
use crate::launch::cheat_runtime_retroarch::settings_writeback::{self, SettingsWriteback};

/// RetroArch's "Core provided" aspect ratio (`ASPECT_RATIO_CORE` in
/// `gfx/video_defines.h`, RetroArch 1.22): the shape the core reports, which
/// for Amiga cores is the real display's shape.
pub const CORE_PROVIDED_ASPECT_INDEX: &str = "22";

/// The shader language a RetroArch video driver loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderLanguage {
    Slang,
    Glsl,
}

impl ShaderLanguage {
    fn folder(self) -> &'static str {
        match self {
            Self::Slang => "shaders_slang",
            Self::Glsl => "shaders_glsl",
        }
    }

    /// The language `video_driver` loads; `None` for drivers without shader
    /// presets (then no style that needs one is offered).
    pub fn for_driver(driver: &str) -> Option<Self> {
        match driver.to_ascii_lowercase().as_str() {
            "vulkan" | "glcore" | "d3d10" | "d3d11" | "d3d12" | "metal" => Some(Self::Slang),
            "gl" => Some(Self::Glsl),
            _ => None,
        }
    }
}

/// Shader presets for each style, most preferred first, relative to the
/// language folder. Several names cover the layouts different shader pack
/// releases use.
fn preset_candidates(preset: VisualPreset, language: ShaderLanguage) -> &'static [&'static str] {
    use ShaderLanguage::{Glsl, Slang};
    use VisualPreset::*;
    match (preset, language) {
        (Original, Slang) => &["nearest.slangp"],
        (Original, Glsl) => &["nearest.glslp"],
        (Balanced, Slang) => &[
            "pixel-art-scaling/sharp-bilinear-simple.slangp",
            "interpolation/sharp-bilinear-simple.slangp",
        ],
        (Balanced, Glsl) => &[
            "interpolation/sharp-bilinear-simple.glslp",
            "pixel-art-scaling/sharp-bilinear-simple.glslp",
        ],
        (SmoothHd, Slang) => &[
            "edge-smoothing/xbr/super-xbr.slangp",
            "xbr/super-xbr.slangp",
        ],
        (SmoothHd, Glsl) => &[
            "xbr/super-xbr-6p.glslp",
            "edge-smoothing/xbr/super-xbr.glslp",
        ],
        (CartoonHd, Slang) => &[
            "edge-smoothing/xbrz/xbrz-freescale.slangp",
            "xbrz/xbrz-freescale.slangp",
        ],
        (CartoonHd, Glsl) => &[
            "xbrz/xbrz-freescale.glslp",
            "edge-smoothing/xbrz/xbrz-freescale.glslp",
        ],
        (ClassicCrt, Slang) => &["crt/crt-geom.slangp"],
        (ClassicCrt, Glsl) => &["crt/crt-geom.glslp"],
        (ModernRetro, Slang) => &[
            "pixel-art-scaling/sharp-bilinear-scanlines.slangp",
            "interpolation/sharp-bilinear-scanlines.slangp",
        ],
        (ModernRetro, Glsl) => &[
            "interpolation/sharp-bilinear-scanlines.glslp",
            "pixel-art-scaling/sharp-bilinear-scanlines.glslp",
        ],
    }
}

/// What APOLLO knows about one RetroArch installation's picture support.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RetroArchDisplayCapabilities {
    /// The configured video driver, when it could be read.
    pub video_driver: Option<String>,
    pub language: Option<ShaderLanguage>,
    /// The shader preset found for each style this installation can show.
    pub presets: BTreeMap<VisualPreset, PathBuf>,
}

/// Why a style cannot be shown by this installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetroArchUnsupported {
    NoShaderDriver { driver: Option<String> },
    MissingPreset { wanted: &'static str },
}

impl std::fmt::Display for RetroArchUnsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoShaderDriver { driver: Some(d) } => {
                write!(
                    f,
                    "RetroArch's \"{d}\" video driver does not load shader presets"
                )
            }
            Self::NoShaderDriver { driver: None } => {
                write!(f, "RetroArch's video driver could not be read")
            }
            Self::MissingPreset { wanted } => {
                write!(
                    f,
                    "this RetroArch does not include the \"{wanted}\" shader preset"
                )
            }
        }
    }
}

impl RetroArchDisplayCapabilities {
    pub fn support(&self, preset: VisualPreset) -> Result<&Path, RetroArchUnsupported> {
        let Some(language) = self.language else {
            return Err(RetroArchUnsupported::NoShaderDriver {
                driver: self.video_driver.clone(),
            });
        };
        self.presets
            .get(&preset)
            .map(PathBuf::as_path)
            .ok_or(RetroArchUnsupported::MissingPreset {
                wanted: preset_candidates(preset, language)[0],
            })
    }
}

/// The last value `key` has in a `retroarch.cfg` text.
pub fn config_value<'a>(config: &'a str, key: &str) -> Option<&'a str> {
    config
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .filter(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim().trim_matches('"'))
        .next_back()
}

/// Shader folders to look in: the configured one (as discovery resolved
/// it), then the usual system-wide and Flatpak locations.
fn shader_roots(configured: Option<&Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = configured.into_iter().map(Path::to_path_buf).collect();
    for fixed in [
        "/usr/share/libretro/shaders",
        "/usr/local/share/libretro/shaders",
    ] {
        roots.push(PathBuf::from(fixed));
    }
    roots.dedup();
    roots
}

/// Reads which styles this RetroArch can show: its video driver from the
/// real settings file (read-only, bounded, never followed through a link)
/// and which shader presets exist. Nothing is written.
pub fn detect_retroarch_capabilities(
    real_config: &Path,
    configured_shader_dir: Option<&Path>,
) -> RetroArchDisplayCapabilities {
    let (text, outcome) = crate::launch::cheat_runtime_retroarch::read_seed_config(real_config);
    // No settings file yet (RetroArch makes one when it runs): its defaults
    // apply, as for a file that does not name a driver.
    let text = if text.is_none()
        && matches!(
            outcome,
            crate::launch::cheat_runtime_retroarch::SeedOutcome::NoRealConfig
        )
        && real_config.parent().is_some_and(Path::is_dir)
    {
        Some(String::new())
    } else {
        text
    };
    // RetroArch's default video driver on Linux builds is "gl".
    let video_driver = text.as_deref().map(|text| {
        config_value(text, "video_driver")
            .unwrap_or("gl")
            .to_string()
    });
    let language = video_driver.as_deref().and_then(ShaderLanguage::for_driver);
    let mut presets = BTreeMap::new();
    if let Some(language) = language {
        let roots = shader_roots(configured_shader_dir);
        for preset in VisualPreset::ALL {
            let found = preset_candidates(preset, language).iter().find_map(|rel| {
                roots.iter().find_map(|root| {
                    // Either the folder holding `shaders_slang`, or that
                    // language folder itself.
                    [root.join(language.folder()).join(rel), root.join(rel)]
                        .into_iter()
                        .find(|p| is_regular_file(p))
                })
            });
            if let Some(path) = found {
                presets.insert(preset, path);
            }
        }
    }
    RetroArchDisplayCapabilities {
        video_driver,
        language,
        presets,
    }
}

fn is_regular_file(path: &Path) -> bool {
    // A preset reached through a link (a shader pack symlinked into place)
    // is fine to name: RetroArch only reads it.
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// The launch-owned settings RetroArch adds for every style.
pub fn appended_settings() -> String {
    format!(
        "# Written by EmuWiz (APOLLO picture styles) for the launch that names it.\n\
         # Your own retroarch.cfg is not changed.\n\
         config_save_on_exit = \"false\"\n\
         video_shader_enable = \"true\"\n\
         aspect_ratio_index = \"{CORE_PROVIDED_ASPECT_INDEX}\"\n"
    )
}

/// The arguments for `preset`, given the settings file already written by
/// [`write_appended_settings`]. Existing `--appendconfig` arguments are
/// kept: RetroArch joins several files with `|`.
pub fn add_retroarch_display_arguments(
    arguments: &mut Vec<OsString>,
    shader_preset: &Path,
    appended: &Path,
) {
    let position = arguments.iter().position(|a| a == "--appendconfig");
    match position.and_then(|i| arguments.get_mut(i + 1)) {
        Some(existing) => {
            let mut joined = existing.clone();
            joined.push("|");
            joined.push(appended.as_os_str());
            *existing = joined;
        }
        None => {
            arguments.push("--appendconfig".into());
            arguments.push(appended.as_os_str().to_owned());
        }
    }
    arguments.push("--set-shader".into());
    arguments.push(shader_preset.as_os_str().to_owned());
}

/// Writes [`appended_settings`] to EmuWiz's own data folder (atomically,
/// replacing only that EmuWiz file) and returns its path.
pub fn write_appended_settings(dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join("retroarch-picture-style.cfg");
    crate::atomic_write_text(&path, &appended_settings()).map_err(|e| e.to_string())?;
    Ok(path)
}

/// The style that was added to a launch, and the settings write-back to run
/// once RetroArch exits (only when RetroArch runs on a copy of the person's
/// settings).
#[derive(Debug)]
pub struct AppliedStyle {
    pub preset: VisualPreset,
    pub writeback: Option<PendingStyleWriteback>,
}

/// Settings changed during a styled session, to be kept after it ends.
#[derive(Debug)]
pub struct PendingStyleWriteback {
    pub(crate) writeback: SettingsWriteback,
    scratch_dir: PathBuf,
    /// The settings journal was written before RetroArch started, so a
    /// save that cannot finish now waits (also after a restart).
    recorded: bool,
    /// The RetroArch this launch uses and when it started, for the checks
    /// that its process has closed (set by [`Self::record`]).
    program: Option<PathBuf>,
    launched_at: Option<crate::cheat_finder::running_guard::LaunchMoment>,
}

/// Keys the style sets itself: never written back to the person's file.
pub(crate) const STYLE_OWNED_KEYS: &[&str] = &[
    "aspect_ratio_index",
    "core_options_path",
    // Not set by this launch any more, but RetroArch writes the folder it used
    // into the copy on exit when the person never named one: not a change of theirs.
    "rgui_config_directory",
    "video_shader",
    "video_shader_enable",
];

/// RetroArch's playlist and history folder settings. `default` (RetroArch's
/// own default, and what most people have) means "beside the settings file".
const HISTORY_DIRECTORIES: &[&str] = &[
    "content_favorites_directory",
    "content_history_directory",
    "content_image_history_directory",
    "content_music_history_directory",
    "content_video_history_directory",
];

fn directive_lines(seed: &str) -> bool {
    seed.lines().any(|line| {
        let t = line.trim_start();
        t.starts_with("#include") || t.starts_with("#reference")
    })
}

fn key_of(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.starts_with('#') {
        return None;
    }
    t.split_once('=').map(|(k, _)| k.trim())
}

/// The person's settings with the style's keys replaced: every other line is
/// kept exactly, so controls, video, folders and saves are as in normal Play.
fn styled_copy(seed: &str, real: &Path) -> (String, Vec<String>) {
    let mut generated = vec![(
        "aspect_ratio_index".to_string(),
        CORE_PROVIDED_ASPECT_INDEX.to_string(),
    )];
    for (key, value) in
        crate::launch::cheat_runtime_retroarch::beside_the_settings(Some(seed), real)
    {
        generated.push((key.to_string(), value));
    }
    // The shader only does anything while RetroArch's filter switch is on, and
    // it is off in every settings file RetroArch saves itself. On in this
    // launch's copy only (the person's file is never changed).
    generated.push(("video_shader_enable".to_string(), "true".to_string()));
    // `rgui_config_directory` is deliberately not set. Unset, RetroArch looks
    // for core options and per-core, folder and game overrides where it does
    // for an ordinary start, wherever `--config` points (measured with
    // RetroArch 1.21.0); naming the settings file's folder made it look in
    // the wrong place and write a stray options file there.
    // RetroArch keeps its playlists and history beside the settings file it
    // was given, which here is the launch's copy: pointed back at the
    // person's own files so a styled game is recorded in their history as
    // any other game is, and nothing is left behind in the copy's folder.
    for key in HISTORY_DIRECTORIES {
        // A folder the person named (a `~` path, an absolute path) is left
        // exactly as written: RetroArch reads this copy with the same HOME it
        // would use for their own file, so it resolves the same way. Only
        // "default" (beside the settings file) would otherwise land in the
        // copy's folder, so it is pinned to the real settings folder.
        let named = seed
            .lines()
            .rfind(|l| key_of(l) == Some(key))
            .and_then(|l| l.split_once('='))
            .map(|(_, v)| v.trim().trim_matches('"').to_string())
            .is_some_and(|v| !v.is_empty() && v != "default");
        if named {
            continue;
        }
        let Some(folder) = real.parent() else {
            continue;
        };
        generated.push((key.to_string(), folder.to_string_lossy().into_owned()));
    }
    let owned: Vec<String> = generated.iter().map(|(k, _)| k.clone()).collect();
    let mut text = String::new();
    for line in seed.lines() {
        if key_of(line).is_some_and(|k| owned.iter().any(|o| o == k)) {
            continue;
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text.push_str("# --- picture style for this launch only (EmuWiz) ---\n");
    for (key, value) in &generated {
        text.push_str(&format!("{key} = \"{value}\"\n"));
    }
    (text, owned)
}

#[cfg(test)]
pub(crate) fn styled_copy_for_test(seed: &str, real: &Path) -> (String, Vec<String>) {
    styled_copy(seed, real)
}

/// Replaces (or adds) the `--config` argument.
fn set_config_argument(arguments: &mut Vec<OsString>, config: &Path) {
    match arguments.iter().position(|a| a == "--config") {
        Some(i) if i + 1 < arguments.len() => arguments[i + 1] = config.as_os_str().to_owned(),
        _ => {
            arguments.push("--config".into());
            arguments.push(config.as_os_str().to_owned());
        }
    }
}

/// Runs RetroArch on a private copy of the person's settings and prepares
/// keeping what they change during play.
fn prepare_copy(
    seed: &str,
    real: &Path,
    shader_preset: &Path,
    output_dir: &Path,
    backup_dir: &Path,
    arguments: &mut Vec<OsString>,
    absent: bool,
) -> Result<PendingStyleWriteback, String> {
    use std::os::unix::fs::DirBuilderExt;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let scratch_dir = output_dir.join(format!("session-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(output_dir).map_err(|e| e.to_string())?;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&scratch_dir)
        .map_err(|e| e.to_string())?;
    let (text, mut owned) = styled_copy(seed, real);
    // The shader the style turns on is as temporary as its shape.
    for key in STYLE_OWNED_KEYS {
        if !owned.iter().any(|o| o == key) {
            owned.push((*key).to_string());
        }
    }
    let copy = scratch_dir.join("retroarch.cfg");
    let written = crate::atomic_write_text(&copy, &text).map_err(|e| e.to_string());
    if let Err(error) = written {
        let _ = std::fs::remove_dir(&scratch_dir);
        return Err(error);
    }
    // The copy holds the person's whole settings, sign-ins included.
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o600));
    }
    set_config_argument(arguments, &copy);
    arguments.push("--set-shader".into());
    arguments.push(shader_preset.as_os_str().to_owned());
    Ok(PendingStyleWriteback {
        writeback: SettingsWriteback {
            copy,
            real: real.to_path_buf(),
            launched: text,
            real_sha256: settings_writeback::sha256(seed.as_bytes()),
            owned,
            launch_root: scratch_dir.clone(),
            backup_dir: backup_dir.to_path_buf(),
            home: std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute()),
            // Beside the backups (EmuWiz's data folder), where Home offers
            // the player's choice.
            kept_dir: backup_dir
                .parent()
                .unwrap_or(backup_dir)
                .join(settings_writeback::kept_aside::KEPT_DIR),
            game: "this game".into(),
            // Until [`PendingStyleWriteback::with_start`] names this start's
            // own override files (the core and content are not known here),
            // none is looked at. Looking at every file below the configuration
            // folder is not an option: this style pins that folder to the
            // whole RetroArch folder (assets, shaders, overlays, autoconfig,
            // ...), which holds thousands of .cfg files and is deeper than the
            // careful reader goes, so it would keep nothing the player
            // changes. An override's value may then end up in the main file.
            override_paths: Some(Vec::new()),
            absent_at_launch: absent,
            template: if absent {
                seed.to_string()
            } else {
                String::new()
            },
        },
        scratch_dir,
        recorded: false,
        program: None,
        launched_at: None,
    })
}

/// A process's start time from `/proc` (so a reused pid is never mistaken
/// for the launched one), or `None` once it is gone.
fn process_start_time(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after_name = stat.rsplit_once(')')?.1;
    // Fields after the command name; start time is field 22 overall.
    after_name.split_whitespace().nth(19).map(str::to_string)
}

impl PendingStyleWriteback {
    /// The game's name, as the player is told about its settings.
    #[must_use]
    pub fn for_game(mut self, game: &str) -> Self {
        game.clone_into(&mut self.writeback.game);
        self
    }

    /// The core (its library name) and the content RetroArch is given: the
    /// override files this start applies are then known, so a setting that
    /// belongs to one game or core is not copied into the main settings. Call
    /// before [`Self::record`], so the journal has them too.
    #[must_use]
    pub fn with_start(mut self, core_library_name: &str, content: &Path) -> Self {
        if let Some(paths) = settings_writeback::override_paths_for(
            &self.writeback.real,
            &self.writeback.launched,
            core_library_name,
            content,
            self.writeback.home.as_deref(),
        ) {
            self.writeback.override_paths = Some(paths);
        }
        self
    }

    /// Just before RetroArch starts: the settings journal, so what is
    /// changed during play is kept even when EmuWiz is closed first.
    /// Never blocks Play: without it, changes are kept while EmuWiz runs.
    ///
    /// `Err`: the record could not be written. Then the caller must NOT start
    /// RetroArch on this copy (it holds the player's sign-in and any change
    /// they make, and nothing would remember it): call [`Self::discard`] and
    /// tell the person they can start once without the style.
    pub fn record(
        &mut self,
        program: Option<&Path>,
        launched_at: Option<crate::cheat_finder::running_guard::LaunchMoment>,
    ) -> Result<(), String> {
        self.program = program.map(Path::to_path_buf);
        self.launched_at = launched_at;
        match settings_writeback::pending::record_style(&self.writeback, program, launched_at) {
            Ok(()) => {
                self.recorded = true;
                Ok(())
            }
            Err(error) => {
                log::warn!("APOLLO: the settings record could not be written: {error}");
                Err(error)
            }
        }
    }

    /// Removes the launch's private copy (also when the launch never started).
    pub fn discard(self) {
        self.cleanup();
    }

    /// Removes the launch's own private folder: the copy and anything
    /// RetroArch kept beside it (for example an empty video history). Only a
    /// real folder this launch created (never a link, never a path outside
    /// EmuWiz's `apollo` folder) is removed.
    fn cleanup(&self) {
        let _ = std::fs::remove_file(&self.writeback.copy);
        let dir = &self.scratch_dir;
        let ours = dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("session-"))
            && std::fs::symlink_metadata(dir)
                .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
        if ours {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Waits (on its own thread, so the interface is never held) for the
    /// started process to end. That does not prove RetroArch closed (an
    /// AppImage launcher ends first; the player's own RetroArch may be
    /// open), so:
    /// * with the settings journal: the launch is handed over and the look
    ///   that finishes launches saves the settings once both are proven, and
    ///   removes the folder. Nothing is written or removed here;
    /// * without one: the same two checks are made here, repeatedly, before
    ///   anything is written; when they never pass, the copy stays in place.
    pub fn watch(self, pid: u32) {
        let started = process_start_time(pid);
        let spawned = std::thread::Builder::new()
            .name("apollo-retroarch-writeback".into())
            .spawn(move || {
                while started.is_some() && process_start_time(pid) == started {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
                if self.recorded {
                    self.hand_over();
                } else {
                    self.write_when_proven_closed();
                }
            });
        if let Err(error) = spawned {
            // The copy is left in place: RetroArch is using it.
            log::warn!("APOLLO: settings changed during play will not be kept: {error}");
        }
    }

    fn hand_over(&self) {
        for attempt in 0..5 {
            match settings_writeback::pending::hand_over_style(&self.scratch_dir) {
                Ok(()) => {
                    log::info!(
                        "APOLLO: the game's settings wait for RetroArch to be proven closed"
                    );
                    return;
                }
                Err(error) if attempt == 4 => log::warn!(
                    "APOLLO: the settings journal could not be handed over ({error}); \
                     the settings are kept and saved at the next look"
                ),
                Err(_) => std::thread::sleep(std::time::Duration::from_secs(2)),
            }
        }
    }

    /// No journal: checks like the resume pass, every few seconds for a
    /// while, before the one write; never overwrites a RetroArch that may be
    /// running. When it never passes the copy and folder stay.
    fn write_when_proven_closed(self) {
        use crate::cheat_finder::running_guard::{
            launch_retroarch_running_now, retroarch_on_own_settings,
        };
        use crate::save_snapshots::tree_restore::safety::EmulatorQuiescence;
        for _ in 0..120 {
            let closed = launch_retroarch_running_now(
                &self.scratch_dir,
                self.program.as_deref(),
                self.launched_at,
            )
            .state
                == EmulatorQuiescence::Closed;
            if closed
                && retroarch_on_own_settings(
                    &self.writeback.real,
                    std::slice::from_ref(&self.scratch_dir),
                )
                .is_ok()
            {
                // Checked again once the lock is held (it may have waited).
                let recheck = || {
                    let still_closed = launch_retroarch_running_now(
                        &self.scratch_dir,
                        self.program.as_deref(),
                        self.launched_at,
                    )
                    .state
                        == EmulatorQuiescence::Closed;
                    if !still_closed {
                        return Err("RetroArch is open again".to_string());
                    }
                    retroarch_on_own_settings(
                        &self.writeback.real,
                        std::slice::from_ref(&self.scratch_dir),
                    )
                };
                let result = settings_writeback::write_back_checked(&self.writeback, &recheck);
                log::info!("APOLLO: {}", result.words());
                if !matches!(result, settings_writeback::Writeback::NotSaved(_)) {
                    self.cleanup();
                }
                return;
            }
            std::thread::sleep(std::time::Duration::from_secs(5));
        }
        log::warn!(
            "APOLLO: RetroArch could not be proven closed, so the game's settings were not saved; \
             the copy is kept"
        );
    }
}

/// The remembered style for this game (else the system default) and its
/// shader preset in this installation. `None`: none is remembered, or it
/// cannot be shown here (logged).
pub fn remembered_retroarch_shader(
    store: &Path,
    platform_id: &str,
    game_key: Option<&str>,
    real_config: &Path,
    configured_shader_dir: Option<&Path>,
) -> Option<(VisualPreset, PathBuf)> {
    let file = match super::store::load_display_presets_at(store) {
        Ok(file) => file,
        Err(error) => {
            log::warn!("APOLLO: picture styles not applied: {error}");
            return None;
        }
    };
    let (choice, _) = super::store::effective_display_choice(
        &file,
        super::RETROARCH_EMULATOR_ID,
        platform_id,
        game_key,
    )?;
    let preset = choice.preset?;
    let capabilities = detect_retroarch_capabilities(real_config, configured_shader_dir);
    let shader = match capabilities.support(preset) {
        Ok(path) => path.to_path_buf(),
        Err(why) => {
            log::warn!(
                "APOLLO: \"{}\" picture style skipped: {why}",
                preset.label()
            );
            return None;
        }
    };
    Some((preset, shader))
}

/// Adds the remembered style for this game (else the system default) to a
/// plain RetroArch Play command. Never blocks a launch: anything that cannot
/// be read, shown or written is logged and the launch uses RetroArch's own
/// settings.
#[allow(clippy::too_many_arguments)]
pub fn apply_remembered_retroarch_style(
    store: &Path,
    output_dir: &Path,
    backup_dir: &Path,
    platform_id: &str,
    game_key: Option<&str>,
    real_config: &Path,
    configured_shader_dir: Option<&Path>,
    arguments: &mut Vec<OsString>,
) -> Option<AppliedStyle> {
    apply_remembered_retroarch_style_with_packaged(
        store,
        output_dir,
        backup_dir,
        platform_id,
        game_key,
        real_config,
        configured_shader_dir,
        arguments,
        None,
    )
}

/// [`apply_remembered_retroarch_style`], with the packaged settings file a
/// native RetroArch starts a new settings file from (`/etc/retroarch.cfg`),
/// for a player who has no settings file yet: RetroArch reads it only when it
/// makes the file itself, never when it is given `--config`, so the copy
/// starts from it. `None` for Flatpak and AppImage (they have their own).
#[allow(clippy::too_many_arguments)]
pub fn apply_remembered_retroarch_style_with_packaged(
    store: &Path,
    output_dir: &Path,
    backup_dir: &Path,
    platform_id: &str,
    game_key: Option<&str>,
    real_config: &Path,
    configured_shader_dir: Option<&Path>,
    arguments: &mut Vec<OsString>,
    packaged: Option<&Path>,
) -> Option<AppliedStyle> {
    let (preset, shader) = remembered_retroarch_shader(
        store,
        platform_id,
        game_key,
        real_config,
        configured_shader_dir,
    )?;
    let (seed, outcome) = crate::launch::cheat_runtime_retroarch::read_seed_config(real_config);
    // No settings file yet (RetroArch writes one as it closes): the game runs
    // on a copy that starts empty, and what RetroArch writes into it is
    // kept as the person's file afterwards. Only when the folder is there:
    // EmuWiz never makes the folder.
    let absent = seed.is_none()
        && matches!(
            outcome,
            crate::launch::cheat_runtime_retroarch::SeedOutcome::NoRealConfig
        )
        && real_config.parent().is_some_and(Path::is_dir);
    // The new file RetroArch would make starts from the packaged settings,
    // and saves on exit.
    let seed = if absent {
        Some(
            packaged
                .and_then(|path| crate::launch::cheat_runtime_retroarch::read_seed_config(path).0)
                .unwrap_or_default(),
        )
    } else {
        seed
    };
    // Their settings are saved on exit: run on a copy and keep what they
    // change. A settings file with `#include`/`#reference` lines cannot be
    // copied faithfully, so it takes the guarded route below.
    if let Some(seed) = seed.as_deref()
        && (absent || crate::launch::cheat_runtime_retroarch::saves_settings_on_exit(Some(seed)))
        && !directive_lines(seed)
    {
        let mut with_copy = arguments.clone();
        match prepare_copy(
            seed,
            real_config,
            &shader,
            output_dir,
            backup_dir,
            &mut with_copy,
            absent,
        ) {
            Ok(writeback) => {
                *arguments = with_copy;
                return Some(AppliedStyle {
                    preset,
                    writeback: Some(writeback),
                });
            }
            Err(error) => {
                log::warn!("APOLLO: picture style not applied: {error}");
                return None;
            }
        }
    }
    let appended = match write_appended_settings(output_dir) {
        Ok(path) => path,
        Err(error) => {
            log::warn!("APOLLO: picture style not applied: {error}");
            return None;
        }
    };
    add_retroarch_display_arguments(arguments, &shader, &appended);
    Some(AppliedStyle {
        preset,
        writeback: None,
    })
}

/// One discovered RetroArch installation and what it can show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetroArchInstallDisplay {
    pub config: PathBuf,
    pub shader_dir: Option<PathBuf>,
    pub capabilities: RetroArchDisplayCapabilities,
}

/// Discovers the RetroArch profile Play would use (read-only, local
/// folders) and what it can show. For the interface's worker thread.
pub fn discover_retroarch_display(
    profile: crate::emulator_environment::retroarch::ProfileRef,
) -> Option<RetroArchInstallDisplay> {
    use crate::emulator_environment::retroarch::{
        DiscoveryEnvironment, PathPurpose, discover_retroarch_environment,
    };
    let report = discover_retroarch_environment(
        &crate::emulator_environment::HostReadOnlyFilesystem,
        &DiscoveryEnvironment::from_process_environment(),
    )
    .ok()?;
    let found = report
        .profiles
        .iter()
        .find(|p| p.profile_kind == profile.profile_kind && p.scope == profile.scope)?;
    let real = |path: &crate::emulator_environment::EncodedPath| {
        (!path.lossy).then(|| PathBuf::from(&path.display))
    };
    let config = real(&found.config_file.path)?;
    let shader_dir = found
        .paths
        .iter()
        .find(|p| p.purpose == PathPurpose::Shaders)
        .and_then(|p| p.resolved_path.as_ref())
        .and_then(real);
    let capabilities = detect_retroarch_capabilities(&config, shader_dir.as_deref());
    Some(RetroArchInstallDisplay {
        config,
        shader_dir,
        capabilities,
    })
}

#[cfg(test)]
mod record_tests {
    use super::*;

    /// A copy whose record cannot be written is never used: `record` says so
    /// (the start then does not happen) and `discard` leaves nothing on disk.
    #[test]
    fn a_copy_without_a_record_is_refused_and_leaves_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("retroarch.cfg");
        std::fs::write(&real, "video_fullscreen = \"true\"\n").unwrap();
        let output = temp.path().join("apollo");
        let mut arguments: Vec<OsString> = Vec::new();
        let mut pending = prepare_copy(
            "video_fullscreen = \"true\"\n",
            &real,
            &temp.path().join("preset.slangp"),
            &output,
            &temp.path().join("backups"),
            &mut arguments,
            false,
        )
        .unwrap();
        let folder = pending.scratch_dir.clone();
        assert!(folder.join("retroarch.cfg").is_file());
        // The launch folder is taken away: the record cannot be written.
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(pending.record(None, None).is_err());
        assert!(!pending.recorded);
        pending.discard();
        assert!(!folder.exists());
        assert_eq!(std::fs::read_dir(&output).unwrap().count(), 0);
    }
}
