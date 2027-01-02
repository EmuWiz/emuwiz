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

/// VICE's programs for other Commodore machines. They are installed together
/// with the C64 ones; none of them plays a C64 game.
const OTHER_MACHINES: &[&str] = &[
    "x128", "xvic", "xpet", "xplus4", "xcbm2", "xcbm5x0", "xscpu64", "x64dtv",
];

/// The options a start script may add: where the computer's own ROMs are.
const ROM_OPTIONS: &[&str] = &["-kernal", "-basic", "-chargen"];

/// Whether the shell would run `script` as it is written: no second command,
/// no redirection and nothing worked out, `$@` apart.
fn is_one_plain_command(script: &str) -> bool {
    let mut quote = None;
    let mut between_words = true;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => {
                chars.next();
            }
            (_, '$') => {
                if chars.next_if_eq(&'@').is_none() {
                    return false;
                }
            }
            (_, '`') | (None, ';' | '&' | '|' | '<' | '>' | '(' | ')') => return false,
            (None, '\'' | '"') => quote = Some(c),
            (None, '#') if between_words => while chars.next_if(|c| *c != '\n').is_some() {},
            _ => {}
        }
        between_words = quote.is_none() && c.is_whitespace();
    }
    quote.is_none()
}

/// The x64sc a person's own start script runs, when the script does nothing
/// else than name the computer's ROMs: `exec /usr/bin/x64sc -kernal FILE
/// -basic FILE -chargen FILE "$@"`. Distribution packages of VICE come without
/// those ROMs, so such a script can be the only way this VICE starts. Any
/// other script gives `None`. The script is read, never run.
#[must_use]
pub fn start_script_target(path: &Path) -> Option<PathBuf> {
    use crate::launch::vice_drive_rom::{read_text, words};
    let script = read_text(path, 64 * 1024)?;
    let first = script.lines().next()?;
    if ![
        "#!/bin/sh",
        "#!/bin/bash",
        "#!/usr/bin/bash",
        "#!/usr/bin/env bash",
    ]
    .contains(&first.trim_end())
    {
        return None;
    }
    if !is_one_plain_command(&script) {
        return None;
    }
    let words = words(&script);
    let [exec, program, options @ .., rest] = words.as_slice() else {
        return None;
    };
    let only_roms = options.len() % 2 == 0
        && options
            .chunks(2)
            .all(|pair| ROM_OPTIONS.contains(&pair[0].as_str()) && pair[1].starts_with('/'));
    let program = PathBuf::from(program);
    (exec == "exec"
        && rest == "$@"
        && only_roms
        && program.is_absolute()
        && program.file_name().is_some_and(|name| name == "x64sc")
        && executable(&program))
    .then_some(program)
}

/// The folder of the VICE `path` belongs to: a link and a start script both
/// belong to the VICE they start.
fn install_folder(path: &Path) -> Option<PathBuf> {
    let real = crate::path_alias::launcher_target(path).ok()?;
    let program = start_script_target(&real).unwrap_or(real);
    fs::canonicalize(program)
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

/// Whether `chosen` is another machine's program (such as x128) of the same
/// VICE as `program`.
#[must_use]
pub fn other_machine_of_same_vice(chosen: &Path, program: &Path) -> bool {
    chosen
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| OTHER_MACHINES.contains(&name))
        && install_folder(chosen).is_some_and(|folder| Some(folder) == install_folder(program))
}

