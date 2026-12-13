//! Museum "Explore": starts a verified discovery in a disposable RetroArch
//! session (see `archivefs_core::research_launch`). The work (finding the
//! tested core, hashing the game, building the session, starting RetroArch)
//! runs on a worker thread; the screen only shows its progress.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{Receiver, channel};

use archivefs_core::patch_manager::{KnownDiscovery, session_state_name};
use archivefs_core::research_launch::{Refusal, ResearchCheat, ResearchRequest, Runner, prepare};
use eframe::egui;
use sha2::{Digest as _, Sha256};

/// What the worker tells the screen.
pub(super) enum Update {
    /// The disposable session is running; these are the steps for the person.
    Running {
        instructions: Vec<String>,
        /// The process this session started (the person closes RetroArch
        /// themselves; the number lets a test stop exactly this one).
        #[allow(dead_code)] // read only by the hand-run demonstration test
        pid: u32,
    },
    /// It could not start, and what the person can do about it.
    Failed(String),
    /// RetroArch was closed and the disposable session folder was removed.
    Ended,
}

/// The state shown on the entry being explored.
#[derive(Default)]
pub(super) enum Explore {
    #[default]
    Idle,
    Preparing {
        entry: String,
        updates: Receiver<Update>,
    },
    Running {
        entry: String,
        instructions: Vec<String>,
        updates: Receiver<Update>,
    },
    Failed {
        entry: String,
        message: String,
    },
}

impl Explore {
    pub(super) fn entry(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Preparing { entry, .. }
            | Self::Running { entry, .. }
            | Self::Failed { entry, .. } => Some(entry),
        }
    }

    pub(super) fn busy(&self) -> bool {
        matches!(self, Self::Preparing { .. } | Self::Running { .. })
    }

    /// Takes in what the worker has said so far.
    pub(super) fn poll(&mut self, ctx: &egui::Context) {
        let (Self::Preparing { updates, .. } | Self::Running { updates, .. }) = &*self else {
            return;
        };
        let mut latest = None;
        while let Ok(update) = updates.try_recv() {
            latest = Some(update);
        }
        let entry = self.entry().map(str::to_string).unwrap_or_default();
        match latest {
            Some(Update::Running { instructions, .. }) => {
                let (Self::Preparing { updates, .. } | Self::Running { updates, .. }) =
                    std::mem::take(self)
                else {
                    return;
                };
                *self = Self::Running {
                    entry,
                    instructions,
                    updates,
                };
            }
            Some(Update::Failed(message)) => *self = Self::Failed { entry, message },
            Some(Update::Ended) => *self = Self::Idle,
            None => ctx.request_repaint_after(std::time::Duration::from_millis(250)),
        }
    }

    /// Starts exploring `entry` with the person's own game file.
    /// `list_folder` is where the loaded list lives: a saved starting point
    /// is looked for beside it.
    pub(super) fn start(
        &mut self,
        ctx: &egui::Context,
        entry: &KnownDiscovery,
        rom: PathBuf,
        list_folder: Option<PathBuf>,
    ) {
        if self.busy() {
            return;
        }
        let (sender, updates) = channel();
        let (entry_copy, repaint) = (entry.clone(), ctx.clone());
        std::thread::spawn(move || {
            run(&entry_copy, &rom, list_folder.as_deref(), |update| {
                let _ = sender.send(update);
                repaint.request_repaint();
            });
        });
        *self = Self::Preparing {
            entry: entry.id.clone(),
            updates,
        };
    }
}

