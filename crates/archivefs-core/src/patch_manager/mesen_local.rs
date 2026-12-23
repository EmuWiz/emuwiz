//! Bounded, read-only discovery for the upstream Mesen 2 Linux program.
//!
//! Evidence: SourMesen/Mesen2's current Linux workflow publishes `Mesen`,
//! its AppImage also embeds `Mesen`, and `CommandLineHelper` accepts an
//! existing file path as content.  The AppImage is intentionally not a
//! candidate here: this adapter never changes execute permission and this
//! repository has no Mesen-specific managed-AppImage trust path.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const MESEN_MAX_PROFILES: usize = 16;
pub const MESEN_MAX_CONFIG_BYTES: u64 = 256 * 1024;
const EXECUTABLE_NAMES: &[&str] = &["Mesen"];
const SETTINGS_FILE: &str = "settings.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MesenInstallationType {
    Native,
    Explicit,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MesenExecutable {
    pub path: PathBuf,
    pub installation_type: MesenInstallationType,
    pub version: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MesenConfigInspection {
    pub path: PathBuf,
    pub exists: bool,
    pub readable: bool,
    pub oversized: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MesenProfile {
    pub profile_id: String,
    pub installation_type: MesenInstallationType,
    pub configuration_path: PathBuf,
    pub config_path: PathBuf,
    pub config: MesenConfigInspection,
    pub eligible: bool,
    pub blocker: Option<String>,
    pub executable_candidates: Vec<MesenExecutable>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MesenProfileDiscovery {
    pub profiles: Vec<MesenProfile>,
    pub complete: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MesenProfileDiscoveryRoots {
    pub home: PathBuf,
    pub xdg_config_home: PathBuf,
    pub explicit_configuration_roots: Vec<PathBuf>,
    pub explicit_executables: Vec<PathBuf>,
    /// Version text per executable path. Never guessed: filled only from
    /// still-current explicit checks recorded by
    /// `launch::mesen_version::apply_version_evidence`.
    pub known_version_outputs: BTreeMap<PathBuf, String>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MesenDiscoveryError {
    HomeUnavailable,
}
impl std::fmt::Display for MesenDiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HOME is not set")
    }
}
impl std::error::Error for MesenDiscoveryError {}
impl MesenProfileDiscoveryRoots {
    pub fn from_environment() -> Result<Self, MesenDiscoveryError> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or(MesenDiscoveryError::HomeUnavailable)?;
        let xdg_config_home = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        Ok(Self {
            home,
            xdg_config_home,
            explicit_configuration_roots: vec![],
            explicit_executables: crate::emulator_install_choice::chosen_programs("Mesen"),
            known_version_outputs: BTreeMap::new(),
        })
    }
}
fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
}
#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    regular(path) && fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}
#[cfg(not(unix))]
fn executable(path: &Path) -> bool {
    regular(path)
}
fn inspect_config(path: PathBuf) -> MesenConfigInspection {
    let meta = fs::symlink_metadata(&path).ok();
    let exists = meta
        .as_ref()
        .is_some_and(|m| m.is_file() && !m.file_type().is_symlink());
    let oversized = meta
        .as_ref()
        .is_some_and(|m| m.len() > MESEN_MAX_CONFIG_BYTES);
    let readable = exists && !oversized && fs::read(&path).is_ok();
    MesenConfigInspection {
        path,
        exists,
        readable,
        oversized,
    }
}
/// The installation the player chose in Emulator Setup wins over every other
/// one found; see [`crate::emulator_install_choice::prefer_chosen`].
fn executables(roots: &MesenProfileDiscoveryRoots) -> Vec<MesenExecutable> {
    crate::emulator_install_choice::prefer_chosen("Mesen", executables_all(roots), |executable| {
        &executable.path
    })
}

fn executables_all(roots: &MesenProfileDiscoveryRoots) -> Vec<MesenExecutable> {
    let mut paths: Vec<(PathBuf, MesenInstallationType)> = Vec::new();
    if let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path) {
            for name in EXECUTABLE_NAMES {
                paths.push((dir.join(name), MesenInstallationType::Native));
            }
        }
    }
    // The chosen program keeps the type its location gives it (see
    // `emulator_install_choice::set_by_hand`).
    let listed = crate::emulator_install_choice::listed_programs(
        "Mesen",
        &roots.explicit_executables,
        &paths,
        MesenInstallationType::Explicit,
        MesenInstallationType::Native,
    );
    paths.extend(listed);
    paths.sort();
    paths.dedup();
    crate::path_alias::dedup_by_real_path(&mut paths, |entry| &entry.0);
    paths
        .into_iter()
        .filter(|(p, _)| executable(p))
        .map(|(path, installation_type)| MesenExecutable {
            version: roots
                .known_version_outputs
                .get(&path)
                .and_then(|s| parse_mesen_version(s)),
            path,
            installation_type,
        })
        .collect()
}
pub fn parse_mesen_version(output: &str) -> Option<String> {
    let lower = output.to_ascii_lowercase();
    let start = lower.find("mesen")? + 5;
    let value: String = output[start..]
        .trim_start()
        .trim_start_matches(['v', 'V'])
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    (!value.is_empty() && value.chars().next().is_some_and(|c| c.is_ascii_digit())).then_some(value)
}
pub fn discover_mesen_profiles(roots: &MesenProfileDiscoveryRoots) -> MesenProfileDiscovery {
    let mut candidates = vec![(
        roots.xdg_config_home.join("Mesen2"),
        MesenInstallationType::Native,
    )];
    candidates.extend(
        roots
            .explicit_configuration_roots
            .iter()
            .cloned()
            .map(|p| (p, MesenInstallationType::Explicit)),
    );
    // Portable profiles are selected by Mesen itself before the default root.
    let all = executables(roots);
    candidates.extend(all.iter().filter_map(|e| {
        let root = e.path.parent()?;
        root.join(SETTINGS_FILE)
            .exists()
            .then(|| (root.to_path_buf(), MesenInstallationType::Explicit))
    }));
    candidates.sort();
    candidates.dedup_by(|a, b| a.0 == b.0);
    let profiles = candidates.into_iter().filter(|(root, kind)| root.is_dir() || *kind == MesenInstallationType::Explicit || !all.is_empty()).take(MESEN_MAX_PROFILES).map(|(root, kind)| {
        let config_path = root.join(SETTINGS_FILE); let config = inspect_config(config_path.clone());
        let matching: Vec<_> = all.iter().filter(|e| {
            let portable = e.path.parent().map(|p| p.join(SETTINGS_FILE));
            let actual = portable.filter(|p| p.exists()).unwrap_or_else(|| roots.xdg_config_home.join("Mesen2/settings.json"));
            actual == config_path
        }).cloned().collect();
        let eligible = !matching.is_empty() && config.readable;
        let blocker = (!eligible).then(|| if matching.is_empty() { "no safe Mesen executable was discovered".into() } else { "Mesen settings.json is missing, unreadable, or oversized; launching would open its first-run configuration wizard".into() });
        MesenProfile { profile_id: format!("mesen:{}", root.display()), installation_type: kind, configuration_path: root, config_path, config, eligible, blocker, executable_candidates: matching }
    }).collect();
    MesenProfileDiscovery {
        profiles,
        complete: true,
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MesenLaunchBlockerKind {
    ProfileIneligible,
    ExecutableMissing,
    AmbiguousExecutable,
    ExecutableUnsafe,
    ExecutableNotExecutable,
    UnsupportedInstallationType,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MesenLaunchBlocker {
    pub kind: MesenLaunchBlockerKind,
    pub detail: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MesenNativeLaunchBinding {
    pub executable: PathBuf,
}
pub fn resolve_mesen_native_launch_binding(
    profile: &MesenProfile,
) -> Result<MesenNativeLaunchBinding, MesenLaunchBlocker> {
    if !profile.eligible {
        return Err(MesenLaunchBlocker {
            kind: MesenLaunchBlockerKind::ProfileIneligible,
            detail: profile
                .blocker
                .clone()
                .unwrap_or_else(|| "profile is not eligible".into()),
        });
    }
    if !matches!(
        profile.installation_type,
        MesenInstallationType::Native | MesenInstallationType::Explicit
    ) {
        return Err(MesenLaunchBlocker {
            kind: MesenLaunchBlockerKind::UnsupportedInstallationType,
            detail: "unsupported Mesen installation type".into(),
        });
    }
    let valid: Vec<_> = profile
        .executable_candidates
        .iter()
        .filter(|e| executable(&e.path))
        .collect();
    match valid.as_slice() {
        [one] => Ok(MesenNativeLaunchBinding {
            executable: one.path.clone(),
        }),
        [] => Err(MesenLaunchBlocker {
            kind: MesenLaunchBlockerKind::ExecutableMissing,
            detail: "no safe Mesen executable matches this profile".into(),
        }),
        _ => Err(MesenLaunchBlocker {
            kind: MesenLaunchBlockerKind::AmbiguousExecutable,
            detail: "more than one safe Mesen executable matches this profile".into(),
        }),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[cfg(unix)]
    fn exec(p: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut x = fs::metadata(p).unwrap().permissions();
        x.set_mode(0o755);
        fs::set_permissions(p, x).unwrap();
    }
    fn roots(d: &Path, exe: Vec<PathBuf>) -> MesenProfileDiscoveryRoots {
        MesenProfileDiscoveryRoots {
            home: d.into(),
            xdg_config_home: d.join("config"),
            explicit_configuration_roots: vec![d.join("profile")],
            explicit_executables: exe,
            known_version_outputs: BTreeMap::new(),
        }
    }
    #[test]
    fn discovers_usable_native_mesen() {
        let d = tempdir().unwrap();
        fs::create_dir_all(d.path().join("profile")).unwrap();
        let e = d.path().join("profile/Mesen");
        fs::write(&e, b"x").unwrap();
        #[cfg(unix)]
        exec(&e);
        fs::create_dir_all(d.path().join("profile")).unwrap();
        fs::write(d.path().join("profile/settings.json"), b"{}").unwrap();
        let x = discover_mesen_profiles(&roots(d.path(), vec![e]));
        let usable = x
            .profiles
            .iter()
            .find(|p| p.eligible)
            .expect("a usable Mesen profile is discovered");
        assert!(resolve_mesen_native_launch_binding(usable).is_ok());
    }
    #[test]
    fn no_executable_is_found_but_unusable_profile_is_reported() {
        let d = tempdir().unwrap();
        fs::create_dir_all(d.path().join("profile")).unwrap();
        fs::write(d.path().join("profile/settings.json"), b"{}").unwrap();
        let x = discover_mesen_profiles(&roots(d.path(), vec![]));
        assert!(!x.profiles[0].eligible);
        assert_eq!(
            resolve_mesen_native_launch_binding(&x.profiles[0])
                .unwrap_err()
                .kind,
            MesenLaunchBlockerKind::ProfileIneligible
        );
    }
    #[test]
    fn non_executable_is_refused() {
        let d = tempdir().unwrap();
        let e = d.path().join("Mesen");
        fs::write(&e, b"x").unwrap();
        fs::create_dir_all(d.path().join("profile")).unwrap();
        fs::write(d.path().join("profile/settings.json"), b"{}").unwrap();
        assert!(!discover_mesen_profiles(&roots(d.path(), vec![e])).profiles[0].eligible);
    }
    #[test]
    fn version_parser_preserves_the_mesen_2_major_version() {
        assert_eq!(parse_mesen_version("Mesen v2.1.1"), Some("2.1.1".into()));
        assert_eq!(parse_mesen_version("Mesen 2.0.0"), Some("2.0.0".into()));
        assert_eq!(parse_mesen_version("not an emulator"), None);
    }
    #[test]
    fn portable_settings_own_the_executable_not_the_default_profile() {
        let d = tempdir().unwrap();
        let portable = d.path().join("portable");
        fs::create_dir_all(&portable).unwrap();
        fs::create_dir_all(d.path().join("config/Mesen2")).unwrap();
        fs::write(d.path().join("config/Mesen2/settings.json"), b"{}").unwrap();
        fs::write(portable.join("settings.json"), b"{}").unwrap();
        let exe = portable.join("Mesen");
        fs::write(&exe, b"never run").unwrap();
        #[cfg(unix)]
        exec(&exe);
        let discovery = discover_mesen_profiles(&roots(d.path(), vec![exe.clone()]));
        let default = discovery
            .profiles
            .iter()
            .find(|p| p.configuration_path == d.path().join("config/Mesen2"))
            .unwrap();
        assert!(!default.eligible);
        let actual = discovery
            .profiles
            .iter()
            .find(|p| p.configuration_path == portable)
            .unwrap();
        assert!(actual.eligible);
        assert_eq!(
            resolve_mesen_native_launch_binding(actual)
                .unwrap()
                .executable,
            exe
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
            let program = folder.join("Mesen");
            fs::write(&program, b"x").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            }
            programs.push(program);
        }
        let mut roots = MesenProfileDiscoveryRoots::from_environment().unwrap();
        roots.explicit_executables = programs.clone();
        let paths = |roots: &MesenProfileDiscoveryRoots| -> Vec<PathBuf> {
            executables(roots)
                .into_iter()
                .map(|executable| executable.path)
                .collect()
        };
        let before = paths(&roots);
        assert!(programs.iter().all(|program| before.contains(program)));
        crate::emulator_install_choice::set_in_memory_for_test(
            "Mesen",
            Some(crate::emulator_install_choice::Choice::Path {
                path: programs[1].clone(),
            }),
        );
        let chosen = paths(&roots);
        // A chosen installation that has gone never lets another copy start.
        crate::emulator_install_choice::set_in_memory_for_test(
            "Mesen",
            Some(crate::emulator_install_choice::Choice::Path {
                path: directory.path().join("gone"),
            }),
        );
        let fallback = paths(&roots);
        crate::emulator_install_choice::set_in_memory_for_test("Mesen", None);
        assert_eq!(chosen, vec![programs[1].clone()]);
        assert!(fallback.is_empty(), "{fallback:?}");
    }

    /// A portable Mesen (`settings.json` beside it), chosen in Emulator
    /// Setup in a folder of its own while `~/.config/Mesen2` also exists:
    /// Play binds it with the folder beside it, never the ordinary one.
    #[test]
    fn a_chosen_portable_copy_keeps_the_settings_beside_it() {
        let _guard = crate::emulator_install_choice::test_guard();
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let beside = root.join("games/mesen");
        fs::create_dir_all(&beside).unwrap();
        fs::write(beside.join(SETTINGS_FILE), b"{}").unwrap();
        fs::create_dir_all(root.join("config/Mesen2")).unwrap();
        fs::write(root.join("config/Mesen2").join(SETTINGS_FILE), b"{}").unwrap();
        let program = beside.join("Mesen");
        fs::write(&program, b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        }
        crate::emulator_install_choice::set_in_memory_for_test(
            "Mesen",
            Some(crate::emulator_install_choice::Choice::Path {
                path: program.clone(),
            }),
        );
        let roots = MesenProfileDiscoveryRoots {
            home: root.to_path_buf(),
            xdg_config_home: root.join("config"),
            explicit_configuration_roots: Vec::new(),
            // Exactly what `from_environment` takes.
            explicit_executables: crate::emulator_install_choice::chosen_programs("Mesen"),
            known_version_outputs: BTreeMap::new(),
        };
        let bound: Vec<(PathBuf, PathBuf)> = discover_mesen_profiles(&roots)
            .profiles
            .iter()
            .filter(|profile| profile.eligible)
            .filter_map(|profile| {
                resolve_mesen_native_launch_binding(profile)
                    .ok()
                    .map(|binding| (binding.executable, profile.configuration_path.clone()))
            })
            .collect();
        crate::emulator_install_choice::set_in_memory_for_test("Mesen", None);
        assert_eq!(bound, vec![(program, beside)]);
    }
}
