//! Bounded, read-only discovery and profile inspection for native mGBA.
//!
//! mGBA can boot Game Boy, Game Boy Color, and Game Boy Advance content without
//! an external BIOS.  A configured BIOS is therefore optional evidence, never
//! a readiness prerequisite.  This module never writes mGBA configuration and
//! never executes a discovered binary.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const MGBA_MAX_PROFILES: usize = 16;
pub const MGBA_MAX_CONFIG_BYTES: u64 = 256 * 1024;
pub const MGBA_MAX_EXECUTABLE_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MgbaInstallationType {
    Native,
    Portable,
    Explicit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MgbaBiosState {
    NotConfigured,
    PresentUnverified,
    Missing,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MgbaConfigInspection {
    pub path: PathBuf,
    pub exists: bool,
    pub readable: bool,
    pub bios_path: Option<PathBuf>,
    pub bios: MgbaBiosState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MgbaExecutable {
    pub path: PathBuf,
    pub installation_type: MgbaInstallationType,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MgbaProfile {
    pub profile_id: String,
    pub installation_type: MgbaInstallationType,
    pub configuration_path: PathBuf,
    pub config_path: Option<PathBuf>,
    pub eligible: bool,
    pub blocker: Option<String>,
    pub executable_candidates: Vec<MgbaExecutable>,
    pub config: Option<MgbaConfigInspection>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MgbaProfileDiscovery {
    pub profiles: Vec<MgbaProfile>,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MgbaProfileDiscoveryRoots {
    pub home: PathBuf,
    pub xdg_config_home: PathBuf,
    pub explicit_configuration_roots: Vec<PathBuf>,
    pub portable_configuration_roots: Vec<PathBuf>,
    pub explicit_executables: Vec<PathBuf>,
    pub known_version_outputs: BTreeMap<PathBuf, String>,
}

impl MgbaProfileDiscoveryRoots {
    pub fn from_environment() -> Result<Self, MgbaDiscoveryError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or(MgbaDiscoveryError::HomeUnavailable)?;
        let xdg_config_home = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        Ok(Self {
            home,
            xdg_config_home,
            explicit_configuration_roots: Vec::new(),
            portable_configuration_roots: Vec::new(),
            explicit_executables: crate::emulator_install_choice::chosen_programs("mGBA"),
            known_version_outputs: BTreeMap::new(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MgbaDiscoveryError {
    HomeUnavailable,
}
impl std::fmt::Display for MgbaDiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HOME is not set")
    }
}
impl std::error::Error for MgbaDiscoveryError {}

fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::fs::PermissionsExt;
    regular(path)
        && fs::metadata(path).is_ok_and(|m| {
            m.len() <= MGBA_MAX_EXECUTABLE_BYTES && m.permissions().mode() & 0o111 != 0
        })
        && fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .is_ok_and(|file| file.metadata().is_ok_and(|m| m.is_file()))
}
#[cfg(not(unix))]
fn executable(path: &Path) -> bool {
    regular(path)
}

/// The installation the player chose in Emulator Setup wins over every other
/// one found; see [`crate::emulator_install_choice::prefer_chosen`].
fn executables(roots: &MgbaProfileDiscoveryRoots) -> Vec<MgbaExecutable> {
    crate::emulator_install_choice::prefer_chosen("mGBA", executables_all(roots), |executable| {
        &executable.path
    })
}

fn executables_all(roots: &MgbaProfileDiscoveryRoots) -> Vec<MgbaExecutable> {
    let mut paths: Vec<(PathBuf, MgbaInstallationType)> = roots
        .explicit_executables
        .iter()
        .cloned()
        .map(|p| (p, MgbaInstallationType::Explicit))
        .collect();
    if let Some(path_env) = env::var_os("PATH") {
        for dir in env::split_paths(&path_env) {
            paths.push((dir.join("mgba"), MgbaInstallationType::Native));
        }
    }
    paths.sort();
    paths.dedup();
    crate::path_alias::dedup_by_real_path(&mut paths, |entry| &entry.0);
    paths
        .into_iter()
        .filter(|(p, _)| executable(p))
        .map(|(path, installation_type)| MgbaExecutable {
            version: roots
                .known_version_outputs
                .get(&path)
                .and_then(|s| parse_mgba_version(s)),
            path,
            installation_type,
        })
        .collect()
}

fn config_path(root: &Path) -> Option<PathBuf> {
    [root.join("config.ini"), root.join("config.ini.bak")]
        .into_iter()
        .find(|p| regular(p))
}

fn inspect_config(path: &Path) -> MgbaConfigInspection {
    let bytes = fs::read(path).ok();
    let readable = bytes
        .as_ref()
        .is_some_and(|b| b.len() as u64 <= MGBA_MAX_CONFIG_BYTES);
    let text = bytes
        .filter(|b| b.len() as u64 <= MGBA_MAX_CONFIG_BYTES)
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default();
    let bios_path = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("bios"))
        .map(|(_, value)| PathBuf::from(value.trim().trim_matches('"')));
    let bios = match &bios_path {
        None => MgbaBiosState::NotConfigured,
        Some(path) if regular(path) => MgbaBiosState::PresentUnverified,
        Some(_) => MgbaBiosState::Missing,
    };
    MgbaConfigInspection {
        path: path.to_path_buf(),
        exists: true,
        readable,
        bios_path,
        bios,
    }
}

fn profile(
    root: PathBuf,
    installation_type: MgbaInstallationType,
    all: &[MgbaExecutable],
) -> MgbaProfile {
    let config_path = config_path(&root);
    let config = config_path.as_ref().map(|p| inspect_config(p));
    let matching: Vec<_> = all
        .iter()
        .filter(|e| binds(installation_type, e, all))
        .cloned()
        .collect();
    let eligible = !matching.is_empty() && config.as_ref().is_none_or(|c| c.readable);
    let blocker = (!eligible).then(|| {
        if matching.is_empty() {
            "no safe mGBA executable was discovered (it must be readable for launch verification)"
                .into()
        } else {
            "mGBA configuration is unreadable or oversized".into()
        }
    });
    MgbaProfile {
        profile_id: format!("mgba:{}", root.display()),
        installation_type,
        configuration_path: root,
        config_path,
        eligible,
        blocker,
        executable_candidates: matching,
        config,
    }
}

/// Whether `exe` starts with a profile of `profile_type`. An executable the
/// player named (an AppImage chosen in Emulator Setup, say) that has no
/// `portable.ini` beside it keeps its settings in `~/.config/mgba`, exactly as
/// an installed `mgba` does, so it serves the native profile; when there is
/// one, it is used there instead of an `mgba` found on PATH, because it is
/// the one the player chose.
fn binds(profile_type: MgbaInstallationType, exe: &MgbaExecutable, all: &[MgbaExecutable]) -> bool {
    let named_shared = |e: &MgbaExecutable| {
        e.installation_type == MgbaInstallationType::Explicit && !portable_beside(&e.path)
    };
    match profile_type {
        MgbaInstallationType::Explicit => true,
        MgbaInstallationType::Native if all.iter().any(named_shared) => named_shared(exe),
        _ => exe.installation_type == profile_type,
    }
}

/// mGBA's portable mode: a `portable.ini` beside the program.
fn portable_beside(program: &Path) -> bool {
    program
        .parent()
        .is_some_and(|folder| folder.join("portable.ini").exists())
}

pub fn discover_mgba_profiles(roots: &MgbaProfileDiscoveryRoots) -> MgbaProfileDiscovery {
    let mut candidates = vec![(
        roots.xdg_config_home.join("mgba"),
        MgbaInstallationType::Native,
    )];
    candidates.extend(
        roots
            .portable_configuration_roots
            .iter()
            .cloned()
            .map(|p| (p, MgbaInstallationType::Portable)),
    );
    candidates.extend(
        roots
            .explicit_configuration_roots
            .iter()
            .cloned()
            .map(|p| (p, MgbaInstallationType::Explicit)),
    );
    candidates.sort();
    candidates.dedup_by(|a, b| a.0 == b.0);
    let all = executables(roots);
    let profiles = candidates
        .into_iter()
        .filter(|(p, k)| {
            p.is_dir()
                || matches!(
                    k,
                    MgbaInstallationType::Explicit | MgbaInstallationType::Portable
                )
        })
        .take(MGBA_MAX_PROFILES)
        .map(|(p, k)| profile(p, k, &all))
        .collect();
    MgbaProfileDiscovery {
        profiles,
        complete: true,
    }
}

/// Parses bounded version output without executing a process.
pub fn parse_mgba_version(output: &str) -> Option<String> {
    let lower = output.to_ascii_lowercase();
    let start = lower.find("mgba")? + 4;
    let tail = output[start..].trim_start().trim_start_matches(['v', 'V']);
    let value: String = tail
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    (!value.is_empty() && value.starts_with(|c: char| c.is_ascii_digit())).then_some(value)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MgbaLaunchBlockerKind {
    ProfileIneligible,
    ExecutableMissing,
    AmbiguousExecutable,
    ExecutableUnsafe,
    ExecutableNotExecutable,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MgbaLaunchBlocker {
    pub kind: MgbaLaunchBlockerKind,
    pub detail: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MgbaGameRequest {
    pub verified_game_key: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MgbaNativeLaunchBinding {
    pub executable: PathBuf,
}

pub fn resolve_mgba_native_launch_binding(
    profile: &MgbaProfile,
) -> Result<MgbaNativeLaunchBinding, MgbaLaunchBlocker> {
    if !profile.eligible {
        return Err(MgbaLaunchBlocker {
            kind: MgbaLaunchBlockerKind::ProfileIneligible,
            detail: profile
                .blocker
                .clone()
                .unwrap_or_else(|| "profile is not eligible".into()),
        });
    }
    let valid: Vec<_> = profile
        .executable_candidates
        .iter()
        .filter(|e| binds(profile.installation_type, e, &profile.executable_candidates))
        .filter(|e| executable(&e.path))
        .collect();
    match valid.as_slice() {
        [one] => Ok(MgbaNativeLaunchBinding {
            executable: one.path.clone(),
        }),
        [] => Err(MgbaLaunchBlocker {
            kind: MgbaLaunchBlockerKind::ExecutableMissing,
            detail: "no safe executable matches this profile".into(),
        }),
        _ => Err(MgbaLaunchBlocker {
            kind: MgbaLaunchBlockerKind::AmbiguousExecutable,
            detail: "more than one safe executable matches this profile".into(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;
    #[cfg(unix)]
    fn mark_exec(p: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut m = fs::metadata(p).unwrap().permissions();
        m.set_mode(0o755);
        fs::set_permissions(p, m).unwrap();
    }
    #[test]
    fn version_is_bounded_and_optional() {
        assert_eq!(parse_mgba_version("mGBA 0.10.3"), Some("0.10.3".into()));
        assert_eq!(parse_mgba_version("unknown"), None);
    }
    #[test]
    fn discovers_explicit_executable_and_optional_bios() {
        let d = tempdir().unwrap();
        let root = d.path().join("profile");
        fs::create_dir_all(&root).unwrap();
        let exe = d.path().join("mgba");
        fs::write(&exe, b"x").unwrap();
        #[cfg(unix)]
        mark_exec(&exe);
        let bios = d.path().join("gba.bin");
        fs::write(&bios, b"bios").unwrap();
        fs::write(
            root.join("config.ini"),
            format!("bios = {}\n", bios.display()),
        )
        .unwrap();
        let roots = MgbaProfileDiscoveryRoots {
            home: d.path().into(),
            xdg_config_home: d.path().join("none"),
            explicit_configuration_roots: vec![root],
            portable_configuration_roots: vec![],
            explicit_executables: vec![exe],
            known_version_outputs: BTreeMap::new(),
        };
        let p = &discover_mgba_profiles(&roots).profiles[0];
        assert!(p.eligible);
        assert_eq!(
            p.config.as_ref().unwrap().bios,
            MgbaBiosState::PresentUnverified
        );
        assert!(resolve_mgba_native_launch_binding(p).is_ok());
    }

    /// The owner's case: an mGBA AppImage named as the program (no
    /// `portable.ini` beside it) uses `~/.config/mgba`, so Play starts that
    /// AppImage with the native profile. With `portable.ini` beside it, it
    /// keeps its own settings and is not bound to `~/.config/mgba`.
    #[test]
    fn a_named_appimage_without_portable_ini_serves_the_native_profile() {
        let d = tempdir().unwrap();
        let config = d.path().join("config");
        fs::create_dir_all(config.join("mgba")).unwrap();
        let apps = d.path().join("Applications/mGBA");
        fs::create_dir_all(&apps).unwrap();
        let appimage = apps.join("mGBA.AppImage");
        fs::write(&appimage, b"x").unwrap();
        #[cfg(unix)]
        mark_exec(&appimage);
        let roots = MgbaProfileDiscoveryRoots {
            home: d.path().into(),
            xdg_config_home: config.clone(),
            explicit_configuration_roots: vec![],
            portable_configuration_roots: vec![],
            explicit_executables: vec![appimage.clone()],
            known_version_outputs: BTreeMap::new(),
        };
        let native = |roots: &MgbaProfileDiscoveryRoots| {
            discover_mgba_profiles(roots)
                .profiles
                .into_iter()
                .find(|p| p.installation_type == MgbaInstallationType::Native)
                .expect("the native profile is listed")
        };
        let profile = native(&roots);
        assert!(profile.eligible, "{profile:?}");
        assert_eq!(
            resolve_mgba_native_launch_binding(&profile).map(|b| b.executable),
            Ok(appimage.clone())
        );

        fs::write(apps.join("portable.ini"), b"").unwrap();
        let profile = native(&roots);
        assert!(
            !profile
                .executable_candidates
                .iter()
                .any(|e| e.path == appimage
                    && binds(
                        MgbaInstallationType::Native,
                        e,
                        &profile.executable_candidates
                    )),
            "{profile:?}"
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
            let program = folder.join("mgba");
            fs::write(&program, b"x").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            }
            programs.push(program);
        }
        let mut roots = MgbaProfileDiscoveryRoots::from_environment().unwrap();
        roots.explicit_executables = programs.clone();
        let paths = |roots: &MgbaProfileDiscoveryRoots| -> Vec<PathBuf> {
            executables(roots)
                .into_iter()
                .map(|executable| executable.path)
                .collect()
        };
        let before = paths(&roots);
        assert!(programs.iter().all(|program| before.contains(program)));
        crate::emulator_install_choice::set_in_memory_for_test(
            "mGBA",
            Some(crate::emulator_install_choice::Choice::Path {
                path: programs[1].clone(),
            }),
        );
        let chosen = paths(&roots);
        // A chosen installation that has gone never lets another copy start.
        crate::emulator_install_choice::set_in_memory_for_test(
            "mGBA",
            Some(crate::emulator_install_choice::Choice::Path {
                path: directory.path().join("gone"),
            }),
        );
        let fallback = paths(&roots);
        crate::emulator_install_choice::set_in_memory_for_test("mGBA", None);
        assert_eq!(chosen, vec![programs[1].clone()]);
        assert!(fallback.is_empty(), "{fallback:?}");
    }
}