/// Where a libretro core file may be installed.
fn core_folders(home: Option<&Path>) -> Vec<PathBuf> {
    let mut folders = vec![
        PathBuf::from("/usr/lib/x86_64-linux-gnu/libretro"),
        PathBuf::from("/usr/lib64/libretro"),
        PathBuf::from("/usr/lib/libretro"),
        PathBuf::from("/usr/local/lib/libretro"),
    ];
    if let Some(home) = home {
        folders.push(home.join(".config/retroarch/cores"));
        folders.push(home.join(".local/share/libretro/cores"));
        // The Flatpak RetroArch keeps its cores here (the build the discoveries
        // were verified with).
        folders.push(home.join(".var/app/org.libretro.RetroArch/config/retroarch/cores"));
    }
    folders
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_of(path: &Path) -> Option<String> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 256 * 1024 * 1024 {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(256 * 1024 * 1024).read_to_end(&mut bytes).ok()?;
    Some(hex(&Sha256::digest(&bytes)))
}

/// The installed core file whose complete SHA-256 is the tested one, or what
/// was found instead.
fn find_core(name: &str, want: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    let mut other = None;
    for folder in core_folders(home) {
        let path = folder.join(format!("{name}.so"));
        if !path.is_file() {
            continue;
        }
        match sha256_of(&path) {
            Some(found) if found == want.to_ascii_lowercase() => return Ok(path),
            Some(found) => other = Some((path, found)),
            None => {}
        }
    }
    let tested = want.get(..12).unwrap_or(want);
    Err(match other {
        Some((path, found)) => format!(
            "The core installed at {} is a different build from the one this was verified with \
             (installed {}…, tested {tested}…), so Explore will not use it. Install the tested \
             build of {name}, then try again.",
            path.display(),
            found.get(..12).unwrap_or(&found)
        ),
        None => format!(
            "No {name} core is installed. Install it in RetroArch (the tested build \
             has SHA-256 {tested}…), then try again."
        ),
    })
}

/// A real program (ELF), not a script: a wrapper script would start
/// RetroArch outside the session's sandbox and settings.
fn is_elf(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut magic))
        .is_ok()
        && magic == *b"\x7fELF"
}

