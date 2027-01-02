//! Bounded, read-only Flycast discovery and local-state inspection.
//!
//! Flycast is a consumer of core identity.  A Dreamcast product code, Naomi
//! key, filename, GDI/CDI/CHD name, VMU name, or texture/cheat directory is
//! never emitted as preservation evidence by this module.

use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use serde::Serialize;

use crate::dat::firmware_evidence::{ComputedFirmwareDigests, hash_firmware_file};
use crate::platform_evidence_fusion::evidence_lineage::{ClaimType, Representation};

pub const FLYCAST_MAX_PROFILES: usize = 16;
pub const FLYCAST_MAX_CONFIG_BYTES: u64 = 256 * 1024;
pub const FLYCAST_MAX_CHEAT_BYTES: u64 = 512 * 1024;
pub const FLYCAST_MAX_DIRECTORY_ENTRIES: usize = 10_000;
pub const FLYCAST_MAX_TEXTURE_FILES: usize = 2_048;
pub const FLYCAST_MAX_TEXTURE_DEPTH: usize = 2;
pub const FLYCAST_MAX_SAVE_CANDIDATES: usize = 128;
const FLATPAK_APP_ID: &str = "org.flycast.Flycast";
const MAX_LINES: usize = 8_192;
const MAX_LINE_BYTES: usize = 8 * 1024;
const MAX_UNKNOWN_SETTINGS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlycastInstallationType {
    Native,
    FlatpakUser,
    Portable,
    Explicit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlycastPlatform {
    Dreamcast,
    Naomi,
    Naomi2,
    Atomiswave,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlycastWarningKind {
    UnreadablePath,
    SymlinkSkipped,
    SpecialFileSkipped,
    FileTooLarge,
    InvalidUtf8,
    MalformedConfig,
    EntryLimitReached,
    FileCountLimitReached,
    DepthLimitReached,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastWarning {
    pub kind: FlycastWarningKind,
    pub path: PathBuf,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastExecutable {
    pub path: PathBuf,
    pub installation_type: FlycastInstallationType,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastProfile {
    pub profile_id: String,
    pub installation_type: FlycastInstallationType,
    pub configuration_path: PathBuf,
    pub data_path: PathBuf,
    pub eligible: bool,
    pub blocker: Option<String>,
    pub executable_candidates: Vec<FlycastExecutable>,
    pub config_path: PathBuf,
    pub system_path: PathBuf,
    pub game_settings_path: PathBuf,
    pub cheats_path: PathBuf,
    pub textures_path: PathBuf,
    pub vmu_path: PathBuf,
    pub save_states_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastProfileDiscovery {
    pub profiles: Vec<FlycastProfile>,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastProfileDiscoveryRoots {
    pub home: PathBuf,
    pub xdg_config_home: PathBuf,
    pub xdg_data_home: PathBuf,
    pub explicit_configuration_roots: Vec<PathBuf>,
    pub portable_configuration_roots: Vec<PathBuf>,
    pub explicit_executables: Vec<PathBuf>,
    pub known_version_outputs: BTreeMap<PathBuf, String>,
    pub appimage_directory: Option<PathBuf>,
}

impl FlycastProfileDiscoveryRoots {
    pub fn from_environment() -> Result<Self, FlycastDiscoveryError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or(FlycastDiscoveryError::HomeUnavailable)?;
        let xdg_config_home = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let xdg_data_home = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        let appimage_directory = env::var_os("APPIMAGE")
            .map(PathBuf::from)
            .and_then(|path| path.parent().map(Path::to_path_buf));
        Ok(Self {
            home,
            xdg_config_home,
            xdg_data_home,
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: crate::emulator_install_choice::chosen_programs("Flycast"),
            known_version_outputs: BTreeMap::new(),
            appimage_directory,
        })
    }
}

#[derive(Debug)]
pub enum FlycastDiscoveryError {
    HomeUnavailable,
}
impl std::fmt::Display for FlycastDiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HOME is not set")
    }
}
impl std::error::Error for FlycastDiscoveryError {}

/// One core-supplied disc fact.  CDI is deliberately merely represented here;
/// it is never considered preservation-equivalent to a Redump/GDI dump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastDiscContext {
    pub disc_number: u8,
    pub representation: Representation,
    pub claim: ClaimType,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FlycastGameRequest {
    pub canonical_platform: Option<String>,
    pub flycast_platform: Option<FlycastPlatform>,
    pub verified_dreamcast_product_code: Option<String>,
    pub emulator_game_key: Option<String>,
    pub disc_contexts: Vec<FlycastDiscContext>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlycastGameKeyMapping {
    VerifiedProductCode,
    EmulatorMetadataOnly,
    ConflictingEmulatorMetadata,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FlycastSettings {
    pub renderer: Option<String>,
    pub internal_resolution: Option<String>,
    pub widescreen: Option<bool>,
    pub vsync: Option<bool>,
    pub texture_filtering: Option<String>,
    pub texture_upscaling: Option<String>,
    pub per_pixel_sorting: Option<bool>,
    pub audio_backend: Option<String>,
    pub region: Option<String>,
    pub language: Option<String>,
    pub cable_type: Option<String>,
    pub network_mode: Option<String>,
    pub cheats_enabled: Option<bool>,
    pub texture_replacements_enabled: Option<bool>,
    pub controller_profile_present: Option<bool>,
    pub unknown: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastConfigInspection {
    pub path: PathBuf,
    pub exists: bool,
    pub readable: bool,
    pub settings: FlycastSettings,
    pub warnings: Vec<FlycastWarning>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlycastSystemFileState {
    /// The complete file content matches the pinned Dreamcast firmware
    /// record below. Presence or a filename alone never produces this state.
    Verified,
    PresentUnverified,
    Missing,
    Unreadable,
    NotConfigured,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastSystemHealth {
    pub dreamcast_bios: FlycastSystemFileState,
    pub dreamcast_flash: FlycastSystemFileState,
    pub arcade_system_roms: FlycastSystemFileState,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastCheatInventory {
    pub path: PathBuf,
    pub exists: bool,
    pub entries: usize,
    pub enabled_entries: usize,
    pub warnings: Vec<FlycastWarning>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastTextureInventory {
    pub path: PathBuf,
    pub present: bool,
    pub enabled: Option<bool>,
    pub file_count: usize,
    pub total_size_bytes: u64,
    pub complete: bool,
    pub warnings: Vec<FlycastWarning>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastVmuInventory {
    pub vmu_images: Vec<PathBuf>,
    pub complete: bool,
    pub warnings: Vec<FlycastWarning>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastSaveStateInventory {
    pub candidate_paths: Vec<PathBuf>,
    pub complete: bool,
    pub warnings: Vec<FlycastWarning>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastHealth {
    pub detected: bool,
    pub config_readable: bool,
    pub system: FlycastSystemHealth,
    pub game_key_mapping: FlycastGameKeyMapping,
    pub warnings: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastGameInspection {
    pub game_key: Option<String>,
    pub emulator_game_key_context: Option<String>,
    pub game_key_mapping: FlycastGameKeyMapping,
    pub identity_mismatch: Option<String>,
    pub canonical_platform: Option<String>,
    pub flycast_platform: Option<FlycastPlatform>,
    pub disc_contexts: Vec<FlycastDiscContext>,
    pub global_config: FlycastConfigInspection,
    pub per_game_config: Option<FlycastConfigInspection>,
    pub overridden_setting_keys: Vec<String>,
    pub cheats: Option<FlycastCheatInventory>,
    pub textures: Option<FlycastTextureInventory>,
    pub vmu: FlycastVmuInventory,
    pub save_states: Option<FlycastSaveStateInventory>,
    pub health: FlycastHealth,
}

#[derive(Clone)]
struct Candidate {
    kind: FlycastInstallationType,
    config: PathBuf,
    data: PathBuf,
}

/// Uses only known XDG/Flatpak locations and exact caller-provided roots.
pub fn discover_flycast_profiles(roots: &FlycastProfileDiscoveryRoots) -> FlycastProfileDiscovery {
    let mut candidates = vec![
        Candidate {
            kind: FlycastInstallationType::Native,
            config: roots.xdg_config_home.join("flycast"),
            data: roots.xdg_data_home.join("flycast"),
        },
        Candidate {
            kind: FlycastInstallationType::FlatpakUser,
            config: roots
                .home
                .join(".var/app")
                .join(FLATPAK_APP_ID)
                .join("config/flycast"),
            data: roots
                .home
                .join(".var/app")
                .join(FLATPAK_APP_ID)
                .join("data/flycast"),
        },
    ];
    candidates.extend(
        roots
            .portable_configuration_roots
            .iter()
            .cloned()
            .map(|config| Candidate {
                kind: FlycastInstallationType::Portable,
                data: config.join("data"),
                config,
            }),
    );
    candidates.extend(
        roots
            .explicit_configuration_roots
            .iter()
            .cloned()
            .map(|config| Candidate {
                kind: FlycastInstallationType::Explicit,
                data: config.join("data"),
                config,
            }),
    );
    if let Some(root) = &roots.appimage_directory {
        candidates.push(Candidate {
            kind: FlycastInstallationType::Portable,
            config: root.join("flycast"),
            data: root.join("data"),
        });
    }
    candidates.sort_by(|a, b| a.config.cmp(&b.config));
    candidates.dedup_by(|a, b| a.config == b.config);
    let executables = discover_executables(roots);
    let profiles = candidates
        .into_iter()
        .filter(|candidate| {
            candidate.config.exists()
                || matches!(
                    candidate.kind,
                    FlycastInstallationType::Explicit | FlycastInstallationType::Portable
                )
                // An installed native Flycast that has never been opened has
                // no settings folder yet. Keep its profile (ineligible, with
                // that reason) so Blue can say so instead of hiding Flycast.
                || (candidate.kind == FlycastInstallationType::Native
                    && executables
                        .iter()
                        .any(|e| e.installation_type == FlycastInstallationType::Native))
        })
        .take(FLYCAST_MAX_PROFILES)
        .map(|candidate| profile(candidate, &executables))
        .collect();
    FlycastProfileDiscovery {
        profiles,
        complete: true,
    }
}

pub fn parse_flycast_version(output: &str) -> Option<String> {
    let text = output.trim();
    let index = text.to_ascii_lowercase().find("flycast")?;
    let tail = text[index + 7..]
        .trim_start()
        .strip_prefix('v')
        .unwrap_or(text[index + 7..].trim_start());
    let version: String = tail
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    (version.split('.').count() >= 2).then_some(version)
}

pub fn inspect_flycast_game(
    profile: &FlycastProfile,
    request: &FlycastGameRequest,
) -> FlycastGameInspection {
    let global_config = inspect_config(&profile.config_path);
    let (game_key, mapping, mismatch) = select_game_key(request);
    let per_game_config = game_key.as_ref().and_then(|key| {
        let path = profile.game_settings_path.join(format!("{key}.cfg"));
        is_regular_file(&path).then(|| inspect_config(&path))
    });
    let overrides = per_game_config
        .as_ref()
        .map(|config| differing_keys(&global_config.settings, &config.settings))
        .unwrap_or_default();
    let cheats = game_key
        .as_ref()
        .map(|key| inspect_cheats(&profile.cheats_path.join(format!("{key}.cht"))));
    let textures = game_key.as_ref().map(|key| {
        inspect_textures(
            &profile.textures_path.join(key),
            global_config.settings.texture_replacements_enabled,
        )
    });
    let vmu = inspect_vmu(&profile.vmu_path);
    let save_states = game_key
        .as_ref()
        .map(|key| inspect_saves(&profile.save_states_path, key));
    let system = inspect_system(profile);
    let mut warnings: Vec<String> = global_config
        .warnings
        .iter()
        .map(|warning| warning.detail.clone())
        .collect();
    if let Some(mismatch) = &mismatch {
        warnings.push(mismatch.clone());
    }
    let health = FlycastHealth {
        detected: profile.eligible || !profile.executable_candidates.is_empty(),
        config_readable: global_config.readable,
        system,
        game_key_mapping: mapping,
        warnings,
    };
    FlycastGameInspection {
        game_key,
        emulator_game_key_context: request.emulator_game_key.clone(),
        game_key_mapping: mapping,
        identity_mismatch: mismatch,
        canonical_platform: request.canonical_platform.clone(),
        flycast_platform: request.flycast_platform,
        disc_contexts: request.disc_contexts.iter().take(32).cloned().collect(),
        global_config,
        per_game_config,
        overridden_setting_keys: overrides,
        cheats,
        textures,
        vmu,
        save_states,
        health,
    }
}

fn profile(candidate: Candidate, executables: &[FlycastExecutable]) -> FlycastProfile {
    let config_path = candidate.config.join("emu.cfg");
    let blocker = if !candidate.config.is_absolute() {
        Some("configuration path is not absolute".to_string())
    } else if !candidate.config.exists() && fs::symlink_metadata(&candidate.config).is_err() {
        Some(FLYCAST_NOT_SET_UP.to_string())
    } else if !is_real_directory(&candidate.config) {
        Some("configuration directory is absent, unsafe, or not a real directory".to_string())
    } else if !is_regular_file(&config_path) {
        Some("emu.cfg was not found as a regular file".to_string())
    } else {
        None
    };
    FlycastProfile {
        profile_id: format!("flycast:{}", candidate.config.display()),
        installation_type: candidate.kind,
        configuration_path: candidate.config.clone(),
        data_path: candidate.data.clone(),
        eligible: blocker.is_none(),
        blocker,
        executable_candidates: executables.to_vec(),
        config_path,
        system_path: if cfg!(target_os = "linux")
            && candidate.kind == FlycastInstallationType::Native
        {
            candidate.data.clone()
        } else {
            candidate.data.join("data")
        },
        game_settings_path: candidate.data.join("gamesettings"),
        cheats_path: candidate.data.join("cheats"),
        textures_path: candidate.data.join("tex"),
        // Flycast writes its cards straight into its data folder unless
        // `Dreamcast.VMUPath` names another.
        vmu_path: crate::memory_card_manager::discovery::flycast_vmu_path(
            &candidate.config.join("emu.cfg"),
        )
        .unwrap_or_else(|| candidate.data.clone()),
        save_states_path: candidate.data.join("states"),
    }
}

/// The installation the player chose in Emulator Setup wins over every other
/// one found; see [`crate::emulator_install_choice::prefer_chosen`].
fn discover_executables(roots: &FlycastProfileDiscoveryRoots) -> Vec<FlycastExecutable> {
    crate::emulator_install_choice::prefer_chosen(
        "Flycast",
        discover_executables_all(roots),
        |executable| &executable.path,
    )
}

fn discover_executables_all(roots: &FlycastProfileDiscoveryRoots) -> Vec<FlycastExecutable> {
    let mut paths = roots.explicit_executables.clone();
    if let Some(root) = &roots.appimage_directory {
        paths.extend([
            root.join("Flycast.AppImage"),
            root.join("flycast.AppImage"),
            root.join("flycast"),
        ]);
    }
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path).take(128) {
            paths.push(directory.join("flycast"));
        }
    }
    paths.extend(discover_user_appimages(&roots.home));
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .filter(|path| is_regular_file(path))
        // A copy chosen in Emulator Setup keeps the type its location gives
        // it (Portable beside `$APPIMAGE`, Native otherwise): no profile is
        // ever `Explicit` unless a settings folder was given explicitly, so
        // typing the chosen program `Explicit` left it bound to nothing and
        // choosing Flycast stopped it from starting. Only a program set by
        // hand is `Explicit` (see `emulator_install_choice::set_by_hand`).
        .map(|path| FlycastExecutable {
            // With a settings folder given explicitly, its `Explicit` profile is
            // the one that runs, so every listed program, the chosen one too,
            // is `Explicit` for it.
            installation_type: if crate::emulator_install_choice::set_by_hand(
                "Flycast",
                &path,
                &roots.explicit_executables,
            ) || (!roots.explicit_configuration_roots.is_empty()
                && roots.explicit_executables.contains(&path))
            {
                FlycastInstallationType::Explicit
            } else if roots
                .appimage_directory
                .as_ref()
                .is_some_and(|root| path.starts_with(root))
            {
                FlycastInstallationType::Portable
            } else {
                FlycastInstallationType::Native
            },
            version: roots
                .known_version_outputs
                .get(&path)
                .and_then(|text| parse_flycast_version(text)),
            path,
        })
        .collect()
}

/// Profile blocker for an installed Flycast that has never been opened.
pub const FLYCAST_NOT_SET_UP: &str = "Flycast is installed but has not been set up yet: open Flycast once so it creates its settings, then recheck";

/// Fixed per-user folders where a downloaded Flycast AppImage normally
/// lives. Only these exact directories are listed (never recursively).
pub const FLYCAST_APPIMAGE_DIRECTORIES: [&str; 6] = [
    "Applications",
    "Applications/Flycast",
    "Applications/emulators",
    "AppImages",
    ".local/bin",
    "bin",
];
const FLYCAST_APPIMAGE_MAX_ENTRIES: usize = 512;

/// The official upstream release is a type-2 AppImage named like
/// `flycast-x86_64-2.7.AppImage`. It reads and writes the same native XDG
/// roots as a distro build (it is not sandboxed), so it binds to the Native
/// profile. Only regular, non-symlink files whose name starts with `flycast`
/// and ends with `.AppImage` (any case) are considered.
fn discover_user_appimages(home: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for relative in FLYCAST_APPIMAGE_DIRECTORIES {
        let Ok(entries) = fs::read_dir(home.join(relative)) else {
            continue;
        };
        for entry in entries.take(FLYCAST_APPIMAGE_MAX_ENTRIES).flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let lower = name.to_ascii_lowercase();
            if lower.starts_with("flycast") && lower.ends_with(".appimage") {
                found.push(entry.path());
            }
        }
    }
    found
}

/// Whether `path` is a type-2 AppImage (ELF with `AI\x02` at offset 8).
pub fn is_appimage_executable(path: &Path) -> bool {
    use std::io::Read;
    let mut header = [0u8; 11];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok_and(|()| &header[..4] == b"\x7fELF" && &header[8..11] == b"AI\x02")
}

fn normalize_key(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')))
    .then(|| value.to_ascii_uppercase())
}
fn select_game_key(
    request: &FlycastGameRequest,
) -> (Option<String>, FlycastGameKeyMapping, Option<String>) {
    let verified = request
        .verified_dreamcast_product_code
        .as_deref()
        .and_then(normalize_key);
    let emulator = request.emulator_game_key.as_deref().and_then(normalize_key);
    match (verified, emulator) {
        (Some(v), Some(e)) if v != e => (
            Some(v.clone()),
            FlycastGameKeyMapping::ConflictingEmulatorMetadata,
            Some(format!(
                "Flycast game key {e} conflicts with authoritative product code {v}"
            )),
        ),
        (Some(v), _) => (Some(v), FlycastGameKeyMapping::VerifiedProductCode, None),
        (None, Some(e)) => (Some(e), FlycastGameKeyMapping::EmulatorMetadataOnly, None),
        _ => (None, FlycastGameKeyMapping::Unavailable, None),
    }
}

fn inspect_config(path: &Path) -> FlycastConfigInspection {
    let exists = path.exists();
    let mut warnings = Vec::new();
    let Some(text) = read_text(path, FLYCAST_MAX_CONFIG_BYTES, &mut warnings) else {
        return FlycastConfigInspection {
            path: path.to_path_buf(),
            exists,
            readable: false,
            settings: FlycastSettings::default(),
            warnings,
        };
    };
    let settings = parse_settings(&text, path, &mut warnings);
    FlycastConfigInspection {
        path: path.to_path_buf(),
        exists,
        readable: true,
        settings,
        warnings,
    }
}
fn parse_settings(text: &str, path: &Path, warnings: &mut Vec<FlycastWarning>) -> FlycastSettings {
    let mut settings = FlycastSettings::default();
    for (index, raw) in text.lines().enumerate() {
        if index >= MAX_LINES {
            warn(
                warnings,
                FlycastWarningKind::EntryLimitReached,
                path,
                "configuration line limit reached",
            );
            break;
        }
        if raw.len() > MAX_LINE_BYTES {
            warn(
                warnings,
                FlycastWarningKind::FileTooLarge,
                path,
                "configuration line too long",
            );
            continue;
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            warn(
                warnings,
                FlycastWarningKind::MalformedConfig,
                path,
                "setting has no '=' separator",
            );
            continue;
        };
        apply_setting(&mut settings, key.trim(), value.trim());
    }
    settings
}
fn apply_setting(settings: &mut FlycastSettings, key: &str, value: &str) {
    let key = key.to_ascii_lowercase();
    let boolean = parse_bool(value);
    match key.as_str() {
        "renderer" | "rend" => settings.renderer = Some(value.to_string()),
        "resolution" | "internal_resolution" => {
            settings.internal_resolution = Some(value.to_string())
        }
        "widescreen" => settings.widescreen = boolean,
        "vsync" => settings.vsync = boolean,
        "texture_filtering" => settings.texture_filtering = Some(value.to_string()),
        "texture_upscaling" => settings.texture_upscaling = Some(value.to_string()),
        "per_pixel" | "per_pixel_sorting" => settings.per_pixel_sorting = boolean,
        "audio_backend" => settings.audio_backend = Some(value.to_string()),
        "region" => settings.region = Some(value.to_string()),
        "language" => settings.language = Some(value.to_string()),
        "cable" | "cable_type" => settings.cable_type = Some(value.to_string()),
        "network" | "network_mode" => settings.network_mode = Some(value.to_string()),
        "cheats" | "cheats_enabled" => settings.cheats_enabled = boolean,
        "texture_replacements" | "texture_replacements_enabled" => {
            settings.texture_replacements_enabled = boolean
        }
        "controller_profile" => settings.controller_profile_present = Some(!value.is_empty()),
        _ if settings.unknown.len() < MAX_UNKNOWN_SETTINGS => {
            settings.unknown.insert(key, value.to_string());
        }
        _ => {}
    }
}
fn parse_bool(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "enabled" => Some(true),
        "0" | "false" | "no" | "off" | "disabled" => Some(false),
        _ => None,
    }
}
fn differing_keys(global: &FlycastSettings, game: &FlycastSettings) -> Vec<String> {
    let a = flatten(global);
    let b = flatten(game);
    b.into_iter()
        .filter_map(|(key, value)| (a.get(&key) != Some(&value)).then_some(key))
        .collect()
}
fn flatten(settings: &FlycastSettings) -> BTreeMap<String, String> {
    let mut result = settings.unknown.clone();
    for (key, value) in [
        ("renderer", settings.renderer.clone()),
        ("internal_resolution", settings.internal_resolution.clone()),
        ("texture_filtering", settings.texture_filtering.clone()),
        ("texture_upscaling", settings.texture_upscaling.clone()),
        ("audio_backend", settings.audio_backend.clone()),
        ("region", settings.region.clone()),
        ("language", settings.language.clone()),
        ("cable_type", settings.cable_type.clone()),
        ("network_mode", settings.network_mode.clone()),
    ] {
        if let Some(value) = value {
            result.insert(key.to_string(), value);
        }
    }
    result
}

fn inspect_system(profile: &FlycastProfile) -> FlycastSystemHealth {
    let bios = state(
        &profile.system_path.join("dc_boot.bin"),
        TRUSTED_DC_BOOT_BIN,
    );
    let flash = state(
        &profile.system_path.join("dc_flash.bin"),
        TRUSTED_DC_FLASH_BIN,
    );
    let arcade = if is_real_directory(&profile.system_path) {
        FlycastSystemFileState::Unknown
    } else {
        FlycastSystemFileState::NotConfigured
    };
    FlycastSystemHealth {
        dreamcast_bios: bios,
        dreamcast_flash: flash,
        arcade_system_roms: arcade,
    }
}

/// Only the Dreamcast BIOS answer of [`inspect_flycast_game`]
/// (`health.system.dreamcast_bios`), which never depends on the game: the
/// same check of the profile's `dc_boot.bin`, without the configuration,
/// cheats, textures, VMU and save-state reads the full inspection also does.
/// The launch planner asks this on every readiness refresh.
pub fn flycast_profile_dreamcast_bios(profile: &FlycastProfile) -> FlycastSystemFileState {
    state(
        &profile.system_path.join("dc_boot.bin"),
        TRUSTED_DC_BOOT_BIN,
    )
}

/// The file [`flycast_profile_dreamcast_bios`] reads its answer from. A
/// caller that keeps the answer can watch it to learn when to ask again.
pub fn flycast_profile_dreamcast_bios_inputs(profile: &FlycastProfile) -> Vec<PathBuf> {
    vec![profile.system_path.join("dc_boot.bin")]
}
/// The trusted content identities used by Flycast's own public system-file
/// documentation/catalogue. These are metadata only; EmuWiz never bundles or
/// downloads firmware bytes. The two sources agree on these complete
/// size/CRC32/MD5/SHA-1 identities:
///
/// - libretro/docs `docs/library/flycast.md` (Dreamcast BIOS table)
/// - libretro/retroarch_system (Dreamcast BIOS catalogue)
///
/// `dc_boot.bin` is the strict launch requirement for this adapter. Flycast
/// documents the Dreamcast BIOS as optional because HLE/no-BIOS operation is
/// possible, but EmuWiz's verified native-launch path intentionally requires
/// the real boot ROM. `dc_flash.bin` is verified when present for diagnostics;
/// its absence does not block this path because Flycast does not require it to
/// start a Dreamcast title.
const TRUSTED_DC_BOOT_BIN: TrustedFlycastFirmware = TrustedFlycastFirmware {
    size_bytes: 2_097_152,
    crc32: "89f2b1a1",
    md5: "e10c53c2f8b90bab96ead2d368858623",
    sha1: "8951d1bb219ab2ff8583033d2119c899cc81f18c",
};

const TRUSTED_DC_FLASH_BIN: TrustedFlycastFirmware = TrustedFlycastFirmware {
    size_bytes: 131_072,
    crc32: "c611b498",
    md5: "0a93f7940c455905bea6e392dfde92a4",
    sha1: "94d44d7f9529ec1642ba3771ed3c5f756d5bc872",
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TrustedFlycastFirmware {
    size_bytes: u64,
    crc32: &'static str,
    md5: &'static str,
    sha1: &'static str,
}

fn state(path: &Path, trusted: TrustedFlycastFirmware) -> FlycastSystemFileState {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return FlycastSystemFileState::Unreadable;
        }
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return FlycastSystemFileState::Unreadable,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return FlycastSystemFileState::Missing;
        }
        Err(_) => return FlycastSystemFileState::Unreadable,
    };

    match hash_firmware_file(path, 16 * 1024 * 1024, 256 * 1024) {
        Ok(digests) if matches_trusted_firmware(&digests, trusted) => {
            FlycastSystemFileState::Verified
        }
        Ok(_) => FlycastSystemFileState::PresentUnverified,
        Err(_) if metadata.is_file() => FlycastSystemFileState::PresentUnverified,
        Err(_) => FlycastSystemFileState::Unreadable,
    }
}

fn matches_trusted_firmware(
    digests: &ComputedFirmwareDigests,
    trusted: TrustedFlycastFirmware,
) -> bool {
    digests.size_bytes == trusted.size_bytes
        && digests.crc32.eq_ignore_ascii_case(trusted.crc32)
        && digests.md5.eq_ignore_ascii_case(trusted.md5)
        && digests.sha1.eq_ignore_ascii_case(trusted.sha1)
}

#[cfg(test)]
fn trusted_digests_fixture(trusted: TrustedFlycastFirmware) -> ComputedFirmwareDigests {
    ComputedFirmwareDigests {
        size_bytes: trusted.size_bytes,
        crc32: trusted.crc32.to_string(),
        md5: trusted.md5.to_string(),
        sha1: trusted.sha1.to_string(),
    }
}

#[cfg(test)]
fn state_from_digests(
    digests: Result<ComputedFirmwareDigests, ()>,
    trusted: TrustedFlycastFirmware,
) -> FlycastSystemFileState {
    match digests {
        Ok(digests) if matches_trusted_firmware(&digests, trusted) => {
            FlycastSystemFileState::Verified
        }
        Ok(_) => FlycastSystemFileState::PresentUnverified,
        Err(()) => FlycastSystemFileState::Unreadable,
    }
}

fn inspect_cheats(path: &Path) -> FlycastCheatInventory {
    let exists = path.exists();
    let mut warnings = Vec::new();
    let Some(text) = read_text(path, FLYCAST_MAX_CHEAT_BYTES, &mut warnings) else {
        return FlycastCheatInventory {
            path: path.to_path_buf(),
            exists,
            entries: 0,
            enabled_entries: 0,
            warnings,
        };
    };
    let mut entries = 0;
    let mut enabled_entries = 0;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            entries += 1;
        }
        if line.to_ascii_lowercase().starts_with("enabled=") && parse_bool(&line[8..]) == Some(true)
        {
            enabled_entries += 1;
        }
    }
    FlycastCheatInventory {
        path: path.to_path_buf(),
        exists,
        entries,
        enabled_entries,
        warnings,
    }
}
fn inspect_textures(path: &Path, enabled: Option<bool>) -> FlycastTextureInventory {
    let mut out = FlycastTextureInventory {
        path: path.to_path_buf(),
        present: is_real_directory(path),
        enabled,
        file_count: 0,
        total_size_bytes: 0,
        complete: true,
        warnings: Vec::new(),
    };
    if !out.present {
        return out;
    }
    let mut todo = VecDeque::from([(path.to_path_buf(), 0usize)]);
    let mut visited = 0;
    while let Some((dir, depth)) = todo.pop_front() {
        let Ok(entries) = fs::read_dir(&dir) else {
            out.complete = false;
            continue;
        };
        for entry in entries.flatten() {
            if visited >= FLYCAST_MAX_DIRECTORY_ENTRIES {
                out.complete = false;
                return out;
            }
            visited += 1;
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                out.complete = false;
                continue;
            };
            if meta.file_type().is_symlink() {
                warn(
                    &mut out.warnings,
                    FlycastWarningKind::SymlinkSkipped,
                    &path,
                    "symlink was not followed",
                )
            } else if meta.is_file() {
                if out.file_count >= FLYCAST_MAX_TEXTURE_FILES {
                    out.complete = false;
                    return out;
                }
                out.file_count += 1;
                out.total_size_bytes = out.total_size_bytes.saturating_add(meta.len())
            } else if meta.is_dir() && depth < FLYCAST_MAX_TEXTURE_DEPTH {
                todo.push_back((path, depth + 1))
            } else if meta.is_dir() {
                out.complete = false;
                warn(
                    &mut out.warnings,
                    FlycastWarningKind::DepthLimitReached,
                    &path,
                    "texture depth limit reached",
                )
            }
        }
    }
    out
}
fn inspect_vmu(path: &Path) -> FlycastVmuInventory {
    let mut out = FlycastVmuInventory {
        vmu_images: Vec::new(),
        complete: true,
        warnings: Vec::new(),
    };
    if !is_real_directory(path) {
        return out;
    }
    let Ok(entries) = fs::read_dir(path) else {
        out.complete = false;
        return out;
    };
    for (i, entry) in entries.flatten().enumerate() {
        if i >= FLYCAST_MAX_DIRECTORY_ENTRIES {
            out.complete = false;
            break;
        }
        let path = entry.path();
        // The data folder holds other things too: list only cards.
        if crate::memory_card_manager::discovery::sniff_format(&path)
            == crate::memory_card_manager::CardFormat::DreamcastVmu
        {
            out.vmu_images.push(path)
        }
    }
    out.vmu_images.sort();
    out
}
fn inspect_saves(path: &Path, key: &str) -> FlycastSaveStateInventory {
    let mut out = FlycastSaveStateInventory {
        candidate_paths: Vec::new(),
        complete: true,
        warnings: Vec::new(),
    };
    if !is_real_directory(path) {
        return out;
    }
    let Ok(entries) = fs::read_dir(path) else {
        out.complete = false;
        return out;
    };
    for (i, entry) in entries.flatten().enumerate() {
        if i >= FLYCAST_MAX_DIRECTORY_ENTRIES
            || out.candidate_paths.len() >= FLYCAST_MAX_SAVE_CANDIDATES
        {
            out.complete = false;
            break;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
            && entry
                .file_name()
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with(key)
        {
            out.candidate_paths.push(path)
        }
    }
    out.candidate_paths.sort();
    out
}
fn read_text(path: &Path, max: u64, warnings: &mut Vec<FlycastWarning>) -> Option<String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            warn(
                warnings,
                FlycastWarningKind::UnreadablePath,
                path,
                format!("cannot inspect file: {error}"),
            );
            return None;
        }
    };
    if meta.file_type().is_symlink() {
        warn(
            warnings,
            FlycastWarningKind::SymlinkSkipped,
            path,
            "symlink was not followed",
        );
        return None;
    }
    if !meta.is_file() {
        warn(
            warnings,
            FlycastWarningKind::SpecialFileSkipped,
            path,
            "non-regular file was skipped",
        );
        return None;
    }
    if meta.len() > max {
        warn(
            warnings,
            FlycastWarningKind::FileTooLarge,
            path,
            "file exceeds bound",
        );
        return None;
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    opts.custom_flags(libc::O_NOFOLLOW);
    let mut file = opts.open(path).ok()?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.by_ref().take(max + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > max {
        warn(
            warnings,
            FlycastWarningKind::FileTooLarge,
            path,
            "file grew beyond bound",
        );
        return None;
    }
    match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(error) => {
            warn(
                warnings,
                FlycastWarningKind::InvalidUtf8,
                path,
                "invalid UTF-8 replaced",
            );
            Some(String::from_utf8_lossy(error.as_bytes()).into_owned())
        }
    }
}
fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}
fn is_real_directory(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}
fn warn(
    w: &mut Vec<FlycastWarning>,
    kind: FlycastWarningKind,
    path: &Path,
    detail: impl Into<String>,
) {
    w.push(FlycastWarning {
        kind,
        path: path.to_path_buf(),
        detail: detail.into(),
    })
}

// ---------------------------------------------------------------------------
// Native launch binding
// ---------------------------------------------------------------------------
//
// Deliberately narrower than `duckstation_local`'s own binding resolver: this
// makes no claim at all about which configuration directory a bare Flycast
// invocation will read (DuckStation's resolver exists specifically to prove
// that, because DuckStation's current CLI has no directory-override flag and
// silently resolves a single implicit user directory - see that module's own
// "Native launch binding" doc comment for the proven upstream rule). No
// equivalent upstream research exists in this codebase for Flycast, and
// fabricating one would be worse than not claiming it: this resolver only
// ever asserts "this exact profile is eligible and exactly one safe
// executable is associated with it", never anything about where Flycast
// itself will read its configuration from at runtime.

/// Facts identifying exactly which local Flycast executable a launch would
/// use - never a command line. Unlike
/// [`crate::patch_manager::DuckStationNativeLaunchBinding`], there is no
/// `user_directory_mode` field: see this section's own doc comment for why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastNativeLaunchBinding {
    pub executable: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FlycastLaunchBlockerKind {
    /// The profile itself reports `eligible: false`.
    ProfileIneligible,
    /// No discovered executable is associated with this profile's
    /// installation type.
    ExecutableMissing,
    /// More than one viable executable candidate matches the profile and no
    /// authority distinguishes them.
    AmbiguousExecutable,
    /// A candidate executable exists but is a symlink, not a regular file,
    /// or is not an absolute path.
    ExecutableUnsafe,
    /// A candidate executable exists as a regular file but lacks the
    /// executable permission bit.
    ExecutableNotExecutable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlycastLaunchBlocker {
    pub kind: FlycastLaunchBlockerKind,
    pub detail: String,
}

fn flycast_launch_blocker(
    kind: FlycastLaunchBlockerKind,
    detail: impl Into<String>,
) -> FlycastLaunchBlocker {
    FlycastLaunchBlocker {
        kind,
        detail: detail.into(),
    }
}

/// Freshly revalidates `profile` and either proves a launch binding or
/// returns a structured blocker. Pure and read-only: inspects only
/// filesystem metadata, never spawns a process or writes configuration.
/// Safe - and intended - to call again at future launch time.
pub fn resolve_flycast_native_launch_binding(
    profile: &FlycastProfile,
) -> Result<FlycastNativeLaunchBinding, FlycastLaunchBlocker> {
    if !profile.eligible {
        return Err(flycast_launch_blocker(
            FlycastLaunchBlockerKind::ProfileIneligible,
            "profile is not eligible",
        ));
    }
    let matching: Vec<&FlycastExecutable> = profile
        .executable_candidates
        .iter()
        .filter(|candidate| candidate.installation_type == profile.installation_type)
        .collect();
    if matching.is_empty() {
        return Err(flycast_launch_blocker(
            FlycastLaunchBlockerKind::ExecutableMissing,
            "no discovered executable is associated with this profile's installation type",
        ));
    }
    let mut valid = Vec::new();
    let mut last_error = None;
    for candidate in matching {
        match validate_native_flycast_executable(&candidate.path) {
            Ok(()) => valid.push(candidate.path.clone()),
            Err(error) => last_error = Some(error),
        }
    }
    match valid.len() {
        0 => Err(last_error.expect("at least one candidate was inspected")),
        1 => Ok(FlycastNativeLaunchBinding {
            executable: valid.into_iter().next().expect("length checked above"),
        }),
        count => Err(flycast_launch_blocker(
            FlycastLaunchBlockerKind::AmbiguousExecutable,
            format!(
                "{count} viable executables match this profile and none is distinguished as \
                 authoritative"
            ),
        )),
    }
}

fn validate_native_flycast_executable(path: &Path) -> Result<(), FlycastLaunchBlocker> {
    if !path.is_absolute() {
        return Err(flycast_launch_blocker(
            FlycastLaunchBlockerKind::ExecutableUnsafe,
            format!("{} is not an absolute path", path.display()),
        ));
    }
    let metadata = fs::symlink_metadata(path).map_err(|_| {
        flycast_launch_blocker(
            FlycastLaunchBlockerKind::ExecutableMissing,
            format!("{} does not exist", path.display()),
        )
    })?;
    if metadata.file_type().is_symlink() {
        return Err(flycast_launch_blocker(
            FlycastLaunchBlockerKind::ExecutableUnsafe,
            format!("{} is a symlink", path.display()),
        ));
    }
    if !metadata.is_file() {
        return Err(flycast_launch_blocker(
            FlycastLaunchBlockerKind::ExecutableUnsafe,
            format!("{} is not a regular file", path.display()),
        ));
    }
    #[cfg(unix)]
    if metadata.permissions().mode() & 0o111 == 0 {
        return Err(flycast_launch_blocker(
            FlycastLaunchBlockerKind::ExecutableNotExecutable,
            format!("{} is not executable", path.display()),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    fn roots(t: &TempDir) -> FlycastProfileDiscoveryRoots {
        FlycastProfileDiscoveryRoots {
            home: t.path().join("home"),
            xdg_config_home: t.path().join("config"),
            xdg_data_home: t.path().join("data"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: BTreeMap::new(),
            appimage_directory: None,
        }
    }
    #[cfg(unix)]
    #[test]
    fn user_appimage_binds_the_native_profile_and_unopened_flycast_explains_itself() {
        use std::os::unix::fs::PermissionsExt;
        let t = TempDir::new().unwrap();
        let r = roots(&t);
        let dir = r.home.join("Applications/Flycast");
        fs::create_dir_all(&dir).unwrap();
        let image = dir.join("flycast-x86_64-2.7.AppImage");
        let mut bytes = b"\x7fELF\x02\x01\x01\x00AI\x02".to_vec();
        bytes.resize(64, 0);
        fs::write(&image, &bytes).unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        // Neither a symlink nor an unrelated AppImage is a Flycast candidate.
        std::os::unix::fs::symlink(&image, dir.join("flycast-link.AppImage")).unwrap();
        fs::write(dir.join("Other.AppImage"), &bytes).unwrap();
        assert!(is_appimage_executable(&image));

        // Installed but never opened: the native profile is listed with the
        // specific reason instead of disappearing.
        let discovery = discover_flycast_profiles(&r);
        let native: Vec<_> = discovery
            .profiles
            .iter()
            .filter(|p| p.installation_type == FlycastInstallationType::Native)
            .collect();
        assert_eq!(native.len(), 1);
        assert!(!native[0].eligible);
        assert_eq!(native[0].blocker.as_deref(), Some(FLYCAST_NOT_SET_UP));
        assert_eq!(
            native[0]
                .executable_candidates
                .iter()
                .map(|e| e.path.clone())
                .collect::<Vec<_>>(),
            vec![image.clone()]
        );

        // After Flycast creates its settings the AppImage is the binding.
        write(&r.xdg_config_home.join("flycast"), "[config]\n");
        let discovery = discover_flycast_profiles(&r);
        let native = discovery
            .profiles
            .iter()
            .find(|p| p.installation_type == FlycastInstallationType::Native)
            .unwrap();
        assert!(native.eligible);
        assert_eq!(
            resolve_flycast_native_launch_binding(native)
                .unwrap()
                .executable,
            image
        );
    }
    /// Choosing the AppImage in Emulator Setup keeps it Play's binding: it
    /// was typed `Explicit`, which no profile is, and Play was refused with
    /// "no discovered executable is associated with this profile".
    #[cfg(unix)]
    #[test]
    fn a_chosen_flycast_appimage_still_binds_the_native_profile() {
        use crate::emulator_install_choice::{Choice, set_in_memory_for_test, test_guard};
        use std::os::unix::fs::PermissionsExt;
        let _guard = test_guard();
        let t = TempDir::new().unwrap();
        let mut r = roots(&t);
        let dir = r.home.join("Applications/Flycast");
        fs::create_dir_all(&dir).unwrap();
        let image = dir.join("flycast-x86_64-2.7.AppImage");
        let mut bytes = b"\x7fELF\x02\x01\x01\x00AI\x02".to_vec();
        bytes.resize(64, 0);
        fs::write(&image, &bytes).unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        write(&r.xdg_config_home.join("flycast"), "[config]\n");
        set_in_memory_for_test(
            "Flycast",
            Some(Choice::Path {
                path: image.clone(),
            }),
        );
        // What `from_environment` reads from the choice.
        r.explicit_executables = vec![image.clone()];
        let discovery = discover_flycast_profiles(&r);
        let native = discovery
            .profiles
            .iter()
            .find(|p| p.installation_type == FlycastInstallationType::Native)
            .unwrap();
        assert!(native.eligible);
        assert_eq!(
            resolve_flycast_native_launch_binding(native)
                .unwrap()
                .executable,
            image
        );
        set_in_memory_for_test("Flycast", None);
        // Renamed since, with a link left under the chosen name: still it.
        let renamed = dir.join("Flycast.AppImage");
        fs::rename(&image, &renamed).unwrap();
        std::os::unix::fs::symlink("Flycast.AppImage", &image).unwrap();
        set_in_memory_for_test("Flycast", Some(Choice::Path { path: image }));
        r.explicit_executables = crate::emulator_install_choice::chosen_programs("Flycast");
        let discovery = discover_flycast_profiles(&r);
        set_in_memory_for_test("Flycast", None);
        let native = (discovery.profiles.iter())
            .find(|p| p.installation_type == FlycastInstallationType::Native)
            .unwrap();
        assert_eq!(
            resolve_flycast_native_launch_binding(native)
                .unwrap()
                .executable,
            fs::canonicalize(&renamed).unwrap()
        );
    }
    /// Flycast's pages (cheats, BIOS guidance and Play all take the profile
    /// Play binds) never use the native Flycast folder for a chosen Flatpak:
    /// no profile binds until another copy is chosen.
    #[cfg(unix)]
    #[test]
    fn a_chosen_flatpak_never_binds_the_native_flycast_folder() {
        use crate::emulator_install_choice::{Choice, set_in_memory_for_test, test_guard};
        use std::os::unix::fs::PermissionsExt;
        let _guard = test_guard();
        let t = TempDir::new().unwrap();
        let r = roots(&t);
        let dir = r.home.join("Applications/Flycast");
        fs::create_dir_all(&dir).unwrap();
        let image = dir.join("flycast-x86_64-2.7.AppImage");
        let mut bytes = b"\x7fELF\x02\x01\x01\x00AI\x02".to_vec();
        bytes.resize(64, 0);
        fs::write(&image, &bytes).unwrap();
        fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).unwrap();
        write(&r.xdg_config_home.join("flycast"), "[config]\n");
        set_in_memory_for_test(
            "Flycast",
            Some(Choice::Flatpak {
                app_id: "org.flycast.Flycast".into(),
            }),
        );
        let flatpak = discover_flycast_profiles(&r);
        set_in_memory_for_test("Flycast", None);
        let unchosen = discover_flycast_profiles(&r);
        assert!(
            flatpak
                .profiles
                .iter()
                .all(|profile| resolve_flycast_native_launch_binding(profile).is_err()),
            "{:?}",
            flatpak.profiles
        );
        let native = unchosen
            .profiles
            .iter()
            .find(|p| p.installation_type == FlycastInstallationType::Native)
            .unwrap();
        assert_eq!(
            resolve_flycast_native_launch_binding(native)
                .unwrap()
                .executable,
            image
        );
    }
    fn write(root: &Path, text: &str) {
        fs::create_dir_all(root).unwrap();
        fs::write(root.join("emu.cfg"), text).unwrap()
    }
    fn profile(root: PathBuf) -> FlycastProfile {
        let home = root.parent().unwrap().to_path_buf();
        discover_flycast_profiles(&FlycastProfileDiscoveryRoots {
            home: home.clone(),
            xdg_config_home: home,
            xdg_data_home: root.parent().unwrap().join("data"),
            explicit_configuration_roots: vec![root.clone()],
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: BTreeMap::new(),
            appimage_directory: None,
        })
        .profiles
        .into_iter()
        .find(|p| p.configuration_path == root && p.eligible)
        .unwrap()
    }
    fn verified(key: &str) -> FlycastGameRequest {
        FlycastGameRequest {
            verified_dreamcast_product_code: Some(key.to_string()),
            ..Default::default()
        }
    }
    #[test]
    fn dreamcast_bios_inputs_name_the_file_the_answer_is_read_from() {
        let t = TempDir::new().unwrap();
        let root = t.path().join("fly");
        write(&root, "");
        let p = profile(root);
        let inputs = flycast_profile_dreamcast_bios_inputs(&p);
        assert_eq!(inputs, vec![p.system_path.join("dc_boot.bin")]);
        assert_eq!(
            flycast_profile_dreamcast_bios(&p),
            FlycastSystemFileState::Missing
        );
        fs::create_dir_all(&p.system_path).unwrap();
        fs::write(&inputs[0], b"not the boot ROM").unwrap();
        assert_eq!(
            flycast_profile_dreamcast_bios(&p),
            FlycastSystemFileState::PresentUnverified
        );
    }
    #[test]
    fn discovery_version_and_missing_executable() {
        let t = TempDir::new().unwrap();
        let mut r = roots(&t);
        write(&r.xdg_config_home.join("flycast"), "");
        let flat = r
            .home
            .join(".var/app")
            .join(FLATPAK_APP_ID)
            .join("config/flycast");
        write(&flat, "");
        let portable = t.path().join("portable");
        write(&portable, "");
        r.portable_configuration_roots.push(portable);
        let app = t.path().join("Flycast.AppImage");
        fs::write(&app, b"not run").unwrap();
        r.explicit_executables.push(app.clone());
        r.known_version_outputs
            .insert(app, "Flycast v2.3-1".to_string());
        let d = discover_flycast_profiles(&r);
        assert!(
            d.profiles
                .iter()
                .any(|p| p.installation_type == FlycastInstallationType::Native && p.eligible)
        );
        assert!(
            d.profiles
                .iter()
                .any(|p| p.installation_type == FlycastInstallationType::FlatpakUser && p.eligible)
        );
        assert_eq!(
            parse_flycast_version("Flycast v2.3-1"),
            Some("2.3".to_string())
        );
        assert_eq!(parse_flycast_version("unknown"), None)
    }
    #[test]
    fn config_identity_and_disc_representations_stay_separate() {
        let t = TempDir::new().unwrap();
        let root = t.path().join("fly");
        write(&root, "renderer=Vulkan\nwidescreen=true\n");
        fs::create_dir_all(root.join("data/gamesettings")).unwrap();
        fs::write(
            root.join("data/gamesettings/T-8109N.cfg"),
            "renderer=OpenGL\n",
        )
        .unwrap();
        let i = inspect_flycast_game(
            &profile(root),
            &FlycastGameRequest {
                canonical_platform: Some("Dreamcast".into()),
                flycast_platform: Some(FlycastPlatform::Dreamcast),
                verified_dreamcast_product_code: Some("T-8109N".into()),
                emulator_game_key: Some("OTHER".into()),
                disc_contexts: vec![
                    FlycastDiscContext {
                        disc_number: 1,
                        representation: Representation::DiscTrack,
                        claim: ClaimType::ExactTrackMatch,
                    },
                    FlycastDiscContext {
                        disc_number: 2,
                        representation: Representation::LogicalChd,
                        claim: ClaimType::ExactLogicalDiscMatch,
                    },
                ],
            },
        );
        assert_eq!(i.game_key.as_deref(), Some("T-8109N"));
        assert_eq!(
            i.game_key_mapping,
            FlycastGameKeyMapping::ConflictingEmulatorMetadata
        );
        assert_eq!(i.disc_contexts.len(), 2);
        assert_eq!(i.disc_contexts[0].representation, Representation::DiscTrack);
        assert_eq!(
            i.disc_contexts[1].representation,
            Representation::LogicalChd
        );
        assert_eq!(
            i.per_game_config.unwrap().settings.renderer.as_deref(),
            Some("OpenGL")
        )
    }
    #[test]
    fn cdi_naomi_atomiswave_and_metadata_have_no_identity_authority() {
        let t = TempDir::new().unwrap();
        let root = t.path().join("fly");
        write(&root, "bad line\n");
        let p = profile(root);
        let unresolved = inspect_flycast_game(
            &p,
            &FlycastGameRequest {
                flycast_platform: Some(FlycastPlatform::Naomi),
                emulator_game_key: Some("NAOMI_KEY".into()),
                disc_contexts: vec![FlycastDiscContext {
                    disc_number: 1,
                    representation: Representation::RawDisc,
                    claim: ClaimType::ExactBytesMatch,
                }],
                ..Default::default()
            },
        );
        assert_eq!(
            unresolved.game_key_mapping,
            FlycastGameKeyMapping::EmulatorMetadataOnly
        );
        assert_eq!(unresolved.flycast_platform, Some(FlycastPlatform::Naomi));
        assert!(
            unresolved
                .global_config
                .warnings
                .iter()
                .any(|w| w.kind == FlycastWarningKind::MalformedConfig)
        );
        assert_ne!(
            Some(FlycastPlatform::Atomiswave),
            unresolved.flycast_platform
        );
        let naomi2 = inspect_flycast_game(
            &p,
            &FlycastGameRequest {
                canonical_platform: Some("Unrelated Platform".to_string()),
                flycast_platform: Some(FlycastPlatform::Naomi2),
                ..Default::default()
            },
        );
        assert_eq!(
            naomi2.canonical_platform.as_deref(),
            Some("Unrelated Platform")
        );
        assert_eq!(naomi2.flycast_platform, Some(FlycastPlatform::Naomi2));
        assert_eq!(naomi2.game_key_mapping, FlycastGameKeyMapping::Unavailable)
    }
    #[test]
    fn system_cheats_textures_vmu_and_saves_are_bounded() {
        let t = TempDir::new().unwrap();
        let root = t.path().join("fly");
        write(&root, "texture_replacements=true\n");
        fs::create_dir_all(root.join("data/data")).unwrap();
        fs::write(root.join("data/data/dc_boot.bin"), b"bios").unwrap();
        fs::create_dir_all(root.join("data/cheats")).unwrap();
        fs::write(
            root.join("data/cheats/T-8109N.cht"),
            "[one]\nenabled=true\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("data/tex/T-8109N/n")).unwrap();
        fs::write(root.join("data/tex/T-8109N/n/a.png"), b"t").unwrap();
        fs::create_dir_all(root.join("data")).unwrap();
        fs::write(
            root.join("data/vmu_save_A1.bin"),
            crate::memory_card_manager::vmu::tests::test_card(),
        )
        .unwrap();
        fs::create_dir_all(root.join("data/states")).unwrap();
        fs::write(root.join("data/states/T-8109N_0.state"), b"state").unwrap();
        let i = inspect_flycast_game(&profile(root), &verified("T-8109N"));
        assert_eq!(
            i.health.system.dreamcast_bios,
            FlycastSystemFileState::PresentUnverified
        );
        assert_eq!(
            i.health.system.dreamcast_flash,
            FlycastSystemFileState::Missing
        );
        assert_eq!(i.cheats.unwrap().enabled_entries, 1);
        assert_eq!(i.textures.unwrap().file_count, 1);
        assert_eq!(i.vmu.vmu_images.len(), 1);
        assert_eq!(i.save_states.unwrap().candidate_paths.len(), 1)
    }
    #[test]
    fn oversized_files_and_deep_textures_fail_soft() {
        let t = TempDir::new().unwrap();
        let root = t.path().join("fly");
        write(&root, "");
        fs::create_dir_all(root.join("data/cheats")).unwrap();
        fs::write(
            root.join("data/cheats/T-8109N.cht"),
            vec![b'x'; FLYCAST_MAX_CHEAT_BYTES as usize + 1],
        )
        .unwrap();
        let mut deep = root.join("data/tex/T-8109N");
        for _ in 0..FLYCAST_MAX_TEXTURE_DEPTH + 2 {
            deep = deep.join("n");
            fs::create_dir_all(&deep).unwrap()
        }
        let i = inspect_flycast_game(&profile(root), &verified("T-8109N"));
        assert_eq!(i.cheats.unwrap().entries, 0);
        assert!(!i.textures.unwrap().complete)
    }

    // -----------------------------------------------------------------
    // Native launch binding
    // -----------------------------------------------------------------

    fn binding_fixture_root(label: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        env::temp_dir().join(format!(
            "archivefs-flycast-binding-{label}-{}-{nonce}",
            std::process::id()
        ))
    }

    fn make_native_executable(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    fn flycast_executable(
        path: PathBuf,
        installation_type: FlycastInstallationType,
    ) -> FlycastExecutable {
        FlycastExecutable {
            path,
            installation_type,
            version: None,
        }
    }

    /// A minimal, hand-built, eligible native profile - no config file is
    /// required to exist on disk (unlike DuckStation's `settings.ini`
    /// requirement): this resolver never checks configuration evidence,
    /// only `profile.eligible` and the executable candidates.
    fn native_flycast_profile(
        root: &Path,
        executable_candidates: Vec<FlycastExecutable>,
    ) -> FlycastProfile {
        FlycastProfile {
            profile_id: "test-native".to_string(),
            installation_type: FlycastInstallationType::Native,
            configuration_path: root.join("config"),
            data_path: root.join("data"),
            eligible: true,
            blocker: None,
            executable_candidates,
            config_path: root.join("config/emu.cfg"),
            system_path: root.join("data/data"),
            game_settings_path: root.join("data/mappings"),
            cheats_path: root.join("data/cheats"),
            textures_path: root.join("data/tex"),
            vmu_path: root.join("data"),
            save_states_path: root.join("data/states"),
        }
    }

    #[test]
    fn valid_native_flycast_binding() {
        let root = binding_fixture_root("valid");
        let bin = root.join("bin/flycast");
        make_native_executable(&bin);
        let profile = native_flycast_profile(
            &root,
            vec![flycast_executable(
                bin.clone(),
                FlycastInstallationType::Native,
            )],
        );
        let binding = resolve_flycast_native_launch_binding(&profile).unwrap();
        assert_eq!(binding.executable, bin);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ineligible_profile_is_blocked() {
        let root = binding_fixture_root("ineligible");
        let bin = root.join("bin/flycast");
        make_native_executable(&bin);
        let mut profile = native_flycast_profile(
            &root,
            vec![flycast_executable(bin, FlycastInstallationType::Native)],
        );
        profile.eligible = false;
        let blocker = resolve_flycast_native_launch_binding(&profile).unwrap_err();
        assert_eq!(blocker.kind, FlycastLaunchBlockerKind::ProfileIneligible);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn no_matching_executable_candidate_is_blocked() {
        let root = binding_fixture_root("no-candidate");
        let profile = native_flycast_profile(&root, Vec::new());
        let blocker = resolve_flycast_native_launch_binding(&profile).unwrap_err();
        assert_eq!(blocker.kind, FlycastLaunchBlockerKind::ExecutableMissing);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn missing_executable_is_blocked() {
        let root = binding_fixture_root("missing-exe");
        let bin = root.join("bin/flycast");
        let profile = native_flycast_profile(
            &root,
            vec![flycast_executable(bin, FlycastInstallationType::Native)],
        );
        let blocker = resolve_flycast_native_launch_binding(&profile).unwrap_err();
        assert_eq!(blocker.kind, FlycastLaunchBlockerKind::ExecutableMissing);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn symlinked_executable_is_blocked() {
        let root = binding_fixture_root("symlink");
        let real = root.join("bin/real-flycast");
        make_native_executable(&real);
        let link = root.join("bin/flycast");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let profile = native_flycast_profile(
            &root,
            vec![flycast_executable(link, FlycastInstallationType::Native)],
        );
        let blocker = resolve_flycast_native_launch_binding(&profile).unwrap_err();
        assert_eq!(blocker.kind, FlycastLaunchBlockerKind::ExecutableUnsafe);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn non_executable_bit_is_blocked() {
        let root = binding_fixture_root("not-executable");
        let bin = root.join("bin/flycast");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            let mut perms = fs::metadata(&bin).unwrap().permissions();
            perms.set_mode(0o644);
            fs::set_permissions(&bin, perms).unwrap();
        }
        let profile = native_flycast_profile(
            &root,
            vec![flycast_executable(bin, FlycastInstallationType::Native)],
        );
        let blocker = resolve_flycast_native_launch_binding(&profile).unwrap_err();
        assert_eq!(
            blocker.kind,
            FlycastLaunchBlockerKind::ExecutableNotExecutable
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ambiguous_executable_candidates_are_blocked() {
        let root = binding_fixture_root("ambiguous");
        let first = root.join("bin/flycast-1");
        let second = root.join("bin/flycast-2");
        make_native_executable(&first);
        make_native_executable(&second);
        let profile = native_flycast_profile(
            &root,
            vec![
                flycast_executable(first, FlycastInstallationType::Native),
                flycast_executable(second, FlycastInstallationType::Native),
            ],
        );
        let blocker = resolve_flycast_native_launch_binding(&profile).unwrap_err();
        assert_eq!(blocker.kind, FlycastLaunchBlockerKind::AmbiguousExecutable);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn candidate_from_a_different_installation_type_is_ignored() {
        let root = binding_fixture_root("wrong-install-type");
        let bin = root.join("bin/flycast");
        make_native_executable(&bin);
        let profile = native_flycast_profile(
            &root,
            vec![flycast_executable(
                bin,
                FlycastInstallationType::FlatpakUser,
            )],
        );
        let blocker = resolve_flycast_native_launch_binding(&profile).unwrap_err();
        assert_eq!(blocker.kind, FlycastLaunchBlockerKind::ExecutableMissing);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn trusted_flycast_firmware_records_produce_verified_state() {
        assert_eq!(
            state_from_digests(
                Ok(trusted_digests_fixture(TRUSTED_DC_BOOT_BIN)),
                TRUSTED_DC_BOOT_BIN
            ),
            FlycastSystemFileState::Verified
        );
        assert_eq!(
            state_from_digests(
                Ok(trusted_digests_fixture(TRUSTED_DC_FLASH_BIN)),
                TRUSTED_DC_FLASH_BIN
            ),
            FlycastSystemFileState::Verified
        );
    }

    #[test]
    fn altered_or_incomplete_flycast_firmware_stays_unverified() {
        let mut altered = trusted_digests_fixture(TRUSTED_DC_BOOT_BIN);
        altered.sha1.replace_range(..2, "00");
        assert_eq!(
            state_from_digests(Ok(altered), TRUSTED_DC_BOOT_BIN),
            FlycastSystemFileState::PresentUnverified
        );
        assert_eq!(
            state_from_digests(Err(()), TRUSTED_DC_BOOT_BIN),
            FlycastSystemFileState::Unreadable
        );
    }

    #[test]
    fn missing_and_present_unknown_flycast_files_keep_honest_states() {
        let t = TempDir::new().unwrap();
        assert_eq!(
            state(&t.path().join("missing.bin"), TRUSTED_DC_BOOT_BIN),
            FlycastSystemFileState::Missing
        );
        let present = t.path().join("present.bin");
        fs::write(&present, b"not a Dreamcast BIOS").unwrap();
        assert_eq!(
            state(&present, TRUSTED_DC_BOOT_BIN),
            FlycastSystemFileState::PresentUnverified
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
mod gdi_native_root_tests {
    use super::*;
    #[test]
    fn native_bios_root_matches_flycast_xdg_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config/flycast");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("emu.cfg"), "[config]\n").unwrap();
        let data = dir.path().join("data/flycast");
        let p = profile(
            Candidate {
                kind: FlycastInstallationType::Native,
                config,
                data: data.clone(),
            },
            &[],
        );
        assert_eq!(
            p.system_path, data,
            "Native Linux Flycast searches its user data root directly"
        );
    }
}

#[cfg(test)]
mod chosen_installation_tests {
    use super::*;
    use std::fs;

    /// With two installations found, the one the player chose in Emulator
    /// Setup is the only executable the launch is built for.
    #[test]
    fn the_chosen_installation_alone_is_offered_for_launch() {
        let _guard = crate::emulator_install_choice::test_guard();
        let directory = tempfile::tempdir().unwrap();
        let mut programs = Vec::new();
        for name in ["first", "second"] {
            let folder = directory.path().join(name);
            fs::create_dir_all(&folder).unwrap();
            let program = folder.join("Flycast.AppImage");
            fs::write(&program, b"x").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            }
            programs.push(program);
        }
        let mut roots = FlycastProfileDiscoveryRoots::from_environment().unwrap();
        roots.explicit_executables = programs.clone();
        let paths = |roots: &FlycastProfileDiscoveryRoots| -> Vec<PathBuf> {
            discover_executables(roots)
                .into_iter()
                .map(|executable| executable.path)
                .collect()
        };
        let before = paths(&roots);
        assert!(programs.iter().all(|program| before.contains(program)));
        crate::emulator_install_choice::set_in_memory_for_test(
            "Flycast",
            Some(crate::emulator_install_choice::Choice::Path {
                path: programs[1].clone(),
            }),
        );
        let chosen = paths(&roots);
        // A chosen installation that has gone never lets another copy start.
        crate::emulator_install_choice::set_in_memory_for_test(
            "Flycast",
            Some(crate::emulator_install_choice::Choice::Path {
                path: directory.path().join("gone"),
            }),
        );
        let fallback = paths(&roots);
        crate::emulator_install_choice::set_in_memory_for_test("Flycast", None);
        assert_eq!(chosen, vec![programs[1].clone()]);
        assert!(fallback.is_empty(), "{fallback:?}");
    }
}
