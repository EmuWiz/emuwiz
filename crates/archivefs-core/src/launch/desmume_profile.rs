//! Bounded, read-only native DeSmuME discovery.
//!
//! Current upstream command-line parsing accepts one positional NDS file. The
//! normal Linux GUI executable is `desmume`; V1 deliberately does not treat
//! the separate CLI frontend, Flatpak, or an AppImage as interchangeable.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const DESMUME_MAX_EXPLICIT_EXECUTABLES: usize = 16;
const NATIVE_EXECUTABLE: &str = "desmume";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DesmumeInstallationType {
    Native,
    Explicit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesmumeExecutable {
    pub path: PathBuf,
    pub installation_type: DesmumeInstallationType,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesmumeProfile {
    pub profile_id: String,
    pub installation_type: DesmumeInstallationType,
    pub eligible: bool,
    pub blocker: Option<String>,
    pub executable: Option<DesmumeExecutable>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesmumeProfileDiscovery {
    pub profiles: Vec<DesmumeProfile>,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DesmumeProfileDiscoveryRoots {
    pub explicit_executables: Vec<PathBuf>,
    pub path_env: Option<std::ffi::OsString>,
    pub known_version_outputs: BTreeMap<PathBuf, String>,
}
impl DesmumeProfileDiscoveryRoots {
    pub fn from_environment() -> Self {
        Self {
            explicit_executables: crate::emulator_install_choice::chosen_programs("DeSmuME"),
            path_env: env::var_os("PATH"),
            ..Self::default()
        }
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

pub fn parse_desmume_version(output: &str) -> Option<String> {
    let lower = output.to_ascii_lowercase();
    let start = lower.find("desmume")? + "desmume".len();
    let version: String = output[start..]
        .trim_start()
        .trim_start_matches(['-', 'v', 'V'])
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    (!version.is_empty()).then_some(version)
}

fn profile(
    path: PathBuf,
    installation_type: DesmumeInstallationType,
    versions: &BTreeMap<PathBuf, String>,
) -> DesmumeProfile {
    let safe = path.file_name().and_then(|name| name.to_str()) == Some(NATIVE_EXECUTABLE)
        && executable(&path);
    let executable = safe.then(|| DesmumeExecutable {
        version: versions
            .get(&path)
            .and_then(|value| parse_desmume_version(value)),
        path: path.clone(),
        installation_type,
    });
    DesmumeProfile {
        profile_id: format!(
            "desmume:{}:{}",
            match installation_type {
                DesmumeInstallationType::Native => "native",
                DesmumeInstallationType::Explicit => "explicit",
            },
            path.display()
        ),
        installation_type,
        eligible: executable.is_some(),
        executable,
        blocker: (!safe).then(|| {
            "DeSmuME requires an exact regular executable named desmume with an execute bit".into()
        }),
    }
}

pub fn discover_desmume_profiles(roots: &DesmumeProfileDiscoveryRoots) -> DesmumeProfileDiscovery {
    let mut paths: Vec<(PathBuf, DesmumeInstallationType)> = Vec::new();
    if let Some(path_env) = &roots.path_env {
        // Absolute `PATH` entries only: an empty, `.` or relative entry would
        // make a `desmume` in the working directory a "native installation"
        // (Night Watch S05-01).
        paths.extend(
            crate::external_tools::absolute_path_directories(Some(path_env))
                .into_iter()
                .map(|directory| {
                    (
                        directory.join(NATIVE_EXECUTABLE),
                        DesmumeInstallationType::Native,
                    )
                }),
        );
    }
    // The chosen program keeps the type its location gives it (see
    // `emulator_install_choice::set_by_hand`).
    let listed = crate::emulator_install_choice::listed_programs(
        "DeSmuME",
        &roots.explicit_executables[..roots
            .explicit_executables
            .len()
            .min(DESMUME_MAX_EXPLICIT_EXECUTABLES)],
        &paths,
        DesmumeInstallationType::Explicit,
        DesmumeInstallationType::Native,
    );
    paths.extend(listed);
    paths.sort();
    // One profile per program. A program both set by hand and found on PATH
    // keeps its Native profile (sorted first): two eligible profiles for one
    // program made Play refuse to pick one.
    paths.dedup_by(|later, kept| later.0 == kept.0);
    let paths =
        crate::emulator_install_choice::prefer_chosen("DeSmuME", paths, |entry| entry.0.as_path());

    DesmumeProfileDiscovery {
        profiles: paths
            .into_iter()
            .filter(|(path, _)| path.exists())
            .map(|(path, kind)| profile(path, kind, &roots.known_version_outputs))
            .collect(),
        complete: true,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesmumeLaunchBlockerKind {
    ProfileIneligible,
    ExecutableMissing,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesmumeLaunchBlocker {
    pub kind: DesmumeLaunchBlockerKind,
    pub detail: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesmumeNativeLaunchBinding {
    pub executable: PathBuf,
}

pub fn resolve_desmume_native_launch_binding(
    profile: &DesmumeProfile,
) -> Result<DesmumeNativeLaunchBinding, DesmumeLaunchBlocker> {
    if !profile.eligible {
        return Err(DesmumeLaunchBlocker {
            kind: DesmumeLaunchBlockerKind::ProfileIneligible,
            detail: profile
                .blocker
                .clone()
                .unwrap_or_else(|| "DeSmuME profile is ineligible".into()),
        });
    }
    let Some(executable) = profile
        .executable
        .as_ref()
        .filter(|exe| executable(&exe.path))
    else {
        return Err(DesmumeLaunchBlocker {
            kind: DesmumeLaunchBlockerKind::ExecutableMissing,
            detail: "the exact discovered DeSmuME executable is no longer safe".into(),
        });
    };
    Ok(DesmumeNativeLaunchBinding {
        executable: executable.path.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[cfg(unix)]
    fn mark_exec(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).unwrap();
    }
    #[test]
    fn native_and_explicit_exact_desmume_are_discovered_without_substitution() {
        let dir = tempdir().unwrap();
        let executable = dir.path().join("desmume");
        fs::write(&executable, b"x").unwrap();
        #[cfg(unix)]
        mark_exec(&executable);
        let found = discover_desmume_profiles(&DesmumeProfileDiscoveryRoots {
            path_env: Some(dir.path().as_os_str().to_owned()),
            explicit_executables: vec![executable.clone()],
            ..Default::default()
        });
        // The same program named both ways is one profile (its Native one):
        // two eligible profiles for one program left Play unable to choose.
        let eligible: Vec<_> = found
            .profiles
            .iter()
            .filter(|profile| profile.eligible)
            .collect();
        assert_eq!(eligible.len(), 1, "{found:?}");
        assert_eq!(
            eligible[0].installation_type,
            DesmumeInstallationType::Native
        );
        assert_eq!(
            resolve_desmume_native_launch_binding(eligible[0])
                .unwrap()
                .executable,
            executable
        );
    }
    #[test]
    fn wrong_or_non_executable_explicit_path_is_refused() {
        let dir = tempdir().unwrap();
        let executable = dir.path().join("desmume-cli");
        fs::write(&executable, b"x").unwrap();
        #[cfg(unix)]
        mark_exec(&executable);
        assert!(
            !discover_desmume_profiles(&DesmumeProfileDiscoveryRoots {
                explicit_executables: vec![executable],
                ..Default::default()
            })
            .profiles[0]
                .eligible
        );
    }

    /// A path to `target` that is relative to the process working directory,
    /// built from `..` components, so a test can hand discovery a *relative*
    /// `PATH` entry that really does contain the file.
    #[cfg(unix)]
    fn relative_from_cwd(target: &Path) -> PathBuf {
        let cwd = std::env::current_dir().unwrap();
        let mut relative = PathBuf::new();
        for _ in cwd.components().skip(1) {
            relative.push("..");
        }
        relative.join(target.strip_prefix("/").unwrap())
    }

    /// Night Watch S05-01: a `desmume` reachable only through a relative,
    /// `.` or empty `PATH` entry is not a native installation.
    #[cfg(unix)]
    #[test]
    fn relative_and_empty_path_entries_never_yield_a_native_profile() {
        let dir = tempdir().unwrap();
        let executable = dir.path().join("desmume");
        fs::write(&executable, b"x").unwrap();
        mark_exec(&executable);
        let relative_dir = relative_from_cwd(dir.path());
        assert!(
            relative_dir.join("desmume").is_file(),
            "the relative entry must really reach the stub for this test to mean anything"
        );
        let mut path_env = std::ffi::OsString::new();
        path_env.push(&relative_dir);
        path_env.push(":.::");
        let found = discover_desmume_profiles(&DesmumeProfileDiscoveryRoots {
            path_env: Some(path_env),
            ..Default::default()
        });
        assert!(
            found.profiles.is_empty(),
            "relative PATH entries produced profiles: {:?}",
            found.profiles
        );
        // The same stub through its absolute directory is still found.
        let found = discover_desmume_profiles(&DesmumeProfileDiscoveryRoots {
            path_env: Some(dir.path().as_os_str().to_owned()),
            ..Default::default()
        });
        assert_eq!(found.profiles.iter().filter(|p| p.eligible).count(), 1);
    }
}

#[cfg(test)]
mod chosen_installation_tests {
    use super::*;
    use std::fs;

    /// With two installations found, the one the player chose in Emulator
    /// Setup is the only one a launch profile is offered for.
    #[test]
    fn the_chosen_installation_alone_is_offered_for_launch() {
        let _guard = crate::emulator_install_choice::test_guard();
        let directory = tempfile::tempdir().unwrap();
        let mut programs = Vec::new();
        for name in ["first", "second"] {
            let folder = directory.path().join(name);
            fs::create_dir_all(&folder).unwrap();
            let program = folder.join("desmume");
            fs::write(&program, b"x").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            }
            programs.push(program);
        }
        let mut roots = DesmumeProfileDiscoveryRoots::from_environment();
        roots.path_env = None;
        roots.explicit_executables = programs.clone();
        let offered = |roots: &DesmumeProfileDiscoveryRoots| -> Vec<String> {
            discover_desmume_profiles(roots)
                .profiles
                .into_iter()
                .map(|profile| profile.profile_id)
                .collect()
        };
        let mentions = |ids: &[String], program: &Path| {
            ids.iter()
                .any(|id| id.contains(&program.display().to_string()))
        };
        let before = offered(&roots);
        assert!(programs.iter().all(|program| mentions(&before, program)));
        crate::emulator_install_choice::set_in_memory_for_test(
            "DeSmuME",
            Some(crate::emulator_install_choice::Choice::Path {
                path: programs[1].clone(),
            }),
        );
        let chosen = offered(&roots);
        crate::emulator_install_choice::set_in_memory_for_test(
            "DeSmuME",
            Some(crate::emulator_install_choice::Choice::Path {
                path: directory.path().join("gone"),
            }),
        );
        let fallback = offered(&roots);
        crate::emulator_install_choice::set_in_memory_for_test("DeSmuME", None);
        assert_eq!(chosen.len(), 1);
        assert!(mentions(&chosen, &programs[1]));
        // A chosen installation that has gone never lets another copy start.
        assert!(
            programs.iter().all(|program| !mentions(&fallback, program)),
            "{fallback:?}"
        );
    }
}
