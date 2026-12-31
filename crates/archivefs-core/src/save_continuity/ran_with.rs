//! Exactly which emulator build, and which RetroArch core, a session ran.
//!
//! Taken from what the process log already holds about a launch (the program
//! and its arguments) and from the files themselves. Nothing is started and
//! nothing is changed. A program that cannot be told for certain (a script, a
//! launcher in front of the emulator) gives no build rather than a guess.
//!
//! A build is a Flatpak's deployed commit or the SHA-256 of the program file,
//! so a copy or a new file date is no change and an update is one.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::launch::process_log::StartedProcess;
use crate::launch::version_probe::{hash_regular_file, hex};

use super::session::SessionLaunch;

/// Larger programs are not read for this.
const MAX_PROGRAM_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_METAINFO_BYTES: u64 = 4 * 1024 * 1024;

/// Programs that start another one: their own build says nothing about it.
const LAUNCHERS: [&str; 14] = [
    "env",
    "gamemoderun",
    "mangohud",
    "nice",
    "ionice",
    "taskset",
    "systemd-run",
    "bwrap",
    "firejail",
    "sh",
    "bash",
    "dash",
    "python3",
    "wine",
];

/// Where the program is, so that it can be looked at again later.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Program {
    File {
        path: PathBuf,
    },
    /// `app` is the application's folder in the Flatpak installation.
    Flatpak {
        app: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CoreBuild {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RanWith {
    pub program: Program,
    /// The Flatpak's commit, or the SHA-256 of the program file.
    pub build: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// RetroArch's core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core: Option<CoreBuild>,
}

impl RanWith {
    /// Whether the same emulator version and the same core are there now. A
    /// rebuild that says it is the same version is no change. `None`: that
    /// cannot be told now (a drive that is not connected, for example).
    pub fn is_still_installed(&self) -> Option<bool> {
        let (build, version) = look_at(&self.program)?;
        let same_program = build == self.build || version.is_some() && version == self.version;
        if !same_program {
            return Some(false);
        }
        match &self.core {
            Some(core) => Some(hash_of(&core.path)? == core.sha256),
            None => Some(true),
        }
    }
}

/// The core RetroArch was told to use, from its arguments.
fn core_in<'a>(arguments: impl IntoIterator<Item = &'a str>) -> Option<PathBuf> {
    let mut arguments = arguments.into_iter();
    arguments.find(|argument| *argument == "-L" || *argument == "--libretro")?;
    arguments
        .next()
        .filter(|core| !core.is_empty())
        .map(PathBuf::from)
}

/// The process log keeps only the first arguments, and a Flatpak's grants can
/// push the core out of them. The running process still has all of its own.
fn core_of(process: &StartedProcess) -> Option<PathBuf> {
    core_in(process.arguments.iter().map(String::as_str)).or_else(|| {
        let bytes = std::fs::read(format!("/proc/{}/cmdline", process.pid)).ok()?;
        let text = String::from_utf8(bytes).ok()?;
        core_in(text.split('\0'))
    })
}

/// "snes9x" for `.../snes9x_libretro.so`.
fn core_name(path: &Path) -> Option<String> {
    let name = path.file_stem()?.to_str()?;
    Some(name.strip_suffix("_libretro").unwrap_or(name).to_owned())
}

/// Adds the core, the version and the exact build to `launch`, as far as they
/// can be told. Reads the program and core files: for a worker only.
///
/// The files are read after the start at `started_unix`. One that changed at
/// or after it may not be the one that runs, and then nothing is said about
/// the build: a wrong one on record is worse than none.
pub fn describe(
    launch: &mut SessionLaunch,
    process: &StartedProcess,
    flatpak_id: Option<&str>,
    started_unix: Option<i64>,
) {
    let is_retroarch = launch.emulator == "RetroArch";
    let core = is_retroarch.then(|| core_of(process)).flatten();
    launch.core = core.as_deref().and_then(core_name);
    let program = if launch.profile == "flatpak" {
        flatpak_app(process, flatpak_id)
    } else {
        program_file(process)
    };
    let Some(program) = program else {
        return;
    };
    let Some((build, version)) = look_at(&program) else {
        return;
    };
    // Asked after the read, so that a change during it is seen too.
    if !unchanged_since(started_unix, &places_of(&program)) {
        return;
    }
    launch.emulator_version = version.clone();
    let core = core
        .filter(|path| path.is_absolute())
        .and_then(|path| Some((hash_of(&path)?, path)))
        .filter(|(_, path)| unchanged_since(started_unix, std::slice::from_ref(path)))
        .map(|(sha256, path)| CoreBuild { path, sha256 });
    // RetroArch without a known core is only half of what was played with.
    if is_retroarch && core.is_none() {
        return;
    }
    launch.ran_with = Some(RanWith {
        program,
        build,
        version,
        core,
    });
}

/// What an update of the program puts something new in the place of.
fn places_of(program: &Program) -> Vec<PathBuf> {
    match program {
        Program::File { path } => vec![path.clone()],
        Program::Flatpak { app } => vec![app.join("current"), app.join("current/active")],
    }
}

/// Every one of `places`, and the file a link leads to, was last changed
/// before the start. By the time the system itself keeps (ctime): a file put
/// in place with an old date still counts as changed.
fn unchanged_since(started_unix: Option<i64>, places: &[PathBuf]) -> bool {
    let Some(started) = started_unix else {
        return false;
    };
    places.iter().all(|place| {
        [std::fs::symlink_metadata(place), std::fs::metadata(place)]
            .into_iter()
            .all(|metadata| metadata.is_ok_and(|metadata| metadata.ctime() < started))
    })
}

fn program_file(process: &StartedProcess) -> Option<Program> {
    let name = process.executable.file_name()?.to_str()?;
    if LAUNCHERS.contains(&name) || !process.executable.is_absolute() {
        return None;
    }
    // Through a link, so that a link set to another version is a change.
    let real = std::fs::canonicalize(&process.executable).ok()?;
    if LAUNCHERS.contains(&real.file_name()?.to_str()?) || is_script(&real)? {
        return None;
    }
    Some(Program::File {
        path: process.executable.clone(),
    })
}

fn is_script(path: &Path) -> Option<bool> {
    use std::io::Read;
    let mut start = [0u8; 2];
    let read = std::fs::File::open(path).ok()?.read(&mut start).ok()?;
    Some(&start[..read] == b"#!")
}

fn flatpak_app(process: &StartedProcess, known_id: Option<&str>) -> Option<Program> {
    let mut installations = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        installations.push(PathBuf::from(home).join(".local/share/flatpak"));
    }
    installations.push(PathBuf::from("/var/lib/flatpak"));
    let arguments: Vec<&str> = process.arguments.iter().map(String::as_str).collect();
    flatpak_app_in(&installations, &arguments, known_id)
}