/// One profile per VICE: x64sc, x64 and the person's start script of one VICE
/// are one installation, not a choice to be asked about. The start script is
/// kept first (it supplies the ROMs), then x64sc, then x64.
#[must_use]
pub fn one_per_install(discovery: ViceProfileDiscovery) -> ViceProfileDiscovery {
    let rank = |profile: &ViceProfile| {
        profile.executable.as_ref().map_or(3, |program| {
            if start_script_target(&program.path).is_some() {
                0
            } else if program.kind == ViceC64ExecutableKind::X64sc {
                1
            } else {
                2
            }
        })
    };
    let mut kept: Vec<(Option<PathBuf>, ViceProfile)> = Vec::new();
    for profile in discovery.profiles {
        let folder = profile
            .executable
            .as_ref()
            .and_then(|program| install_folder(&program.path));
        match kept
            .iter_mut()
            .find(|(known, _)| folder.is_some() && *known == folder)
        {
            Some((_, best)) if rank(&profile) < rank(best) => *best = profile,
            Some(_) => {}
            None => kept.push((folder, profile)),
        }
    }
    ViceProfileDiscovery {
        profiles: kept.into_iter().map(|(_, profile)| profile).collect(),
        complete: discovery.complete,
    }
}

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
            // The link itself: VICE's programs are told apart by name, and its
            // finder follows links.
            explicit_executables: crate::emulator_install_choice::chosen_program("VICE")
                .into_iter()
                .collect(),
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
    let chosen = crate::emulator_install_choice::get_in_force("VICE")
        .and_then(|choice| choice.path().map(Path::to_path_buf));
    let found = |paths: Vec<(PathBuf, ViceInstallationType)>| ViceProfileDiscovery {
        profiles: paths
            .into_iter()
            .filter(|(p, _)| p.exists())
            .map(|(p, kind)| profile(p, kind, &roots.known_version_outputs))
            .collect(),
        complete: true,
    };
    // Another machine's program of a VICE was chosen (x128): the choice is
    // that VICE, and a C64 game is started with its own C64 program.
    if let Some(chosen) = chosen {
        let same: Vec<_> = paths
            .iter()
            .filter(|(path, _)| {
                ViceC64ExecutableKind::from_path(path).is_some()
                    && other_machine_of_same_vice(&chosen, path)
            })
            .cloned()
            .collect();
        if !same.is_empty() {
            return one_per_install(found(same));
        }
    }
    found(crate::emulator_install_choice::prefer_chosen(
        "VICE",
        paths,
        |entry| entry.0.as_path(),
    ))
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
    /// The owner's machine: a packaged VICE without C64 ROMs, a start script
    /// of their own (a link) that names them, and x128 as the saved choice.
    #[cfg(unix)]
    #[test]
    fn a_chosen_x128_means_that_vice_and_its_own_start_script_is_used() {
        use crate::emulator_install_choice::{Choice, set_in_memory_for_test, test_guard};
        let _guard = test_guard();
        let d = tempdir().unwrap();
        let (system, own) = (d.path().join("usr-bin"), d.path().join("own-bin"));
        fs::create_dir_all(&system).unwrap();
        fs::create_dir_all(&own).unwrap();
        for name in ["x64sc", "x64", "x128"] {
            fs::write(system.join(name), b"x").unwrap();
            mark_exec(&system.join(name));
        }
        let script = own.join("x64sc-own");
        let write = |extra: &str| {
            fs::write(
                &script,
                format!(
                    "#!/usr/bin/env bash\nexec {} \\\n  -kernal '/r/[BIOS]/kernal.bin' \\\n  -basic '/r/basic.bin' \\\n  -chargen '/r/chargen.bin' \\\n  {extra}\"$@\"\n",
                    system.join("x64sc").display()
                ),
            )
            .unwrap();
            mark_exec(&script);
        };
        write("");
        std::os::unix::fs::symlink(&script, own.join("x64sc")).unwrap();
        let roots = ViceProfileDiscoveryRoots {
            path_env: Some(env::join_paths([&own, &system]).unwrap()),
            ..Default::default()
        };
        let started = || -> Vec<PathBuf> {
            discover_vice_profiles(&roots)
                .profiles
                .iter()
                .filter_map(|p| resolve_vice_native_launch_binding(p).ok())
                .map(|binding| binding.executable)
                .collect()
        };
        let script_real = fs::canonicalize(&script).unwrap();
        assert_eq!(
            start_script_target(&script_real),
            Some(system.join("x64sc"))
        );

        set_in_memory_for_test(
            "VICE",
            Some(Choice::Path {
                path: system.join("x128"),
            }),
        );
        assert_eq!(started(), vec![script_real.clone()]);
        // A script that does more than name ROMs is not that VICE's own start:
        // the VICE that was chosen starts directly.
        write("-config /r/other ");
        assert_eq!(start_script_target(&script_real), None);
        assert_eq!(started(), vec![system.join("x64sc")]);
        write("");
        // A C64 program that was chosen is exactly what is used.
        set_in_memory_for_test(
            "VICE",
            Some(Choice::Path {
                path: system.join("x64"),
            }),
        );
        assert_eq!(started(), vec![system.join("x64")]);
        // x128 of a VICE with no C64 program here means no other VICE.
        let lone = d.path().join("lone");
        fs::create_dir(&lone).unwrap();
        fs::write(lone.join("x128"), b"x").unwrap();
        mark_exec(&lone.join("x128"));
        set_in_memory_for_test(
            "VICE",
            Some(Choice::Path {
                path: lone.join("x128"),
            }),
        );
        assert!(started().is_empty());
        // Nothing chosen: one VICE, its start script first.
        set_in_memory_for_test("VICE", None);
        let one = one_per_install(discover_vice_profiles(&roots)).profiles;
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].executable.as_ref().unwrap().path, script_real);
    }

    #[test]
    fn a_start_script_that_does_anything_else_is_not_one_plain_command() {
        for plain in [
            "#!/bin/sh\n# the C64's ROMs; kept in /r & used here\nexec /usr/bin/x64sc \\\n  -kernal /r/k \"$@\"\n",
            "#!/bin/sh\nexec /usr/bin/x64sc -kernal '/my roms; & (old)/k' \"$@\"\n",
            "#!/bin/sh\nexec /usr/bin/x64sc -kernal \"/my roms & more/k\" \"$@\"\n",
        ] {
            assert!(is_one_plain_command(plain), "{plain}");
        }
        for other in [
            "-kernal /x & other",
            "-kernal /x; other",
            "-kernal /x | other",
            "-kernal /x > /y",
            "-kernal /x < /y",
            "-kernal /x$(other)",
            "-kernal \"/x$(other)\"",
            "-kernal /x`other`",
            "-kernal /$HOME/k",
        ] {
            let script = format!("#!/bin/sh\nexec /usr/bin/x64sc {other} \"$@\"\n");
            assert!(!is_one_plain_command(&script), "{script}");
        }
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