/// The Flatpak RetroArch (the build the discoveries were verified with),
/// else RetroArch's own program.
/// The player's own BIOS with the wanted SHA-1 and the installed PCSX2
/// Flatpak, which must be exactly the build the recipe was verified on. Their
/// settings are only read, to learn where the BIOS folder is.
fn find_pcsx2(
    launch: &archivefs_core::patch_manager::KnownLaunch,
    home: Option<&Path>,
) -> Result<(PathBuf, Runner), String> {
    let home = home.ok_or("Your home folder is not known.")?;
    let program = PathBuf::from("/usr/bin/flatpak");
    let commit = std::process::Command::new(&program)
        .args(["info", "--show-commit", "net.pcsx2.PCSX2"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .ok_or("Install the Flatpak net.pcsx2.PCSX2, then try again.")?;
    if commit != launch.core_sha256 {
        return Err(format!(
            "Your PCSX2 is a different build from the one this starting point was made with \
             ({}), so Explore will not use it. The steps still work in your own PCSX2.",
            launch.core_version
        ));
    }
    let data = home.join(".var/app/net.pcsx2.PCSX2/config/PCSX2");
    let ini = std::fs::read_to_string(data.join("inis/PCSX2.ini")).unwrap_or_default();
    let folder = ini
        .lines()
        .find_map(|l| l.strip_prefix("Bios = "))
        .map_or_else(|| PathBuf::from("bios"), PathBuf::from);
    // The configured folder may be a sandbox-only path (a document portal
    // grant), so the usual places are searched too. Only the hash decides.
    let folders = [
        data.join(folder),
        data.join("bios"),
        home.join(".config/PCSX2/bios"),
    ];
    let want = launch
        .core_options
        .get("bios-sha1")
        .cloned()
        .unwrap_or_default();
    let bios = folders
        .iter()
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == 4 * 1024 * 1024))
        .find(|p| {
            std::fs::read(p).is_ok_and(|bytes| {
                let found: String = sha1::Sha1::digest(&bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                found.eq_ignore_ascii_case(&want)
            })
        })
        .ok_or("The BIOS this starting point was made with is not in your PCSX2 BIOS folders.")?;
    let user_dir = home.join(".local/share/flatpak");
    Ok((bios, Runner::Flatpak { program, user_dir }))
}

/// The ScummVM that Play uses. The launcher checks its version and that it
/// recognises the game.
fn find_scummvm() -> Result<(PathBuf, Runner), String> {
    let program = archivefs_core::scummvm_detection::resolve_scummvm_executable()
        .ok_or("ScummVM was not found. Install it (version 2.8.0 or newer), then try again.")?;
    Ok((program.clone(), Runner::Native { program }))
}

fn find_runner(home: Option<&Path>) -> Result<Runner, String> {
    let user_dir = home.map(|h| h.join(".local/share/flatpak"));
    let flatpak = Path::new("/usr/bin/flatpak");
    let installed = |dir: &Path| dir.join("app/org.libretro.RetroArch").is_dir();
    if flatpak.is_file()
        && let Some(user_dir) = user_dir
        && (installed(&user_dir) || installed(Path::new("/var/lib/flatpak")))
    {
        return Ok(Runner::Flatpak {
            program: flatpak.to_path_buf(),
            user_dir,
        });
    }
    let mut native = vec![
        PathBuf::from("/usr/games/retroarch"),
        PathBuf::from("/usr/bin/retroarch"),
        PathBuf::from("/usr/local/bin/retroarch"),
    ];
    if let Some(home) = home {
        native.insert(0, home.join(".local/bin/retroarch"));
    }
    if let Some(program) = native
        .into_iter()
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .find(|p| is_elf(p))
    {
        return Ok(Runner::Native { program });
    }
    Err(
        "RetroArch was not found. Install RetroArch (the Flatpak org.libretro.RetroArch is the \
         tested build), then try again."
            .into(),
    )
}

fn passthrough_env() -> Vec<(OsString, OsString)> {
    [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "XAUTHORITY",
        "PATH",
        "LANG",
        "EMUWIZ_EXPLORE_NO_INPUT",
    ]
    .into_iter()
    .filter_map(|key| std::env::var_os(key).map(|value| (key.into(), value)))
    .collect()
}

/// The disc a discovery was made on, from a playlist that names every disc of
/// its game. The launcher checks that disc itself, like any other.
fn disc_in_playlist(playlist: &Path, game: &str) -> Result<PathBuf, String> {
    use std::io::Read as _;
    let mut text = String::new();
    std::fs::File::open(playlist)
        .and_then(|file| file.take(64 * 1024).read_to_string(&mut text))
        .map_err(|why| format!("Your game's playlist could not be read: {why}"))?;
    let discs: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    let number = game
        .to_ascii_lowercase()
        .split_once("disc ")
        .and_then(|(_, rest)| {
            rest.split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse()
                .ok()
        })
        .unwrap_or(1_usize);
    let name = number
        .checked_sub(1)
        .and_then(|at| discs.get(at))
        .ok_or_else(|| format!("This needs disc {number}, and your playlist does not name it."))?;
    // Only a disc beside the playlist or below it.
    let plain = |part| matches!(part, std::path::Component::Normal(_));
    if !Path::new(name).components().all(plain) {
        return Err("Your game's playlist points outside its own folder.".into());
    }
    Ok(playlist.with_file_name(name))
}

const ARCHIVE_SUFFIXES: [&str; 5] = ["zip", "7z", "rar", "tar", "gz"];

pub(super) fn run(
    entry: &KnownDiscovery,
    rom: &Path,
    list_folder: Option<&Path>,
    say: impl Fn(Update),
) {
    let fail = |text: String| say(Update::Failed(text));
    let Some(launch) = entry.launch.as_ref() else {
        return fail(
            "This discovery has no launch recipe yet. Read its steps and try it yourself.".into(),
        );
    };
    let disc;
    let rom = if rom
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("m3u"))
    {
        match disc_in_playlist(rom, &entry.game) {
            Ok(path) => {
                disc = path;
                disc.as_path()
            }
            Err(why) => return fail(why),
        }
    } else {
        rom
    };
    let extension = rom
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    // A game in a ZIP is taken out into a private temporary folder, only until
    // the session has its own copy.
    let mut staged = None;
    let rom: &Path = if extension == "zip" {
        match archivefs_core::research_launch::stage_zipped_game(&entry.system, rom) {
            Ok(copy) => staged.insert(copy).path(),
            Err(message) => return fail(message),
        }
    } else if ARCHIVE_SUFFIXES.contains(&extension.as_str()) {
        return fail(format!(
            "Explore needs the plain game file, and this copy is inside a .{extension} archive. \
             Extract the game next to it (or use the unpacked copy), then try again."
        ));
    } else {
        rom
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    // For PlayStation 2 the "core" is the player's BIOS, and the exact
    // emulator build is checked instead of a core file.
    let found = if launch.core == "pcsx2" {
        find_pcsx2(launch, home.as_deref())
    } else if launch.core == "scummvm" {
        find_scummvm()
    } else {
        find_core(&launch.core, &launch.core_sha256, home.as_deref())
            .and_then(|core| Ok((core, find_runner(home.as_deref())?)))
    };
    let (core, runner) = match found {
        Ok(found) => found,
        Err(message) => return fail(message),
    };
    let parent = match archivefs_core::cheat_finder::finder::scratch_parent(None, || {
        research_cache(home.as_deref()).ok_or_else(|| "no cache folder".to_string())
    }) {
        Ok(parent) => parent,
        Err(why) => {
            return fail(format!(
                "The disposable session folder could not be made: {why}"
            ));
        }
    };
    retire_stale_sessions(&parent);
    let cheat = entry
        .native
        .as_ref()
        .filter(|n| n.format == "retroarch_cht" && !n.code.is_empty())
        .map(|n| ResearchCheat {
            description: &entry.title,
            code: &n.code,
        });
    let state = list_folder
        .filter(|_| {
            entry
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
        .zip(session_state_name(&launch.state_sha256))
        .map(|(folder, name)| folder.join("evidence").join(&entry.id).join(name));
    let request = ResearchRequest {
        state: state.as_deref(),
        launch,
        cheat,
        rom,
        core: &core,
        runner,
        scratch_parent: &parent,
        real_home: home.as_deref(),
        passthrough_env: passthrough_env(),
    };
    let prepared = match prepare(&request) {
        Ok(prepared) => prepared,
        Err(refusal) => return fail(describe(&refusal)),
    };
    // The session now holds its own copy. Removing this one before the emulator
    // starts means a killed EmuWiz cannot leave it behind.
    drop(staged);
    use std::os::unix::process::CommandExt;
    let log = std::fs::File::create(prepared.scratch.join("retroarch.log")).ok();
    let mut command = std::process::Command::new(&prepared.program);
    command
        .args(&prepared.args)
        .env_clear()
        .envs(prepared.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&prepared.scratch)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0);
    match log {
        Some(file) => command.stderr(file),
        None => command.stderr(Stdio::null()),
    };
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            remove_session(&parent, &prepared.scratch);
            return fail(format!("The emulator could not be started: {error}"));
        }
    };
    say(Update::Running {
        instructions: prepared.instructions.clone(),
        pid: child.id(),
    });
    let status = child.wait();
    let early = status.as_ref().is_ok_and(|s| !s.success());
    let tail = early
        .then(|| std::fs::read_to_string(prepared.scratch.join("retroarch.log")).ok())
        .flatten()
        .map(|text| {
            let lines: Vec<&str> = text.lines().collect();
            lines[lines.len().saturating_sub(6)..].join("\n")
        });
    remove_session(&parent, &prepared.scratch);
    match tail {
        Some(tail) if !tail.is_empty() => say(Update::Failed(format!(
            "The emulator stopped with an error. Its last messages:\n{tail}"
        ))),
        _ => say(Update::Ended),
    }
}

