//! Bounded discovery for the reviewed openMSX cartridge profiles.
//!
//! V1 deliberately discovers only the exact `openmsx` executable from PATH or
//! an explicitly supplied path. Machine selection is bound by the launch
//! command (`C-BIOS_MSX1`/`C-BIOS_MSX2`); no openMSX configuration is read or
//! written here.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMsxInstallationType {
    Native,
    Explicit,
    /// The Flatpak's launcher script (`exports/bin/org.openmsx.openMSX`).
    Flatpak,
}

/// openMSX's Flatpak id.
pub const FLATPAK_APP_ID: &str = "org.openmsx.openMSX";

/// Whether `path` is the launcher script Flatpak exports for openMSX.
#[must_use]
pub fn is_flatpak_launcher(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == FLATPAK_APP_ID)
}

/// The launcher scripts of an installed openMSX Flatpak: the per-user and the
/// system-wide export folders. A file is listed only if it exists.
#[must_use]
pub fn flatpak_launchers() -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if let Some(home) = env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
    {
        folders.push(home.join(".local/share/flatpak/exports/bin"));
    }
    folders.push(PathBuf::from("/var/lib/flatpak/exports/bin"));
    folders
        .into_iter()
        .map(|folder| folder.join(FLATPAK_APP_ID))
        .filter(|path| executable(path))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMsxExecutable {
    pub path: PathBuf,
    pub installation_type: OpenMsxInstallationType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMsxProfile {
    pub profile_id: String,
    pub installation_type: OpenMsxInstallationType,
    pub eligible: bool,
    pub blocker: Option<String>,
    pub executable: OpenMsxExecutable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMsxProfileDiscovery {
    pub profiles: Vec<OpenMsxProfile>,
    pub complete: bool,
}

/// Adapter-local openMSX readiness evidence. openMSX has no configuration
/// inspection in this adapter and no detected version source, so neither is
/// represented as if it existed. Machine selection is the explicit typed
/// command binding, not a guessed user configuration value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMsxReadinessEvidence {
    pub profile_id: String,
    pub executable: Option<OpenMsxExecutable>,
    pub version: Option<String>,
    pub supported_systems: Vec<String>,
    pub machine_bindings: Vec<(String, String)>,
    pub config_inspected: bool,
    pub ready: bool,
    pub first_blocker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpenMsxProfileDiscoveryRoots {
    pub explicit_executables: Vec<PathBuf>,
    pub path_env: Option<std::ffi::OsString>,
}

impl OpenMsxProfileDiscoveryRoots {
    pub fn from_environment() -> Self {
        Self {
            explicit_executables: {
                let mut programs = crate::emulator_install_choice::chosen_programs("openMSX");
                // The Flatpak is found like a program on PATH: nothing puts
                // it there.
                for launcher in flatpak_launchers() {
                    if !programs.contains(&launcher) {
                        programs.push(launcher);
                    }
                }
                programs
            },
            path_env: env::var_os("PATH"),
        }
    }
}

fn executable(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn discover_openmsx_profiles(roots: &OpenMsxProfileDiscoveryRoots) -> OpenMsxProfileDiscovery {
    let mut paths = Vec::new();
    for path in &roots.explicit_executables {
        if executable(path) && !paths.contains(path) {
            paths.push(path.clone());
        }
    }
    if let Some(path_env) = &roots.path_env {
        for dir in env::split_paths(path_env) {
            let path = dir.join("openmsx");
            if executable(&path) && !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    let paths =
        crate::emulator_install_choice::prefer_chosen("openMSX", paths, |path| path.as_path());
    let profiles = paths
        .into_iter()
        .map(|path| {
            // Only a program set by hand is `Explicit`; the chosen one keeps
            // its location's type (see `emulator_install_choice::set_by_hand`).
            let installation_type = if is_flatpak_launcher(&path) {
                OpenMsxInstallationType::Flatpak
            } else if crate::emulator_install_choice::set_by_hand(
                "openMSX",
                &path,
                &roots.explicit_executables,
            ) {
                OpenMsxInstallationType::Explicit
            } else {
                OpenMsxInstallationType::Native
            };
            OpenMsxProfile {
                profile_id: format!("openmsx:{}", path.display()),
                installation_type,
                eligible: true,
                blocker: None,
                executable: OpenMsxExecutable {
                    path,
                    installation_type,
                },
            }
        })
        .collect();
    OpenMsxProfileDiscovery {
        profiles,
        complete: true,
    }
}

pub fn assess_openmsx_readiness(profile: &OpenMsxProfile) -> OpenMsxReadinessEvidence {
    let first_blocker = (!profile.eligible).then(|| {
        profile
            .blocker
            .clone()
            .unwrap_or_else(|| "openMSX profile is not eligible".into())
    });
    OpenMsxReadinessEvidence {
        profile_id: profile.profile_id.clone(),
        executable: profile.eligible.then(|| profile.executable.clone()),
        version: None,
        supported_systems: vec!["MSX".into(), "MSX2".into()],
        machine_bindings: vec![
            ("MSX".into(), "C-BIOS_MSX1".into()),
            ("MSX2".into(), "C-BIOS_MSX2".into()),
        ],
        config_inspected: false,
        ready: first_blocker.is_none(),
        first_blocker,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[cfg(unix)]
    #[test]
    fn discovers_path_and_explicit_openmsx_without_config_access() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let executable = dir.path().join("openmsx");
        fs::write(&executable, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths([dir.path()]).unwrap();
        let discovery = discover_openmsx_profiles(&OpenMsxProfileDiscoveryRoots {
            explicit_executables: vec![executable.clone()],
            path_env: Some(path),
        });
        assert_eq!(discovery.profiles.len(), 1);
        assert!(discovery.profiles[0].eligible);
        assert_eq!(discovery.profiles[0].executable.path, executable);
        assert_eq!(
            discovery.profiles[0].installation_type,
            OpenMsxInstallationType::Explicit
        );
    }

    #[test]
    fn the_flatpak_launcher_is_typed_flatpak_not_hand_set() {
        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join(FLATPAK_APP_ID);
        fs::write(&launcher, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let found = discover_openmsx_profiles(&OpenMsxProfileDiscoveryRoots {
            explicit_executables: vec![launcher.clone()],
            path_env: None,
        });
        assert_eq!(found.profiles.len(), 1);
        assert_eq!(
            found.profiles[0].installation_type,
            OpenMsxInstallationType::Flatpak
        );
        assert!(is_flatpak_launcher(&launcher));
        assert!(!is_flatpak_launcher(&dir.path().join("openmsx")));
    }

    #[test]
    fn missing_executable_is_not_discovered() {
        let discovery = discover_openmsx_profiles(&OpenMsxProfileDiscoveryRoots {
            explicit_executables: vec![PathBuf::from("/missing/openmsx")],
            path_env: None,
        });
        assert!(discovery.profiles.is_empty());
    }

    #[test]
    fn readiness_exposes_both_explicit_cbios_machine_bindings_without_config_claims() {
        let profile = OpenMsxProfile {
            profile_id: "openmsx:/usr/bin/openmsx".into(),
            installation_type: OpenMsxInstallationType::Native,
            eligible: true,
            blocker: None,
            executable: OpenMsxExecutable {
                path: "/usr/bin/openmsx".into(),
                installation_type: OpenMsxInstallationType::Native,
            },
        };
        let evidence = assess_openmsx_readiness(&profile);
        assert!(evidence.ready);
        assert_eq!(evidence.version, None);
        assert!(!evidence.config_inspected);
        assert_eq!(
            evidence.machine_bindings[0],
            ("MSX".into(), "C-BIOS_MSX1".into())
        );
        assert_eq!(
            evidence.machine_bindings[1],
            ("MSX2".into(), "C-BIOS_MSX2".into())
        );
    }

    #[test]
    fn readiness_reports_ineligible_profile_without_inventing_config_requirement() {
        let evidence = assess_openmsx_readiness(&OpenMsxProfile {
            profile_id: "openmsx:missing".into(),
            installation_type: OpenMsxInstallationType::Explicit,
            eligible: false,
            blocker: Some("openMSX executable is unavailable".into()),
            executable: OpenMsxExecutable {
                path: "/missing/openmsx".into(),
                installation_type: OpenMsxInstallationType::Explicit,
            },
        });
        assert!(!evidence.ready);
        assert_eq!(
            evidence.first_blocker.as_deref(),
            Some("openMSX executable is unavailable")
        );
        assert!(!evidence.config_inspected);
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
            let program = folder.join("openmsx");
            fs::write(&program, b"x").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            }
            programs.push(program);
        }
        let mut roots = OpenMsxProfileDiscoveryRoots::from_environment();
        roots.path_env = None;
        roots.explicit_executables = programs.clone();
        let offered = |roots: &OpenMsxProfileDiscoveryRoots| -> Vec<String> {
            discover_openmsx_profiles(roots)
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
            "openMSX",
            Some(crate::emulator_install_choice::Choice::Path {
                path: programs[1].clone(),
            }),
        );
        let chosen = offered(&roots);
        crate::emulator_install_choice::set_in_memory_for_test(
            "openMSX",
            Some(crate::emulator_install_choice::Choice::Path {
                path: directory.path().join("gone"),
            }),
        );
        let fallback = offered(&roots);
        crate::emulator_install_choice::set_in_memory_for_test("openMSX", None);
        assert_eq!(chosen.len(), 1);
        assert!(mentions(&chosen, &programs[1]));
        // A chosen installation that has gone never lets another copy start.
        assert!(
            programs.iter().all(|program| !mentions(&fallback, program)),
            "{fallback:?}"
        );
    }
}
