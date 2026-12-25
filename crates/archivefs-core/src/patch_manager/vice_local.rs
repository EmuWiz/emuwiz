//! Bounded, read-only VICE C64 executable discovery.
//!
//! VICE's current manual names `x64` as the fast C64 emulator and `x64sc` as
//! the accurate C64 emulator. Both are exposed as separate exact profiles:
//! discovery never silently exchanges one for the other. VICE obtains its C64
//! kernal/basic/chargen and drive ROMs through its normal installed system-file
//! search path, so this adapter neither copies nor models external firmware.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const VICE_MAX_EXPLICIT_EXECUTABLES: usize = 16;
const NATIVE_EXECUTABLES: &[&str] = &["x64sc", "x64"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ViceInstallationType {
    Native,
    Explicit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ViceC64ExecutableKind {
    X64sc,
    X64,
}

impl ViceC64ExecutableKind {
    fn from_path(path: &Path) -> Option<Self> {
        match path.file_name()?.to_str()? {
            "x64sc" => Some(Self::X64sc),
            "x64" => Some(Self::X64),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViceExecutable {
    pub path: PathBuf,
    pub installation_type: ViceInstallationType,
    pub kind: ViceC64ExecutableKind,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViceProfile {
    pub profile_id: String,
    pub installation_type: ViceInstallationType,
    pub eligible: bool,
    pub blocker: Option<String>,
    pub executable: Option<ViceExecutable>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViceProfileDiscovery {
    pub profiles: Vec<ViceProfile>,
    pub complete: bool,
}

/// Adapter-local readiness evidence assembled from the same profile and
/// binding resolver used by VICE launch preflight. This is not a Doctor model
/// and deliberately contains no BIOS requirement: VICE's installed runtime
/// owns its system files, which this adapter does not inspect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViceReadinessEvidence {
    pub profile_id: String,
    pub executable: Option<ViceExecutable>,
    pub supported_system: String,
    pub ready: bool,
    pub first_blocker: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ViceProfileDiscoveryRoots {
    pub explicit_executables: Vec<PathBuf>,
    pub path_env: Option<std::ffi::OsString>,
    pub known_version_outputs: BTreeMap<PathBuf, String>,
}

impl ViceProfileDiscoveryRoots {
    pub fn from_environment() -> Self {
        Self {
            explicit_executables: crate::emulator_install_choice::chosen_programs("VICE"),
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

pub fn parse_vice_version(output: &str) -> Option<String> {
    let start = output.to_ascii_lowercase().find("vice")? + 4;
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
    installation_type: ViceInstallationType,
    versions: &BTreeMap<PathBuf, String>,
) -> ViceProfile {
    // The name the player runs decides the kind (x64sc or x64); a launcher
    // link is followed once to the real program, which is what is bound.
    let kind = ViceC64ExecutableKind::from_path(&path);
    let target = crate::path_alias::launcher_target(&path);
    let safe = kind.is_some() && target.as_deref().is_ok_and(executable);
    let link_problem = target.as_ref().err().cloned();
    let executable = safe.then(|| ViceExecutable {
        version: versions.get(&path).and_then(|v| parse_vice_version(v)),
        kind: kind.unwrap(),
        path: target.clone().unwrap(),
        installation_type,
    });
    ViceProfile {
        profile_id: format!(
            "vice:{}:{}",
            match installation_type {
                ViceInstallationType::Native => "native",
                ViceInstallationType::Explicit => "explicit",
            },
            path.display()
        ),
        installation_type,
        eligible: executable.is_some(),
        executable,
        blocker: (!safe).then(|| {
            link_problem.unwrap_or_else(|| {
                "VICE requires an exact regular executable named x64sc or x64 with an execute bit"
                    .into()
            })
        }),
    }
}

pub fn discover_vice_profiles(roots: &ViceProfileDiscoveryRoots) -> ViceProfileDiscovery {
    let mut paths: Vec<(PathBuf, ViceInstallationType)> = Vec::new();
    if let Some(path_env) = &roots.path_env {
        for directory in env::split_paths(path_env) {
            for name in NATIVE_EXECUTABLES {
                paths.push((directory.join(name), ViceInstallationType::Native));
            }
        }
    }
    // The chosen program keeps the type its location gives it (see
    // `emulator_install_choice::set_by_hand`).
    let listed = crate::emulator_install_choice::listed_programs(
        "VICE",
        &roots.explicit_executables[..roots
            .explicit_executables
            .len()
            .min(VICE_MAX_EXPLICIT_EXECUTABLES)],
        &paths,
        ViceInstallationType::Explicit,
        ViceInstallationType::Native,
    );
    paths.extend(listed);
    paths.sort();
    // One profile per program. A program both set by hand and found on PATH
    // keeps its Native profile (sorted first): two eligible profiles for one
    // program made Play refuse to pick one.
    paths.dedup_by(|later, kept| later.0 == kept.0);
    let paths =
        crate::emulator_install_choice::prefer_chosen("VICE", paths, |entry| entry.0.as_path());
    ViceProfileDiscovery {
        profiles: paths
            .into_iter()
            .filter(|(p, _)| p.exists())
            .map(|(p, kind)| profile(p, kind, &roots.known_version_outputs))
            .collect(),
        complete: true,
    }
}

pub fn assess_vice_readiness(profile: &ViceProfile) -> ViceReadinessEvidence {
    let binding_error = resolve_vice_native_launch_binding(profile)
        .err()
        .map(|error| error.detail);
    let first_blocker = profile.blocker.clone().or(binding_error);
    ViceReadinessEvidence {
        profile_id: profile.profile_id.clone(),
        executable: profile.executable.clone(),
        supported_system: "Commodore 64".into(),
        ready: first_blocker.is_none(),
        first_blocker,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViceLaunchBlockerKind {
    ProfileIneligible,
    ExecutableMissing,
    ExecutableUnsafe,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViceLaunchBlocker {
    pub kind: ViceLaunchBlockerKind,
    pub detail: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViceNativeLaunchBinding {
    pub executable: PathBuf,
    pub kind: ViceC64ExecutableKind,
}

pub fn resolve_vice_native_launch_binding(
    profile: &ViceProfile,
) -> Result<ViceNativeLaunchBinding, ViceLaunchBlocker> {
    if !profile.eligible {
        return Err(ViceLaunchBlocker {
            kind: ViceLaunchBlockerKind::ProfileIneligible,
            detail: profile
                .blocker
                .clone()
                .unwrap_or_else(|| "VICE profile is ineligible".into()),
        });
    }
    // The bound path is the real program: check again, right before it is
    // used, that it is still safe (owner and who can change it), not only
    // that it can be run.
    let Some(executable) = profile
        .executable
        .as_ref()
        .filter(|x| executable(&x.path) && crate::path_alias::launcher_target(&x.path).is_ok())
    else {
        return Err(ViceLaunchBlocker {
            kind: ViceLaunchBlockerKind::ExecutableMissing,
            detail: "the exact discovered VICE executable is no longer safe".into(),
        });
    };
    Ok(ViceNativeLaunchBinding {
        executable: executable.path.clone(),
        kind: executable.kind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[cfg(unix)]
    fn mark_exec(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut p = fs::metadata(path).unwrap().permissions();
        p.set_mode(0o755);
        fs::set_permissions(path, p).unwrap();
    }
    #[test]
    fn discovers_each_supported_c64_binary_without_substitution() {
        let d = tempdir().unwrap();
        let x64sc = d.path().join("x64sc");
        let x64 = d.path().join("x64");
        fs::write(&x64sc, b"x").unwrap();
        fs::write(&x64, b"x").unwrap();
        #[cfg(unix)]
        {
            mark_exec(&x64sc);
            mark_exec(&x64);
        }
        let found = discover_vice_profiles(&ViceProfileDiscoveryRoots {
            path_env: Some(d.path().as_os_str().to_owned()),
            ..Default::default()
        });
        assert_eq!(found.profiles.iter().filter(|p| p.eligible).count(), 2);
        assert_ne!(found.profiles[0].profile_id, found.profiles[1].profile_id);
    }
    #[test]
    fn explicit_safe_binary_is_accepted_and_non_executable_is_refused() {
        let d = tempdir().unwrap();
        let exe = d.path().join("x64sc");
        fs::write(&exe, b"x").unwrap();
        let roots = ViceProfileDiscoveryRoots {
            explicit_executables: vec![exe.clone()],
            ..Default::default()
        };
        assert!(!discover_vice_profiles(&roots).profiles[0].eligible);
        #[cfg(unix)]
        mark_exec(&exe);
        assert!(discover_vice_profiles(&roots).profiles[0].eligible);
    }
    /// The owner's machine: `~/.local/bin/x64sc` is a link to a program with
    /// another name. The link is followed once and the real program is bound;
    /// a broken link or one to a program others can change stays refused.
    #[cfg(unix)]
    #[test]
    fn a_launcher_link_is_followed_to_the_real_program_and_unsafe_links_are_refused() {
        let d = tempdir().unwrap();
        let real = d.path().join("x64sc-real");
        fs::write(&real, b"x").unwrap();
        mark_exec(&real);
        let bin = d.path().join("bin");
        fs::create_dir(&bin).unwrap();
        std::os::unix::fs::symlink(&real, bin.join("x64sc")).unwrap();
        let roots = ViceProfileDiscoveryRoots {
            path_env: Some(bin.as_os_str().to_owned()),
            ..Default::default()
        };
        let found = discover_vice_profiles(&roots);
        assert_eq!(found.profiles.len(), 1);
        assert!(
            found.profiles[0].eligible,
            "{:?}",
            found.profiles[0].blocker
        );
        let binding = resolve_vice_native_launch_binding(&found.profiles[0]).unwrap();
        assert_eq!(binding.executable, fs::canonicalize(&real).unwrap());

        // A program other users can change is refused, in words.
        {
            use std::os::unix::fs::PermissionsExt;
            let mut p = fs::metadata(&real).unwrap().permissions();
            p.set_mode(0o757);
            fs::set_permissions(&real, p).unwrap();
        }
        let open = discover_vice_profiles(&roots);
        assert!(!open.profiles[0].eligible);
        assert!(
            open.profiles[0]
                .blocker
                .as_deref()
                .unwrap()
                .contains("other users")
        );
        // A link that leads nowhere is refused.
        fs::remove_file(&real).unwrap();
        let gone = discover_vice_profiles(&roots);
        assert!(gone.profiles.is_empty() || !gone.profiles[0].eligible);
    }
    #[test]
    fn unknown_explicit_name_is_never_accepted() {
        let d = tempdir().unwrap();
        let exe = d.path().join("vice");
        fs::write(&exe, b"x").unwrap();
        #[cfg(unix)]
        mark_exec(&exe);
        assert!(
            !discover_vice_profiles(&ViceProfileDiscoveryRoots {
                explicit_executables: vec![exe],
                ..Default::default()
            })
            .profiles[0]
                .eligible
        );
    }

    #[test]
    fn readiness_reuses_profile_binding_and_has_no_bios_blocker() {
        let d = tempdir().unwrap();
        let x64sc = d.path().join("x64sc");
        fs::write(&x64sc, b"x").unwrap();
        #[cfg(unix)]
        mark_exec(&x64sc);
        let profile = discover_vice_profiles(&ViceProfileDiscoveryRoots {
            explicit_executables: vec![x64sc],
            known_version_outputs: [(d.path().join("x64sc"), "VICE 3.8".into())]
                .into_iter()
                .collect(),
            ..Default::default()
        })
        .profiles
        .into_iter()
        .next()
        .unwrap();
        let evidence = assess_vice_readiness(&profile);
        assert!(evidence.ready);
        assert_eq!(evidence.supported_system, "Commodore 64");
        assert_eq!(evidence.executable.unwrap().version.as_deref(), Some("3.8"));
        assert!(evidence.first_blocker.is_none());
    }

    #[test]
    fn readiness_reports_missing_profile_binding_first() {
        let evidence = assess_vice_readiness(&ViceProfile {
            profile_id: "vice:explicit:/missing/x64".into(),
            installation_type: ViceInstallationType::Explicit,
            eligible: false,
            blocker: Some("VICE executable is missing".into()),
            executable: None,
        });
        assert!(!evidence.ready);
        assert_eq!(
            evidence.first_blocker.as_deref(),
            Some("VICE executable is missing")
        );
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
            let program = folder.join("x64sc");
            fs::write(&program, b"x").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            }
            programs.push(program);
        }
        let mut roots = ViceProfileDiscoveryRoots::from_environment();
        roots.path_env = None;
        roots.explicit_executables = programs.clone();
        let offered = |roots: &ViceProfileDiscoveryRoots| -> Vec<String> {
            discover_vice_profiles(roots)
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
            "VICE",
            Some(crate::emulator_install_choice::Choice::Path {
                path: programs[1].clone(),
            }),
        );
        let chosen = offered(&roots);
        crate::emulator_install_choice::set_in_memory_for_test(
            "VICE",
            Some(crate::emulator_install_choice::Choice::Path {
                path: directory.path().join("gone"),
            }),
        );
        let fallback = offered(&roots);
        crate::emulator_install_choice::set_in_memory_for_test("VICE", None);
        assert_eq!(chosen.len(), 1);
        assert!(mentions(&chosen, &programs[1]));
        // A chosen installation that has gone never lets another copy start.
        assert!(
            programs.iter().all(|program| !mentions(&fallback, program)),
            "{fallback:?}"
        );
    }
}