/// `installations`: the user's first, as `flatpak run` looks.
fn flatpak_app_in(
    installations: &[PathBuf],
    arguments: &[&str],
    known_id: Option<&str>,
) -> Option<Program> {
    let named = arguments
        .iter()
        .position(|argument| *argument == "run")
        .and_then(|run| arguments[run + 1..].iter().find(|a| !a.starts_with('-')))
        .copied();
    let id = named.or(known_id)?;
    // An option that picks another branch, commit or installation: which
    // files run is then not the plain answer.
    let picks = ["--branch", "--commit", "--app-path", "--system", "--user"];
    let before_id = arguments.iter().take_while(|argument| **argument != id);
    if before_id
        .filter(|argument| argument.starts_with("--"))
        .any(|argument| picks.iter().any(|pick| argument.starts_with(pick)))
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return None;
    }
    installations
        .iter()
        .map(|installation| installation.join("app").join(id))
        .find(|app| std::fs::symlink_metadata(app.join("current")).is_ok())
        .map(|app| Program::Flatpak { app })
}

/// The build that is there now, and its version when it states one.
fn look_at(program: &Program) -> Option<(String, Option<String>)> {
    match program {
        Program::File { path } => {
            let real = std::fs::canonicalize(path).ok()?;
            let version = [real.as_path(), path.as_path()]
                .iter()
                .find_map(|path| path.file_name()?.to_str().and_then(version_in_name));
            Some((hash_of(path)?, version))
        }
        Program::Flatpak { app } => {
            let commit = std::fs::read_link(app.join("current/active")).ok()?;
            let commit = commit.file_name()?.to_str()?.to_owned();
            Some((commit, flatpak_version(app)))
        }
    }
}

fn version_in_name(name: &str) -> Option<String> {
    crate::emulator_inventory::version_from_file_name(name)
}