fn describe(refusal: &Refusal) -> String {
    refusal.explain()
}

/// Removes one finished session folder: only a folder this feature made
/// (named `research-…`, a real folder, directly inside `parent`).
fn remove_session(parent: &Path, scratch: &Path) {
    let named = scratch
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("research-"));
    let direct = scratch.parent() == Some(parent);
    let real = std::fs::symlink_metadata(scratch).is_ok_and(|m| m.is_dir());
    if named && direct && real {
        let _ = std::fs::remove_dir_all(scratch);
    }
}

/// Where disposable session folders are kept.
fn research_cache(home: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.map(|h| h.join(".cache")))
        .map(|base| base.join("emuwiz").join("research"))
}

/// Run when EmuWiz opens: clears sessions a killed EmuWiz could not remove.
pub(super) fn retire_left_over_sessions() {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(parent) = research_cache(home.as_deref()) {
        std::thread::spawn(move || retire_stale_sessions(&parent));
    }
}

/// Removes session folders left by an EmuWiz that no longer runs.
fn retire_stale_sessions(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_prefix("research-"))
            .and_then(|n| n.split('-').next())
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != std::process::id() && !Path::new(&format!("/proc/{pid}")).exists() {
            remove_session(parent, &entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_core_is_found_only_by_its_complete_hash_and_a_wrong_one_is_explained() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(".config/retroarch/cores");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("parallel_n64_libretro.so"), b"core").unwrap();
        let good = hex(&Sha256::digest(b"core"));
        assert!(find_core("parallel_n64_libretro", &good, Some(dir.path())).is_ok());
        let wrong = "0".repeat(64);
        let message = find_core("parallel_n64_libretro", &wrong, Some(dir.path())).unwrap_err();
        assert!(
            message.contains("different build") && message.contains("Install the tested"),
            "{message}"
        );
        let none = find_core("other_libretro", &good, Some(dir.path())).unwrap_err();
        assert!(none.contains("Install it in RetroArch"), "{none}");
    }

    #[test]
    fn a_core_in_the_flatpak_cores_folder_is_found_by_its_hash() {
        let home = tempfile::tempdir().unwrap();
        let cores = home
            .path()
            .join(".var/app/org.libretro.RetroArch/config/retroarch/cores");
        std::fs::create_dir_all(&cores).unwrap();
        std::fs::write(cores.join("x_libretro.so"), b"core bytes").unwrap();
        let want = hex(&Sha256::digest(b"core bytes"));
        let found = find_core("x_libretro", &want, Some(home.path())).unwrap();
        assert!(found.starts_with(&cores));
        assert!(find_core("x_libretro", &"0".repeat(64), Some(home.path())).is_err());
    }

    #[test]
    fn a_wrapper_script_is_never_taken_for_retroarch() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("retroarch");
        std::fs::write(
            &script,
            "#!/usr/bin/env bash\nexec flatpak run org.libretro.RetroArch \"$@\"\n",
        )
        .unwrap();
        assert!(!is_elf(&script));
        assert!(is_elf(Path::new("/bin/sh")) || is_elf(Path::new("/usr/bin/env")));
    }

    #[test]
    fn only_a_session_folder_this_feature_made_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let mine = parent.join("research-1-2");
        let other = parent.join("something-else");
        std::fs::create_dir_all(mine.join("home")).unwrap();
        std::fs::create_dir(&other).unwrap();
        remove_session(parent, &other);
        assert!(other.exists(), "not one of ours");
        let link = parent.join("research-9-9");
        std::os::unix::fs::symlink(&other, &link).unwrap();
        remove_session(parent, &link);
        assert!(other.exists() && link.exists(), "a link is never followed");
        remove_session(parent, &mine);
        assert!(!mine.exists());
        // A session of a process that no longer exists is retired; ours is not.
        let stale = parent.join("research-4194999-1");
        let live = parent.join(format!("research-{}-1", std::process::id()));
        std::fs::create_dir(&stale).unwrap();
        std::fs::create_dir(&live).unwrap();
        retire_stale_sessions(parent);
        assert!(!stale.exists() && live.exists());
    }

    #[test]
    fn a_playlist_gives_the_disc_the_discovery_was_made_on() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("Zed (USA).m3u");
        std::fs::write(
            &list,
            "#EXTM3U\nZed (Disc 1).chd\r\n\ndiscs/Zed (Disc 2).chd\n",
        )
        .unwrap();
        let disc = |game: &str| disc_in_playlist(&list, game);
        assert_eq!(disc("Zed (USA)"), Ok(dir.path().join("Zed (Disc 1).chd")));
        let second = dir.path().join("discs/Zed (Disc 2).chd");
        assert_eq!(disc("Zed (USA) (Disc 2)"), Ok(second.clone()));
        assert_eq!(disc("Zed (NA - Disc 2)"), Ok(second));
        assert!(disc("Zed (USA) (Disc 3)").unwrap_err().contains("disc 3"));
        std::fs::write(&list, "../elsewhere.chd\n").unwrap();
        assert!(disc("Zed").unwrap_err().contains("outside"));
        std::fs::write(&list, "/elsewhere.chd\n").unwrap();
        assert!(disc("Zed").unwrap_err().contains("outside"));
    }

    #[test]
    fn an_archived_game_is_explained_not_started() {
        let entry: KnownDiscovery = serde_json::from_str(
            r#"{"id":"x","system":"s","game":"g","launch":{"core":"parallel_n64_libretro"}}"#,
        )
        .unwrap();
        let (sender, receiver) = channel();
        run(&entry, Path::new("/games/pm.7z"), None, |u| {
            let _ = sender.send(u);
        });
        match receiver.try_recv() {
            Ok(Update::Failed(text)) => assert!(text.contains("inside a .7z archive"), "{text}"),
            _ => panic!("expected an explanation"),
        }
    }

    /// A hand-run demonstration, never part of a normal test run: starts the
    /// first entry of `EXPLORE_DEMO_LIST` whose title contains
    /// `EXPLORE_DEMO_TITLE` with `EXPLORE_DEMO_ROM`, on the display in
    /// `DISPLAY` (a private one), waits `EXPLORE_DEMO_SECONDS`, saves a
    /// screenshot to `EXPLORE_DEMO_SHOT` (xwd), then stops exactly the
    /// process it started.
    #[test]
    #[ignore]
    fn demo_a_real_explore_session() {
        let (Some(list), Some(title), Some(rom), Some(shot)) = (
            std::env::var_os("EXPLORE_DEMO_LIST"),
            std::env::var("EXPLORE_DEMO_TITLE").ok(),
            std::env::var_os("EXPLORE_DEMO_ROM"),
            std::env::var_os("EXPLORE_DEMO_SHOT"),
        ) else {
            return;
        };
        let seconds: u64 = std::env::var("EXPLORE_DEMO_SECONDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(40);
        // Tests run under a private HOME; a demonstration may name the one
        // holding the files a player would have.
        for (name, key) in [
            ("EXPLORE_DEMO_HOME", "HOME"),
            ("EXPLORE_DEMO_RUNTIME", "XDG_RUNTIME_DIR"),
        ] {
            if let Some(value) = std::env::var_os(name) {
                // SAFETY: this ignored test is run alone, before any thread starts.
                unsafe { std::env::set_var(key, value) };
            }
        }
        let folder = Path::new(&list).parent().map(Path::to_path_buf);
        let list = archivefs_core::patch_manager::load_known_discoveries(Path::new(&list)).unwrap();
        let entry = list
            .search(&title, 50)
            .into_iter()
            .find(|e| e.title.contains(&title) && e.launch.is_some())
            .cloned()
            .expect("an entry with a launch recipe");
        let (sender, receiver) = channel();
        let rom = PathBuf::from(rom);
        let worker = std::thread::spawn(move || {
            run(&entry, &rom, folder.as_deref(), |u| {
                let _ = sender.send(u);
            })
        });
        let pid = match receiver.recv().expect("the session reported nothing") {
            Update::Running {
                instructions,
                pid: p,
            } => {
                println!("RUNNING pid {p}");
                for line in &instructions {
                    println!("  - {line}");
                }
                p
            }
            Update::Failed(text) => panic!("did not start: {text}"),
            Update::Ended => panic!("ended at once"),
        };
        std::thread::sleep(std::time::Duration::from_secs(seconds));
        let status = std::process::Command::new("xwd")
            .args(["-root", "-silent", "-out"])
            .arg(&shot)
            .status();
        println!("screenshot: {status:?}");
        // SAFETY: this number is the child this test's own session started.
        unsafe { libc::kill(pid as i32, libc::SIGTERM) };
        let _ = worker.join();
        for update in receiver.try_iter() {
            if let Update::Failed(text) = update {
                println!("closed with: {text}");
            }
        }
    }
}
