//! Exactly which emulator build, and which RetroArch core, a session ran.
//!
//! Taken from what the process log already holds about a launch (the program
//! and its arguments) and from the files themselves. Nothing is started and
//! nothing is changed. A launcher in front of the emulator gives no build
//! rather than a guess. A wrapper script is kept as itself: a change of the
//! script is seen, but not a change of the program it hands over to.
//!
//! A build is a Flatpak's deployed commit or a fingerprint of the program
//! file, so a copy or a new file date is no change and an update is one. What
//! version a file's name states is shown, but decides nothing: names stay
//! when the file behind them is replaced.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::launch::process_log::StartedProcess;
use crate::launch::version_probe::{hash_regular_file, hex};

use super::session::SessionLaunch;

const MAX_METAINFO_BYTES: u64 = 4 * 1024 * 1024;
/// Up to this size a file is read whole.
const WHOLE_BYTES: u64 = 8 * 1024 * 1024;
/// Of a larger one: its start (an ELF's build id; in an AppImage where the
/// packed files begin, with the time they were packed), its end (the table of
/// all packed files) and pieces evenly spread between the two.
const START_BYTES: u64 = 2 * 1024 * 1024;
const END_BYTES: u64 = 1024 * 1024;
const PIECE_BYTES: u64 = 64 * 1024;
const PIECES: u64 = 16;

/// Programs that start another one: their own build says nothing about it.
const LAUNCHERS: [&str; 20] = [
    "env",
    "gamemoderun",
    "mangohud",
    "nice",
    "ionice",
    "taskset",
    "systemd-run",
    "setarch",
    "setsid",
    "stdbuf",
    "timeout",
    "unshare",
    "gamescope",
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
    /// A script that starts the emulator. It is never run or followed to
    /// find out which one, so only the script itself is known.
    Script {
        path: PathBuf,
    },
    /// `app` is the application's folder in the Flatpak installation.
    Flatpak {
        app: PathBuf,
    },
}

