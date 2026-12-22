//! Bounded, read-only melonDS discovery and configuration inspection.
//!
//! This adapter intentionally models only the standalone Nintendo DS target.
//! It does not turn `.nds` into identity evidence and it never writes the
//! emulator configuration or firmware.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::launch::installation::LaunchInstallation;
use crate::launch::installation_known::{
    KnownInstallRoots, MELONDS as KNOWN_MELONDS, discover_appimages, discover_flatpaks,
    flatpak_binary, flatpak_wrapper_app_id,
};

pub const MELONDS_MAX_PROFILES: usize = 16;
pub const MELONDS_MAX_CONFIG_BYTES: u64 = 256 * 1024;
const FLATPAK_APP_ID: &str = "net.kuribo64.melonDS";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MelonDsInstallationType {
    Native,
    FlatpakUser,
    Portable,
    Explicit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MelonDsFirmwareMode {
    DirectBoot,
    ExternalFirmwareBoot,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MelonDsFirmwareState {
    NotRequiredForDirectBoot,
    PresentUnverified,
    Missing,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MelonDsFirmwareEvidence {
    pub mode: MelonDsFirmwareMode,
    pub bios7: MelonDsFirmwareState,
    pub bios9: MelonDsFirmwareState,
    pub firmware: MelonDsFirmwareState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MelonDsExecutable {
    pub path: PathBuf,
    pub installation_type: MelonDsInstallationType,
    /// Native, AppImage or `flatpak run` (then `path` is the `flatpak` program).
    pub launch: LaunchInstallation,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MelonDsConfigInspection {
    pub path: PathBuf,
    pub exists: bool,
    pub readable: bool,
    pub direct_boot: Option<bool>,
    pub external_bios_enabled: Option<bool>,
    pub bios7_path: Option<PathBuf>,
    pub bios9_path: Option<PathBuf>,
    pub firmware_path: Option<PathBuf>,
    pub dsi_settings_present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MelonDsProfile {
    pub profile_id: String,
    pub installation_type: MelonDsInstallationType,
    pub configuration_path: PathBuf,
    pub config_path: Option<PathBuf>,
    pub eligible: bool,
    pub blocker: Option<String>,
    pub executable_candidates: Vec<MelonDsExecutable>,
    pub firmware: MelonDsFirmwareEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MelonDsProfileDiscovery {
    pub profiles: Vec<MelonDsProfile>,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MelonDsProfileDiscoveryRoots {
    pub home: PathBuf,
    pub xdg_config_home: PathBuf,
    /// Where user Flatpaks are deployed from (`$XDG_DATA_HOME`).
    pub xdg_data_home: PathBuf,
    pub explicit_configuration_roots: Vec<PathBuf>,
    pub portable_configuration_roots: Vec<PathBuf>,
    pub explicit_executables: Vec<PathBuf>,
    pub known_version_outputs: BTreeMap<PathBuf, String>,
    pub appimage_directory: Option<PathBuf>,
    /// The folders searched instead of `PATH` (tests); `None` reads `PATH`.
    pub path_override: Option<Vec<PathBuf>>,
}

impl MelonDsProfileDiscoveryRoots {
    pub fn from_environment() -> Result<Self, MelonDsDiscoveryError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or(MelonDsDiscoveryError::HomeUnavailable)?;
        let xdg_config_home = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let xdg_data_home = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".local/share"));
        let appimage_directory =
            env::var_os("APPIMAGE").and_then(|p| PathBuf::from(p).parent().map(Path::to_path_buf));
        Ok(Self {
            home,
            xdg_config_home,
            xdg_data_home,
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: crate::emulator_install_choice::chosen_programs("melonDS"),
            known_version_outputs: BTreeMap::new(),
            appimage_directory,
            path_override: None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MelonDsDiscoveryError {
    HomeUnavailable,
}

impl std::fmt::Display for MelonDsDiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HOME is not set")
    }
}
impl std::error::Error for MelonDsDiscoveryError {}

fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
}

/// The installation the player chose in Emulator Setup wins over every other
/// one found; see [`crate::emulator_install_choice::prefer_chosen`].
fn executable_candidates(roots: &MelonDsProfileDiscoveryRoots) -> Vec<MelonDsExecutable> {
    crate::emulator_install_choice::prefer_chosen_installation(
        "melonDS",
        executable_candidates_all(roots),
        |executable| {
            crate::emulator_install_choice::found_by_launch(&executable.path, &executable.launch)
        },
    )
}

fn executable_candidates_all(roots: &MelonDsProfileDiscoveryRoots) -> Vec<MelonDsExecutable> {
    let mut paths: Vec<(PathBuf, MelonDsInstallationType)> = Vec::new();
    if let Some(dir) = &roots.appimage_directory {
        for name in ["melonDS.AppImage", "melonds.AppImage"] {
            paths.push((dir.join(name), MelonDsInstallationType::Portable));
        }
    }
    let path_dirs: Vec<PathBuf> = roots.path_override.clone().unwrap_or_else(|| {
        env::var_os("PATH")
            .map(|path_env| env::split_paths(&path_env).take(128).collect())
            .unwrap_or_default()
    });
    for dir in &path_dirs {
        for name in ["melonDS", "melonds"] {
            paths.push((dir.join(name), MelonDsInstallationType::Native));
        }
    }
    let known = KnownInstallRoots {
        home: roots.home.clone(),
        user_data: roots.xdg_data_home.clone(),
        system_data: PathBuf::from("/var/lib"),
        path_dirs,
    };
    // Known AppImage locations. melonDS has no portable marker file, so an
    // AppImage uses the default configuration directory like a native build.
    paths.extend(
        discover_appimages(&KNOWN_MELONDS, &known)
            .into_iter()
            .map(|found| (found.path, MelonDsInstallationType::Native)),
    );
    // The chosen program keeps the type its location gives it (see
    // `emulator_install_choice::set_by_hand`).
    let listed = crate::emulator_install_choice::listed_programs(
        "melonDS",
        &roots.explicit_executables,
        &paths,
        MelonDsInstallationType::Explicit,
        MelonDsInstallationType::Native,
    );
    paths.extend(listed);
    paths.sort();
    paths.dedup();
    crate::path_alias::dedup_by_real_path(&mut paths, |entry| &entry.0);
    let mut executables: Vec<MelonDsExecutable> = paths
        .into_iter()
        .filter(|(p, _)| regular(p))
        .filter(|(p, _)| flatpak_wrapper_app_id(p).is_none())
        .map(|(path, installation_type)| {
            let version = roots
                .known_version_outputs
                .get(&path)
                .and_then(|o| parse_melonds_version(o));
            let is_appimage = path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("AppImage"));
            MelonDsExecutable {
                launch: if is_appimage {
                    LaunchInstallation::AppImage {
                        extract_and_run: false,
                    }
                } else {
                    LaunchInstallation::Native
                },
                path,
                installation_type,
                version,
            }
        })
        .collect();
    if let (Some(found), Some(program)) = (
        discover_flatpaks(&KNOWN_MELONDS, &known).first(),
        flatpak_binary(&known),
    ) && let Ok(launch) = LaunchInstallation::flatpak(&found.app_id)
    {
        executables.push(MelonDsExecutable {
            path: program,
            installation_type: MelonDsInstallationType::FlatpakUser,
            launch,
            version: None,
        });
    }
    executables
}

fn config_path(root: &Path) -> Option<PathBuf> {
    [root.join("melonDS.toml"), root.join("melonDS.ini")]
        .into_iter()
        .find(|p| regular(p))
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().trim_matches('"').to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

fn parse_config(path: &Path) -> MelonDsConfigInspection {
    let bytes = fs::read(path).ok();
    let readable = bytes
        .as_ref()
        .is_some_and(|b| b.len() as u64 <= MELONDS_MAX_CONFIG_BYTES);
    let text = bytes
        .filter(|b| b.len() as u64 <= MELONDS_MAX_CONFIG_BYTES)
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    let mut direct_boot = None;
    let mut external_bios_enabled = None;
    let mut bios7_path = None;
    let mut bios9_path = None;
    let mut firmware_path = None;
    let mut dsi_settings_present = false;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key.ends_with("DirectBoot") {
            direct_boot = parse_bool(value);
        } else if key.ends_with("ExternalBIOSEnable") {
            external_bios_enabled = parse_bool(value);
        } else if key.ends_with("BIOS7Path") {
            bios7_path = Some(PathBuf::from(value.trim_matches('"')));
        } else if key.ends_with("BIOS9Path") {
            bios9_path = Some(PathBuf::from(value.trim_matches('"')));
        } else if key.ends_with("FirmwarePath") {
            firmware_path = Some(PathBuf::from(value.trim_matches('"')));
        } else if key.starts_with("DSi.") || key.starts_with("DSi/") {
            dsi_settings_present = true;
        }
    }
    MelonDsConfigInspection {
        path: path.to_path_buf(),
        exists: true,
        readable,
        direct_boot,
        external_bios_enabled,
        bios7_path,
        bios9_path,
        firmware_path,
        dsi_settings_present,
    }
}

fn resolved_path(config_dir: &Path, configured: Option<&PathBuf>) -> Option<PathBuf> {
    configured.map(|p| {
        if p.is_absolute() {
            p.clone()
        } else {
            config_dir.join(p)
        }
    })
}

fn firmware(config_dir: &Path, config: Option<&PathBuf>) -> MelonDsFirmwareState {
    resolved_path(config_dir, config).map_or(MelonDsFirmwareState::Missing, |p| {
        if regular(&p) {
            MelonDsFirmwareState::PresentUnverified
        } else {
            MelonDsFirmwareState::Missing
        }
    })
}

fn profile(
    root: PathBuf,
    installation_type: MelonDsInstallationType,
    executables: &[MelonDsExecutable],
) -> MelonDsProfile {
    let config = config_path(&root);
    let inspection = config.as_ref().map(|p| parse_config(p));
    let mode = match inspection.as_ref().and_then(|c| c.direct_boot) {
        Some(true) => MelonDsFirmwareMode::DirectBoot,
        Some(false) => MelonDsFirmwareMode::ExternalFirmwareBoot,
        None => MelonDsFirmwareMode::Unknown,
    };
    let evidence = match mode {
        MelonDsFirmwareMode::DirectBoot => MelonDsFirmwareEvidence {
            mode,
            bios7: MelonDsFirmwareState::NotRequiredForDirectBoot,
            bios9: MelonDsFirmwareState::NotRequiredForDirectBoot,
            firmware: MelonDsFirmwareState::NotRequiredForDirectBoot,
        },
        MelonDsFirmwareMode::ExternalFirmwareBoot => {
            let c = inspection.as_ref();
            MelonDsFirmwareEvidence {
                mode,
                bios7: firmware(&root, c.and_then(|x| x.bios7_path.as_ref())),
                bios9: firmware(&root, c.and_then(|x| x.bios9_path.as_ref())),
                firmware: firmware(&root, c.and_then(|x| x.firmware_path.as_ref())),
            }
        }
        MelonDsFirmwareMode::Unknown => MelonDsFirmwareEvidence {
            mode,
            bios7: MelonDsFirmwareState::Unknown,
            bios9: MelonDsFirmwareState::Unknown,
            firmware: MelonDsFirmwareState::Unknown,
        },
    };
    let matching: Vec<MelonDsExecutable> = executables
        .iter()
        .filter(|e| {
            e.installation_type == installation_type
                || installation_type == MelonDsInstallationType::Explicit
        })
        .cloned()
        .collect();
    let eligible =
        config.is_some() && !matching.is_empty() && inspection.as_ref().is_some_and(|c| c.readable);
    let blocker = (!eligible).then(|| {
        if config.is_none() {
            "no melonDS.toml or melonDS.ini was found".to_string()
        } else if matching.is_empty() {
            "no safe melonDS executable was discovered".to_string()
        } else {
            "melonDS configuration is unreadable or oversized".to_string()
        }
    });
    MelonDsProfile {
        profile_id: format!("melonds:{}", root.display()),
        installation_type,
        configuration_path: root,
        config_path: config,
        eligible,
        blocker,
        executable_candidates: matching,
        firmware: evidence,
    }
}

pub fn discover_melonds_profiles(roots: &MelonDsProfileDiscoveryRoots) -> MelonDsProfileDiscovery {
    let mut candidates = vec![
        (
            roots.xdg_config_home.join("melonDS"),
            MelonDsInstallationType::Native,
        ),
        (
            roots
                .home
                .join(".var/app")
                .join(FLATPAK_APP_ID)
                .join("config/melonDS"),
            MelonDsInstallationType::FlatpakUser,
        ),
    ];
    candidates.extend(
        roots
            .portable_configuration_roots
            .iter()
            .cloned()
            .map(|p| (p, MelonDsInstallationType::Portable)),
    );
    candidates.extend(
        roots
            .explicit_configuration_roots
            .iter()
            .cloned()
            .map(|p| (p, MelonDsInstallationType::Explicit)),
    );
    if let Some(dir) = &roots.appimage_directory {
        candidates.push((dir.join("melonDS"), MelonDsInstallationType::Portable));
    }
    candidates.sort();
    candidates.dedup_by(|a, b| a.0 == b.0);
    let executables = executable_candidates(roots);
    let profiles = candidates
        .into_iter()
        .filter(|(p, kind)| {
            p.is_dir()
                || matches!(
                    kind,
                    MelonDsInstallationType::Explicit | MelonDsInstallationType::Portable
                )
        })
        .take(MELONDS_MAX_PROFILES)
        .map(|(p, k)| profile(p, k, &executables))
        .collect();
    MelonDsProfileDiscovery {
        profiles,
        complete: true,
    }
}

pub fn parse_melonds_version(output: &str) -> Option<String> {
    let lower = output.to_ascii_lowercase();
    let i = lower.find("melonds")?;
    let tail = output[i + 7..].trim_start().trim_start_matches('v');
    let value: String = tail
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    (!value.is_empty() && value.chars().next().is_some_and(|c| c.is_ascii_digit())).then_some(value)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MelonDsLaunchBlockerKind {
    ProfileIneligible,
    ExecutableMissing,
    AmbiguousExecutable,
    ExecutableUnsafe,
    ExecutableNotExecutable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MelonDsLaunchBlocker {
    pub kind: MelonDsLaunchBlockerKind,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MelonDsNativeLaunchBinding {
    pub executable: PathBuf,
    /// Native, AppImage or Flatpak. For Flatpak, `executable` is the
    /// `flatpak` program.
    pub installation: LaunchInstallation,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MelonDsGameRequest {
    pub verified_game_key: Option<String>,
}

pub fn resolve_melonds_native_launch_binding(
    profile: &MelonDsProfile,
) -> Result<MelonDsNativeLaunchBinding, MelonDsLaunchBlocker> {
    if !profile.eligible {
        return Err(MelonDsLaunchBlocker {
            kind: MelonDsLaunchBlockerKind::ProfileIneligible,
            detail: profile
                .blocker
                .clone()
                .unwrap_or_else(|| "profile is not eligible".into()),
        });
    }
    let matching: Vec<_> = profile
        .executable_candidates
        .iter()
        .filter(|e| {
            e.installation_type == profile.installation_type
                || profile.installation_type == MelonDsInstallationType::Explicit
        })
        .collect();
    let valid: Vec<_> = matching
        .into_iter()
        .filter(|e| {
            fs::symlink_metadata(&e.path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
                && is_executable(&e.path)
        })
        .collect();
    // A Native config location can be served by one native executable or one
    // AppImage; both are the same default profile. More than one stays
    // ambiguous rather than being silently chosen.
    match valid.as_slice() {
        [] => Err(MelonDsLaunchBlocker {
            kind: MelonDsLaunchBlockerKind::ExecutableMissing,
            detail: "no safe executable matches this profile".into(),
        }),
        [one] => Ok(MelonDsNativeLaunchBinding {
            executable: one.path.clone(),
            installation: one.launch.clone(),
        }),
        _ => Err(MelonDsLaunchBlocker {
            kind: MelonDsLaunchBlockerKind::AmbiguousExecutable,
            detail: "more than one safe executable matches this profile".into(),
        }),
    }
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}
#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    regular(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn melonds_version_is_bounded_and_optional() {
        assert_eq!(parse_melonds_version("melonDS 1.1"), Some("1.1".into()));
        assert_eq!(parse_melonds_version("unknown"), None);
    }

    #[test]
    fn melonds_direct_boot_does_not_require_external_firmware() {
        let dir = tempdir().unwrap();
        let config = dir.path().join("melonDS.toml");
        fs::write(&config, "Emu.DirectBoot = true\n").unwrap();
        let inspection = parse_config(&config);
        assert_eq!(inspection.direct_boot, Some(true));
        let profile = profile(
            dir.path().to_path_buf(),
            MelonDsInstallationType::Explicit,
            &[],
        );
        assert_eq!(profile.firmware.mode, MelonDsFirmwareMode::DirectBoot);
        assert_eq!(
            profile.firmware.firmware,
            MelonDsFirmwareState::NotRequiredForDirectBoot
        );
    }

    #[test]
    fn melonds_external_firmware_is_presence_only_evidence() {
        let dir = tempdir().unwrap();
        let bios7 = dir.path().join("bios7.bin");
        let bios9 = dir.path().join("bios9.bin");
        let firmware = dir.path().join("firmware.bin");
        for path in [&bios7, &bios9, &firmware] {
            fs::write(path, b"fixture").unwrap();
        }
        let config = dir.path().join("melonDS.ini");
        fs::write(
            &config,
            format!(
                "Emu.DirectBoot = false\nDS.BIOS7Path = \"{}\"\nDS.BIOS9Path = \"{}\"\nDS.FirmwarePath = \"{}\"\n",
                bios7.display(),
                bios9.display(),
                firmware.display()
            ),
        )
        .unwrap();
        let profile = profile(
            dir.path().to_path_buf(),
            MelonDsInstallationType::Explicit,
            &[],
        );
        assert_eq!(
            profile.firmware.mode,
            MelonDsFirmwareMode::ExternalFirmwareBoot
        );
        assert_eq!(
            profile.firmware.bios7,
            MelonDsFirmwareState::PresentUnverified
        );
    }

    /// The owner's machine: melonDS saved as the Flatpak in Emulator Setup,
    /// with a native AppImage also installed. The native profile must lose
    /// its only program; a saved program that is gone lets neither copy start.
    ///
    /// melonDS's finder reads `PATH` and `XDG_DATA_HOME` from the process
    /// environment (its roots have no override), so the `flatpak` program
    /// cannot be planted here. The Flatpak profile's successful binding is
    /// asserted only where the environment provides one; every refusal is
    /// asserted everywhere.
    #[test]
    fn a_saved_flatpak_choice_binds_only_the_flatpak_profile() {
        use crate::emulator_install_choice::{Choice, set_in_memory_for_test, test_guard};
        use std::os::unix::fs::PermissionsExt;
        let _guard = test_guard();
        let dir = tempdir().unwrap();
        let home = dir.path().join("home");
        let roots = MelonDsProfileDiscoveryRoots {
            home: home.clone(),
            xdg_config_home: dir.path().join("config"),
            xdg_data_home: home.join(".local/share"),
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: Vec::new(),
            known_version_outputs: BTreeMap::new(),
            appimage_directory: None,
            path_override: None,
        };
        // Native copy (a known AppImage location) and its settings folder.
        let appimage = home.join("Applications/melonDS.AppImage");
        fs::create_dir_all(appimage.parent().unwrap()).unwrap();
        fs::write(&appimage, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&appimage, fs::Permissions::from_mode(0o755)).unwrap();
        let native_config = roots.xdg_config_home.join("melonDS");
        fs::create_dir_all(&native_config).unwrap();
        fs::write(native_config.join("melonDS.toml"), "").unwrap();
        // User Flatpak: deployed app (default data folder) and its settings.
        let metadata = home
            .join(".local/share/flatpak/app")
            .join(FLATPAK_APP_ID)
            .join("current/active/metadata");
        fs::create_dir_all(metadata.parent().unwrap()).unwrap();
        fs::write(&metadata, b"[Application]\n").unwrap();
        let flatpak_config = home
            .join(".var/app")
            .join(FLATPAK_APP_ID)
            .join("config/melonDS");
        fs::create_dir_all(&flatpak_config).unwrap();
        fs::write(flatpak_config.join("melonDS.toml"), "").unwrap();

        let found = executable_candidates_all(&roots);
        assert!(found.iter().any(|executable| executable.path == appimage));
        let flatpak_found = found
            .iter()
            .any(|executable| executable.installation_type == MelonDsInstallationType::FlatpakUser);
        let bindings = |roots: &MelonDsProfileDiscoveryRoots| {
            let profiles = discover_melonds_profiles(roots).profiles;
            let bind = |kind: MelonDsInstallationType| {
                let profile = profiles
                    .iter()
                    .find(|profile| profile.installation_type == kind)
                    .expect("profile discovered");
                resolve_melonds_native_launch_binding(profile)
            };
            (
                bind(MelonDsInstallationType::FlatpakUser),
                bind(MelonDsInstallationType::Native),
            )
        };

        set_in_memory_for_test("melonDS", None);
        let (_, native_unchosen) = bindings(&roots);
        set_in_memory_for_test(
            "melonDS",
            Some(Choice::Flatpak {
                app_id: FLATPAK_APP_ID.into(),
            }),
        );
        let (flatpak_chosen, native_when_flatpak_chosen) = bindings(&roots);
        set_in_memory_for_test(
            "melonDS",
            Some(Choice::Path {
                path: dir.path().join("gone/melonDS"),
            }),
        );
        let (flatpak_when_gone, native_when_gone) = bindings(&roots);
        set_in_memory_for_test("melonDS", None);

        // Without a choice the native AppImage is the native profile's program.
        assert!(
            native_unchosen
                .as_ref()
                .is_ok_and(|binding| binding.executable == appimage)
                || matches!(
                    &native_unchosen,
                    Err(blocker) if blocker.kind == MelonDsLaunchBlockerKind::AmbiguousExecutable
                ),
            "{native_unchosen:?}"
        );
        if flatpak_found {
            let binding = flatpak_chosen.expect("the saved Flatpak binds");
            assert_eq!(
                binding.installation,
                LaunchInstallation::Flatpak {
                    app_id: FLATPAK_APP_ID.into()
                }
            );
        } else {
            assert!(flatpak_chosen.is_err(), "{flatpak_chosen:?}");
        }
        assert!(
            native_when_flatpak_chosen.is_err(),
            "the native copy must not bind: {native_when_flatpak_chosen:?}"
        );
        assert!(flatpak_when_gone.is_err(), "{flatpak_when_gone:?}");
        assert!(native_when_gone.is_err(), "{native_when_gone:?}");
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
            let program = folder.join("melonDS");
            fs::write(&program, b"x").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            }
            programs.push(program);
        }
        let mut roots = MelonDsProfileDiscoveryRoots::from_environment().unwrap();
        roots.explicit_executables = programs.clone();
        let paths = |roots: &MelonDsProfileDiscoveryRoots| -> Vec<PathBuf> {
            executable_candidates(roots)
                .into_iter()
                .map(|executable| executable.path)
                .collect()
        };
        let before = paths(&roots);
        assert!(programs.iter().all(|program| before.contains(program)));
        crate::emulator_install_choice::set_in_memory_for_test(
            "melonDS",
            Some(crate::emulator_install_choice::Choice::Path {
                path: programs[1].clone(),
            }),
        );
        let chosen = paths(&roots);
        // A chosen installation that has gone falls back to the adapter's rules.
        crate::emulator_install_choice::set_in_memory_for_test(
            "melonDS",
            Some(crate::emulator_install_choice::Choice::Path {
                path: directory.path().join("gone"),
            }),
        );
        let fallback = paths(&roots);
        crate::emulator_install_choice::set_in_memory_for_test("melonDS", None);
        assert_eq!(chosen, vec![programs[1].clone()]);
        // A chosen copy that has gone never lets another copy start.
        assert!(fallback.is_empty(), "{fallback:?}");
    }
}