/// The newest release in the application's own description of itself.
fn flatpak_version(app: &Path) -> Option<String> {
    use std::io::Read;
    let id = app.file_name()?.to_str()?;
    let share = app.join("current/active/files/share");
    let text = [
        format!("metainfo/{id}.metainfo.xml"),
        format!("metainfo/{id}.appdata.xml"),
        format!("appdata/{id}.appdata.xml"),
    ]
    .iter()
    .find_map(|file| {
        let mut text = String::new();
        std::fs::File::open(share.join(file))
            .ok()?
            .take(MAX_METAINFO_BYTES)
            .read_to_string(&mut text)
            .ok()?;
        Some(text)
    })?;
    let release = text.split_once("<release ")?.1.split_once('>')?.0;
    let after = release.split_once("version=")?.1;
    let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let version = after[1..].split_once(quote)?.0.trim();
    (!version.is_empty() && version.len() <= 64).then(|| version.to_owned())
}

/// A file as it was when it was read: size, time and place on the disk.
type Stamp = (u64, i64, i64, u64, u64);

/// The SHA-256 of a file. Read once for as long as it is unchanged.
fn hash_of(path: &Path) -> Option<String> {
    static KNOWN: Mutex<Option<HashMap<PathBuf, (Stamp, String)>>> = Mutex::new(None);
    let real = std::fs::canonicalize(path).ok()?;
    let metadata = std::fs::metadata(&real).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_PROGRAM_BYTES {
        return None;
    }
    let stamp = (
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ino(),
        metadata.dev(),
    );
    if let Ok(known) = KNOWN.lock()
        && let Some((then, sha256)) = known.as_ref().and_then(|known| known.get(&real))
        && *then == stamp
    {
        return Some(sha256.clone());
    }
    let sha256 = hex(&hash_regular_file(&real).ok()?);
    if let Ok(mut known) = KNOWN.lock() {
        known
            .get_or_insert_default()
            .insert(real, (stamp, sha256.clone()));
    }
    Some(sha256)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(executable: &Path, arguments: &[&str]) -> StartedProcess {
        StartedProcess {
            sequence: 1,
            pid: u32::MAX,
            start_ticks: None,
            executable: executable.to_path_buf(),
            arguments: arguments.iter().map(|a| (*a).to_owned()).collect(),
            exit: None,
            gate_token: None,
        }
    }

    fn retroarch(folder: &Path) -> (StartedProcess, PathBuf, PathBuf) {
        let program = folder.join("retroarch");
        let core = folder.join("snes9x_libretro.so");
        std::fs::write(&program, "\x7fELF one").unwrap();
        std::fs::write(&core, "core one").unwrap();
        let arguments = ["--verbose", "-L", core.to_str().unwrap(), "/g.sfc"];
        (process(&program, &arguments), program, core)
    }

    fn described(process: &StartedProcess) -> SessionLaunch {
        let mut launch = SessionLaunch {
            emulator: "RetroArch".into(),
            profile: "native".into(),
            ..Default::default()
        };
        describe(&mut launch, process, None, Some(i64::MAX));
        launch
    }

    #[test]
    fn an_update_of_the_emulator_or_the_core_is_a_change_and_a_copy_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let (process, program, core) = retroarch(dir.path());
        let launch = described(&process);
        assert_eq!(launch.core.as_deref(), Some("snes9x"));
        let ran = launch.ran_with.unwrap();
        assert_eq!(ran.is_still_installed(), Some(true));

        // The same bytes with a new date.
        std::fs::remove_file(&core).unwrap();
        std::fs::write(&core, "core one").unwrap();
        assert_eq!(ran.is_still_installed(), Some(true));
        std::fs::write(&core, "core two, newer").unwrap();
        assert_eq!(ran.is_still_installed(), Some(false));
        std::fs::write(&core, "core one").unwrap();
        std::fs::write(&program, "\x7fELF two, newer").unwrap();
        assert_eq!(ran.is_still_installed(), Some(false));
        // Not there to be looked at is not a change that was seen.
        std::fs::remove_file(&program).unwrap();
        assert_eq!(ran.is_still_installed(), None);
    }

    #[test]
    fn a_script_a_launcher_or_an_unknown_core_gives_no_build() {
        let dir = tempfile::tempdir().unwrap();
        let (mut known, program, _) = retroarch(dir.path());
        known.arguments = vec!["/g.sfc".into()];
        assert_eq!(described(&known).ran_with, None, "no core named");
        let (known, ..) = retroarch(dir.path());
        std::fs::write(&program, "#!/bin/sh\nexec other").unwrap();
        assert_eq!(described(&known).ran_with, None);
        let env = dir.path().join("env");
        std::fs::write(&env, "\x7fELF").unwrap();
        let mut launch = SessionLaunch {
            emulator: "env".into(),
            profile: "native".into(),
            ..Default::default()
        };
        describe(
            &mut launch,
            &process(&env, &["emulator"]),
            None,
            Some(i64::MAX),
        );
        assert_eq!(launch.ran_with, None);
    }

    /// The files are read a moment after the start: an update landing in
    /// between must not go on record as what was played with.
    #[test]
    fn a_program_or_core_changed_since_the_start_gives_no_build() {
        let dir = tempfile::tempdir().unwrap();
        let (process, program, core) = retroarch(dir.path());
        let seen = |started: Option<i64>| {
            let mut launch = SessionLaunch {
                emulator: "RetroArch".into(),
                profile: "native".into(),
                ..Default::default()
            };
            describe(&mut launch, &process, None, started);
            launch
        };
        let changed = std::fs::metadata(&core).unwrap().ctime();
        assert!(seen(Some(changed + 1)).ran_with.is_some());
        let unsure = seen(Some(changed));
        assert_eq!(unsure.ran_with, None);
        assert_eq!(unsure.core.as_deref(), Some("snes9x"), "it was named");
        assert_eq!(seen(None).ran_with, None, "the start is not known");
        // An old date does not hide that the file was put there now.
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1);
        let file = std::fs::File::options().write(true).open(&program).unwrap();
        file.set_modified(old).unwrap();
        assert_eq!(seen(Some(changed)).ran_with, None);
        // A link set to another version is a change as well.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&program, &link).unwrap();
        let made = std::fs::symlink_metadata(&link).unwrap().ctime();
        assert!(unchanged_since(Some(made + 1), std::slice::from_ref(&link)));
        assert!(!unchanged_since(Some(made), &[link]));
    }

    #[test]
    fn a_flatpak_is_its_commit_and_the_same_version_rebuilt_is_no_change() {
        let dir = tempfile::tempdir().unwrap();
        let installation = dir.path().join("flatpak");
        let app = installation.join("app/org.example.Emu");
        let deploy = |commit: &str, version: &str| {
            let share = app.join(format!("x86_64/stable/{commit}/files/share/metainfo"));
            std::fs::create_dir_all(&share).unwrap();
            std::fs::write(
                share.join("org.example.Emu.metainfo.xml"),
                format!("<releases><release version=\"{version}\" date=\"2026\"/><release version=\"0.1\"/></releases>"),
            )
            .unwrap();
            let active = app.join("x86_64/stable/active");
            drop(std::fs::remove_file(&active));
            std::os::unix::fs::symlink(commit, active).unwrap();
        };
        deploy("aaa", "1.2");
        std::os::unix::fs::symlink("x86_64/stable", app.join("current")).unwrap();
        let find = |arguments: &[&str]| {
            flatpak_app_in(std::slice::from_ref(&installation), arguments, None)
        };
        let program = find(&["run", "--filesystem=/g:ro", "org.example.Emu", "/g"]).unwrap();
        let (build, version) = look_at(&program).unwrap();
        assert_eq!((build.as_str(), version.as_deref()), ("aaa", Some("1.2")));
        let ran = RanWith {
            program,
            build,
            version,
            core: None,
        };
        deploy("bbb", "1.2");
        assert_eq!(ran.is_still_installed(), Some(true));
        deploy("ccc", "1.3");
        assert_eq!(ran.is_still_installed(), Some(false));
        assert_eq!(find(&["run", "--branch=beta", "org.example.Emu"]), None);
        assert_eq!(find(&["run", "org.example.Other"]), None);
    }

    #[test]
    fn the_core_is_found_wherever_it_stands_in_the_arguments() {
        assert_eq!(core_in(["-f", "-L", "/c.so"]), Some("/c.so".into()));
        assert_eq!(core_in(["-f", "/game"]), None);
        assert_eq!(core_in(["-L"]), None);
        assert_eq!(core_name(Path::new("/x/mgba_libretro.so")).unwrap(), "mgba");
    }
}