impl Program {
    /// Only the script is known, not the emulator behind it.
    pub fn is_script(&self) -> bool {
        matches!(self, Self::Script { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CoreBuild {
    pub path: PathBuf,
    pub build: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RanWith {
    pub program: Program,
    /// The Flatpak's commit, or the fingerprint of the program file or script.
    pub build: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// RetroArch's core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core: Option<CoreBuild>,
}

/// What is there now, compared with what was played with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Standing {
    /// The same emulator and the same core.
    Same,
    /// A change was seen.
    Changed,
    /// Neither can be told.
    Unknown,
}

impl RanWith {
    /// How the emulator and core that are there now compare with these.
    /// `Unknown` also for what cannot be looked at now (a drive that is not
    /// connected, for example).
    pub fn standing(&self) -> Standing {
        match build_of(&self.program) {
            None => return Standing::Unknown,
            Some(now) if now != self.build => return Standing::Changed,
            Some(_) => {}
        }
        match self
            .core
            .as_ref()
            .map(|core| (fingerprint_of(&core.path), core))
        {
            Some((None, _)) => return Standing::Unknown,
            Some((Some(now), core)) if now != core.build => return Standing::Changed,
            _ => {}
        }
        // The script is as it was; the program behind it may not be.
        if self.program.is_script() {
            return Standing::Unknown;
        }
        Standing::Same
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
    let is_flatpak = process
        .executable
        .file_name()
        .is_some_and(|n| n == "flatpak");
    let program = if is_flatpak {
        flatpak_app(process, flatpak_id)
    } else {
        program_file(process)
    };
    let Some(program) = program else {
        return;
    };
    let Some(build) = build_of(&program) else {
        return;
    };
    let version = version_of(&program);
    // Asked after the read, so that a change during it is seen too.
    if !unchanged_since(started_unix, &places_of(&program)) {
        return;
    }
    launch.emulator_version = version.clone();
    let core = core
        .filter(|path| path.is_absolute())
        .and_then(|path| Some((fingerprint_of(&path)?, path)))
        .filter(|(_, path)| unchanged_since(started_unix, std::slice::from_ref(path)))
        .map(|(build, path)| CoreBuild { path, build });
    // RetroArch without a known core is only half of what was played with. A
    // script never vouches for the emulator, so there it takes nothing away.
    if is_retroarch && core.is_none() && !program.is_script() {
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
        Program::File { path } | Program::Script { path } => vec![path.clone()],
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
    let mut path = process.executable.as_path();
    // `setarch -R PROGRAM` is how EmuWiz itself starts beebjit.
    if path.file_name()? == "setarch"
        && let [switch, program, ..] = process.arguments.as_slice()
        && switch == "-R"
    {
        path = Path::new(program);
    }
    if LAUNCHERS.contains(&path.file_name()?.to_str()?) || !path.is_absolute() {
        return None;
    }
    if let Some(app) = flatpak_export(path) {
        return Some(Program::Flatpak { app });
    }
    // Through a link, so that a link set to another version is a change.
    let real = std::fs::canonicalize(path).ok()?;
    if LAUNCHERS.contains(&real.file_name()?.to_str()?) {
        return None;
    }
    let path = path.to_path_buf();
    Some(if is_script(&real)? {
        Program::Script { path }
    } else {
        Program::File { path }
    })
}

/// The application's folder, when `path` is the launcher that Flatpak itself
/// makes for it: `exports/bin/ID`, a link into the active `app/ID`.
fn flatpak_export(path: &Path) -> Option<PathBuf> {
    let installation = path.parent()?.parent()?.parent()?;
    let id = path.file_name()?;
    if path != installation.join("exports/bin").join(id) {
        return None;
    }
    let app = installation.join("app").join(id);
    let real = std::fs::canonicalize(path).ok()?;
    let active = std::fs::canonicalize(app.join("current/active")).ok()?;
    real.starts_with(active).then_some(app)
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

/// The build that is there now.
fn build_of(program: &Program) -> Option<String> {
    match program {
        Program::File { path } | Program::Script { path } => fingerprint_of(path),
        Program::Flatpak { app } => {
            let commit = std::fs::read_link(app.join("current/active")).ok()?;
            Some(commit.file_name()?.to_str()?.to_owned())
        }
    }
}

/// The version it states, for the person to read.
fn version_of(program: &Program) -> Option<String> {
    match program {
        Program::Script { .. } => None,
        Program::File { path } => {
            let real = std::fs::canonicalize(path).ok()?;
            [real.as_path(), path.as_path()]
                .iter()
                .find_map(|path| path.file_name()?.to_str().and_then(version_in_name))
        }
        Program::Flatpak { app } => flatpak_version(app),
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

/// A file as it was when it was read: size, last change as the system itself
/// keeps it (ctime: also set when the date is put back), place on the disk.
type Stamp = (u64, i64, i64, u64, u64);

/// What tells one build of a file from another. Read once for as long as the
/// file is unchanged, and never more than about 8 MiB of it: an emulator can
/// be hundreds of megabytes and has just been started. It recognises updates;
/// it is no proof that two files are the same to the last byte.
fn fingerprint_of(path: &Path) -> Option<String> {
    static KNOWN: Mutex<Option<HashMap<PathBuf, (Stamp, String)>>> = Mutex::new(None);
    let real = std::fs::canonicalize(path).ok()?;
    let metadata = std::fs::metadata(&real).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let stamp = (
        metadata.len(),
        metadata.ctime(),
        metadata.ctime_nsec(),
        metadata.ino(),
        metadata.dev(),
    );
    if let Ok(known) = KNOWN.lock()
        && let Some((then, fingerprint)) = known.as_ref().and_then(|known| known.get(&real))
        && *then == stamp
    {
        return Some(fingerprint.clone());
    }
    let read = if metadata.len() <= WHOLE_BYTES {
        hash_regular_file(&real)
    } else {
        hash_pieces(&real, metadata.len())
    };
    let fingerprint = hex(&read.ok()?);
    if let Ok(mut known) = KNOWN.lock() {
        known
            .get_or_insert_default()
            .insert(real, (stamp, fingerprint.clone()));
    }
    Some(fingerprint)
}

/// SHA-256 of a large file's size, start, spread pieces and end.
fn hash_pieces(path: &Path, size: u64) -> std::io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{FileExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let mut hash = Sha256::new();
    hash.update(size.to_le_bytes());
    let between = size - START_BYTES - END_BYTES - PIECE_BYTES;
    let pieces = (0..PIECES).map(|n| {
        let at = START_BYTES + between / (PIECES - 1) * n;
        (at, PIECE_BYTES)
    });
    let mut buffer = Vec::new();
    for (at, length) in std::iter::once((0, START_BYTES))
        .chain(pieces)
        .chain([(size - END_BYTES, END_BYTES)])
    {
        buffer.resize(length as usize, 0);
        file.read_exact_at(&mut buffer, at)?;
        hash.update(&buffer);
    }
    Ok(hash.finalize().into())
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
        assert_eq!(ran.standing(), Standing::Same);

        // The same bytes with a new date.
        std::fs::remove_file(&core).unwrap();
        std::fs::write(&core, "core one").unwrap();
        assert_eq!(ran.standing(), Standing::Same);
        std::fs::write(&core, "core two, newer").unwrap();
        assert_eq!(ran.standing(), Standing::Changed);
        std::fs::write(&core, "core one").unwrap();
        std::fs::write(&program, "\x7fELF two, newer").unwrap();
        assert_eq!(ran.standing(), Standing::Changed);
        // Not there to be looked at is not a change that was seen.
        std::fs::remove_file(&program).unwrap();
        assert_eq!(ran.standing(), Standing::Unknown);
    }

    /// Owner, 2026-12-31: another AppImage under the same name is a change,
    /// and a large one is not read whole to see that.
    #[test]
    fn a_replaced_appimage_is_a_change_whatever_version_its_name_states() {
        use std::os::unix::fs::FileExt;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("Emu-1.2-x86_64.AppImage");
        let size = 40 * 1024 * 1024;
        let make = || {
            std::fs::write(&program, "\x7fELF").unwrap();
            let file = std::fs::File::options().write(true).open(&program).unwrap();
            file.set_len(size).unwrap();
            file
        };
        make();
        let mut launch = SessionLaunch {
            emulator: "Emu".into(),
            profile: "native".into(),
            ..Default::default()
        };
        describe(&mut launch, &process(&program, &[]), None, Some(i64::MAX));
        assert_eq!(launch.emulator_version.as_deref(), Some("1.2"));
        let ran = launch.ran_with.unwrap();
        make();
        assert_eq!(ran.standing(), Standing::Same, "the same file put again");
        // Where a new build shows: its start, a piece between, its end.
        for at in [1024 * 1024, START_BYTES, size - 1] {
            make().write_all_at(b"x", at).unwrap();
            assert_eq!(ran.standing(), Standing::Changed, "{at}");
        }
        make().set_len(size + 1).unwrap();
        assert_eq!(ran.standing(), Standing::Changed);
        make();
        assert_eq!(ran.standing(), Standing::Same);
    }

    #[test]
    fn a_launcher_or_an_unknown_core_gives_no_build() {
        let dir = tempfile::tempdir().unwrap();
        let (mut known, program, _) = retroarch(dir.path());
        known.arguments = vec!["/g.sfc".into()];
        assert_eq!(described(&known).ran_with, None, "no core named");
        // A script without a core named is still kept, as the script.
        std::fs::write(&program, "#!/bin/sh\nexec other").unwrap();
        assert!(described(&known).ran_with.is_some());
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

    /// Owner, 2026-12-31: the script is kept by its own path and hash. While
    /// it is unchanged nothing is known about the program behind it.
    #[test]
    fn a_wrapper_script_is_kept_as_itself_and_never_vouches_for_the_emulator() {
        let dir = tempfile::tempdir().unwrap();
        let (process_, program, core) = retroarch(dir.path());
        // Names a Flatpak: that is not followed either.
        let script = "#!/bin/sh\nexec flatpak run org.libretro.RetroArch \"$@\"\n";
        std::fs::write(&program, script).unwrap();
        let mut launch = SessionLaunch {
            emulator: "RetroArch".into(),
            profile: "flatpak".into(),
            ..Default::default()
        };
        let known_id = Some("org.libretro.RetroArch");
        describe(&mut launch, &process_, known_id, Some(i64::MAX));
        assert_eq!(launch.emulator_version, None);
        let ran = launch.ran_with.unwrap();
        let path = program.clone();
        assert_eq!(ran.program, Program::Script { path });
        assert_eq!(ran.build, fingerprint_of(&program).unwrap());
        assert_eq!(ran.standing(), Standing::Unknown);
        std::fs::write(&core, "core two, newer").unwrap();
        assert_eq!(ran.standing(), Standing::Changed, "its core can be seen");
        std::fs::write(&core, "core one").unwrap();
        std::fs::write(&program, format!("{script}# edited\n")).unwrap();
        assert_eq!(ran.standing(), Standing::Changed);

        // What EmuWiz puts in front itself is looked past, and only that.
        let setarch = Path::new("/usr/bin/setarch");
        let started = process(setarch, &["-R", program.to_str().unwrap(), "-0", "/g"]);
        let path = program.clone();
        assert_eq!(program_file(&started), Some(Program::Script { path }));
        assert_eq!(program_file(&process(setarch, &["x86_64", "/g"])), None);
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
    fn a_flatpak_is_its_app_and_installed_commit_and_not_a_wrapper() {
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
        let build = build_of(&program).unwrap();
        let version = version_of(&program);
        assert_eq!((build.as_str(), version.as_deref()), ("aaa", Some("1.2")));
        // The small script Flatpak itself makes to start it is that Flatpak.
        let bin = app.join("x86_64/stable/aaa/export/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("org.example.Emu"), "#!/bin/sh\n").unwrap();
        let exports = installation.join("exports/bin");
        std::fs::create_dir_all(&exports).unwrap();
        let export = exports.join("org.example.Emu");
        std::os::unix::fs::symlink(
            "../../app/org.example.Emu/current/active/export/bin/org.example.Emu",
            &export,
        )
        .unwrap();
        assert_eq!(
            program_file(&process(&export, &[])).as_ref(),
            Some(&program)
        );
        let ran = RanWith {
            program,
            build,
            version,
            core: None,
        };
        assert_eq!(ran.standing(), Standing::Same);
        deploy("bbb", "1.2");
        assert_eq!(ran.standing(), Standing::Changed, "another commit");
        deploy("aaa", "1.2");
        assert_eq!(ran.standing(), Standing::Same);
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
