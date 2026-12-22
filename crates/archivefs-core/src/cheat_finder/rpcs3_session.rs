//! A Cheat Finder session with RPCS3 (the PlayStation 3), started by EmuWiz
//! itself: the [`StandaloneEmulator`] for RPCS3.
//!
//! EmuWiz starts the player's RPCS3 Flatpak in its own sandbox
//! ([`super::standalone::flatpak`]) with a profile made in the session's own
//! folder: RPCS3's settings name a GDB server on a socket inside that
//! folder, the firmware is a copy, and the game is only read. The
//! connection to that server is made once and **kept**: RPCS3 stops
//! answering a new connection while the game runs after one was closed
//! (measured 2026-12-22, RPCS3 0.0.42).
//!
//! What a player should know, and where it is handled:
//!
//! - **Every wait is bounded.** Both directions of the socket have a
//!   timeout ([`ANSWER`]), so no look, write or read waits for a frozen
//!   RPCS3 for longer than that per step.
//! - **A game is never left stopped.** Connecting stops the game; it runs
//!   again as soon as the connection is made, and again after every look.
//!   When the session closes (or the backend is let go of for any reason)
//!   the game is told to run first and the connection is closed after.
//! - **If EmuWiz itself dies** while the game is stopped, RPCS3 freezes
//!   the game for good. The sandbox ends with EmuWiz (`--die-with-parent`),
//!   so the frozen RPCS3 does not stay behind; a start that gets no answer
//!   from RPCS3 says to stop the game in RPCS3 and start it again.
//! - **A game paused in RPCS3's own window** cannot be told apart from a
//!   running one by the debugger alone; see [`super::rpcs3_backend`].
//! - **Saves.** The player's own saves of this game are copied in (the
//!   originals are only read); a fresh start reads none. Progress made in a
//!   session is not kept (see [`NO_KEEPING`]).

use std::ffi::OsString;
use std::os::unix::fs::DirBuilderExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use archivefs_memscan::MemoryBackend;

use super::gdb_remote::GdbRemote;
use super::rpcs3_backend::{FRAME_NOTE, Rpcs3Backend};
use super::rpcs3_work::Rpcs3Work;
use super::standalone::flatpak::{Devices, FlatpakApp};
use super::standalone::{LaunchPlan, SaveChoice, StandaloneEmulator};

pub mod player;

/// RPCS3's Flatpak application id.
pub const APP_ID: &str = "net.rpcs3.RPCS3";
/// Said to the player once, with every session.
pub const NO_KEEPING: &str = "Progress made in this session is not kept: your own PlayStation 3 saves are \
     only read (copies are used) and never changed.";
/// Said when the session starts without the player's saves.
pub const FRESH: &str =
    "This session starts without your saves, and progress made in it isn't kept.";
/// The most save folders of one game copied into a session.
const MAX_SAVE_FOLDERS: usize = 64;
/// The most bytes of one game's saves copied into a session.
const MAX_SAVE_BYTES: u64 = 256 * 1024 * 1024;
const DEBUGGER: &str = "gdb.sock";
/// The longest a socket path may be (`sockaddr_un`).
pub const SOCKET_PATH_MAX: usize = 107;
/// The longest RPCS3 may take over one answer, in either direction. A look,
/// change or read is several answers; none waits longer than this for one.
pub const ANSWER: Duration = Duration::from_millis(1500);
/// RPCS3 creates its heap about a minute after boot (measured); a session
/// is ready only once it exists.
const HEAP: std::ops::Range<u64> = 0x3000_0000..0x5000_0000;
/// The most licence files copied into a session.
const MAX_LICENCES: usize = 256;
/// The largest licence file copied.
const MAX_LICENCE_BYTES: u64 = 4096;

/// How RPCS3 is installed: the player's Flatpak.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rpcs3Flatpak {
    pub flatpak: PathBuf,
    pub user_dir: PathBuf,
    /// The deployment started (64 hex digits): the one installed.
    pub commit: String,
    pub devices: Devices,
    /// The player's own RPCS3 folders: absent or read-only in the sandbox.
    pub protect: Vec<PathBuf>,
    /// Further `flatpak run` options.
    pub extra_options: Vec<OsString>,
}

/// What a session reads of the player's RPCS3.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rpcs3Files {
    /// The player's firmware folder (`dev_flash`): copied, never changed.
    pub dev_flash: PathBuf,
    /// The player's licence folder (`exdata`): its small `.rap` files are
    /// copied (0600) for games that need one. Never printed or reported.
    pub exdata: Option<PathBuf>,
    /// The player's save folder (`savedata`): this game's folders are copied.
    pub savedata: Option<PathBuf>,
}

/// How the session shows and plays the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// The player's own settings for picture and sound (the defaults).
    AsPlayed,
    /// A test: nothing is drawn and no sound is made.
    Silent,
    /// A test on the graphics card, no sound.
    Graphics,
}

/// RPCS3, for one game.
pub struct Rpcs3Emulator {
    pub flatpak: Rpcs3Flatpak,
    pub files: Rpcs3Files,
    /// The game's title id (for example `NPEB00526`), from its own files.
    pub title_id: String,
    pub output: Output,
    /// The player's RPCS3 settings folder, where kept cheats are written
    /// when the session closes. `None`: keeping is not offered.
    pub keep_config: Option<PathBuf>,
    /// The game's program (set when the session is prepared).
    content: Option<PathBuf>,
    /// The connection, made once and kept while the game starts.
    pending: Option<Rpcs3Backend<UnixStream>>,
    notes: Vec<String>,
}

impl Rpcs3Emulator {
    pub fn new(flatpak: Rpcs3Flatpak, files: Rpcs3Files, title_id: &str, output: Output) -> Self {
        Self {
            flatpak,
            files,
            title_id: title_id.to_string(),
            output,
            keep_config: None,
            content: None,
            pending: None,
            notes: vec![FRAME_NOTE.to_string(), NO_KEEPING.to_string()],
        }
    }

    /// What the player must be told about this session, in plain words.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// The player's own saves (copies), or nothing.
    pub fn save_choices(&self) -> Vec<SaveChoice> {
        let mut choices = Vec::new();
        if self.files.savedata.is_some() {
            choices.push(SaveChoice::PlayersCopies);
        }
        choices.push(SaveChoice::Fresh);
        choices
    }
}

fn plain_title(id: &str) -> bool {
    !id.is_empty() && id.len() <= 16 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `path` as a YAML double-quoted scalar; refuses what cannot be held.
fn quoted(path: &Path) -> Result<String, String> {
    match path.to_str() {
        Some(text) if !text.contains(['"', '\\']) && !text.chars().any(char::is_control) => {
            Ok(format!("\"{text}\""))
        }
        _ => Err(format!(
            "{} has a name RPCS3's settings cannot hold",
            path.display()
        )),
    }
}

/// Copies the folder `from` into the new folder `to`, plain files and
/// folders only; links and anything else are refused, never followed.
fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let told = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(to)
        .map_err(|e| told(to, e))?;
    for entry in std::fs::read_dir(from).map_err(|e| told(from, e))? {
        let entry = entry.map_err(|e| told(from, e))?;
        let (source, target) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type().map_err(|e| told(&source, e))?;
        if kind.is_dir() {
            copy_tree(&source, &target)?;
        } else if kind.is_file() {
            std::fs::copy(&source, &target).map_err(|e| told(&source, e))?;
        } else {
            return Err(format!(
                "{} is not a plain file or folder",
                source.display()
            ));
        }
    }
    Ok(())
}

/// The bytes of the plain files below `dir`; refuses anything else.
fn tree_bytes(dir: &Path) -> Result<u64, String> {
    let told = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let mut total = 0u64;
    for entry in std::fs::read_dir(dir).map_err(|e| told(dir, e))? {
        let entry = entry.map_err(|e| told(dir, e))?;
        let kind = entry.file_type().map_err(|e| told(dir, e))?;
        if kind.is_dir() {
            total += tree_bytes(&entry.path())?;
        } else if kind.is_file() {
            total += entry.metadata().map_err(|e| told(dir, e))?.len();
        } else {
            return Err(format!(
                "{} is not a plain file or folder",
                entry.path().display()
            ));
        }
    }
    Ok(total)
}

impl Rpcs3Emulator {
    /// The folder RPCS3 reads its settings from, inside scratch.
    fn config_dir(&self, app: &FlatpakApp, scratch: &Path) -> PathBuf {
        app.app_data(scratch).join("config").join("rpcs3")
    }

    fn settings(&self, socket: &Path) -> Result<String, String> {
        let mut text = String::from("Miscellaneous:\n");
        text.push_str(&format!("  GDB Server: {}\n", quoted(socket)?));
        text.push_str("  Automatically start games after boot: true\n");
        text.push_str("  Exit RPCS3 when process finishes: false\n");
        text.push_str("  Show PPU compilation hint: false\n");
        text.push_str("  Start games in fullscreen mode: false\n");
        text.push_str("Input/Output:\n  Keyboard: \"Null\"\n  Mouse: \"Null\"\n");
        match self.output {
            Output::AsPlayed => {}
            Output::Silent => {
                text.push_str("Video:\n  Renderer: \"Null\"\nAudio:\n  Renderer: \"Null\"\n");
            }
            Output::Graphics => {
                text.push_str("Video:\n  Renderer: \"Vulkan\"\nAudio:\n  Renderer: \"Null\"\n");
            }
        }
        Ok(text)
    }

    /// This game's save folders (named with its title id), copied into the
    /// session's own profile. The player's are only read.
    fn bring_saves(&mut self, into: &Path) -> Result<(), String> {
        let Some(savedata) = self.files.savedata.clone() else {
            return Ok(());
        };
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(into)
            .map_err(|e| format!("{}: {e}", into.display()))?;
        let mut folders = 0usize;
        let mut bytes = 0u64;
        for entry in std::fs::read_dir(&savedata)
            .map_err(|e| format!("{}: {e}", savedata.display()))?
            .flatten()
        {
            let name = entry.file_name();
            let Some(text) = name.to_str() else { continue };
            if !text.starts_with(&self.title_id) || text.contains(['/', '\\']) {
                continue;
            }
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            folders += 1;
            bytes += tree_bytes(&entry.path())?;
            if folders > MAX_SAVE_FOLDERS || bytes > MAX_SAVE_BYTES {
                return Err("this game's saves are larger than a session copies".into());
            }
            copy_tree(&entry.path(), &into.join(text))?;
        }
        self.notes.push(if folders == 0 {
            "You have no saves of this game yet, so the session starts a new game.".to_string()
        } else {
            format!("Copies of {folders} of your saves of this game are in this session.")
        });
        Ok(())
    }

    /// The small licence files the player's RPCS3 holds, copied into the
    /// session's own profile.
    fn bring_licences(&self, into: &Path) -> Result<(), String> {
        let Some(exdata) = &self.files.exdata else {
            return Ok(());
        };
        let Ok(entries) = std::fs::read_dir(exdata) else {
            return Ok(());
        };
        let mut copied = 0usize;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(text) = name.to_str() else { continue };
            if !text.ends_with(".rap") || text.contains(['/', '\\']) {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if !meta.is_file() || meta.len() > MAX_LICENCE_BYTES {
                continue;
            }
            if copied >= MAX_LICENCES {
                break;
            }
            super::standalone::bring_copy(&entry.path(), into, text)?;
            copied += 1;
        }
        Ok(())
    }
}

impl StandaloneEmulator for Rpcs3Emulator {
    type Backend = Rpcs3Work<UnixStream>;

    fn prepare(
        &mut self,
        scratch: &Path,
        content: &Path,
        saves: SaveChoice,
    ) -> Result<LaunchPlan, String> {
        if saves == SaveChoice::PlayersCopies && self.files.savedata.is_none() {
            return Err("RPCS3 has no saves of yours to copy".into());
        }
        if !plain_title(&self.title_id) {
            return Err("the game's title id is not a plain id".into());
        }
        let must_not_write = {
            let mut paths = self.flatpak.protect.clone();
            paths.push(self.files.dev_flash.clone());
            paths.extend(self.files.exdata.clone());
            paths
        };
        let app = FlatpakApp {
            flatpak: self.flatpak.flatpak.clone(),
            user_dir: self.flatpak.user_dir.clone(),
            system: false,
            app_id: APP_ID.into(),
            commit: Some(self.flatpak.commit.clone()),
            read_write: vec![scratch.to_path_buf()],
            read_only: vec![content.to_path_buf()],
            devices: self.flatpak.devices,
            must_not_write,
            inside_environment: Vec::new(),
            extra_options: self.flatpak.extra_options.clone(),
        };
        let config = self.config_dir(&app, scratch);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&config)
            .map_err(|e| format!("{}: {e}", config.display()))?;
        let socket = scratch.join(DEBUGGER);
        let length = socket.as_os_str().len();
        if length > SOCKET_PATH_MAX {
            return Err(format!(
                "the session folder's path is too long for RPCS3's debugger socket ({length} \
                 bytes, at most {SOCKET_PATH_MAX}): choose a session folder with a shorter path"
            ));
        }
        copy_tree(&self.files.dev_flash, &config.join("dev_flash"))?;
        let exdata = config
            .join("dev_hdd0")
            .join("home")
            .join("00000001")
            .join("exdata");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&exdata)
            .map_err(|e| format!("{}: {e}", exdata.display()))?;
        self.bring_licences(&exdata)?;
        if saves == SaveChoice::PlayersCopies {
            self.bring_saves(&config.join("dev_hdd0/home/00000001/savedata"))?;
        } else {
            self.notes.push(FRESH.to_string());
        }
        let settings = self.settings(&socket)?;
        std::fs::write(config.join("config.yml"), settings)
            .map_err(|e| format!("{}: {e}", config.join("config.yml").display()))?;
        // The game's own program: a folder holding it, or the program itself.
        self.content = Some(content.to_path_buf());
        let arguments: Vec<OsString> = vec!["--no-gui".into(), content.into()];
        app.plan(scratch, arguments, vec![socket])
    }

    /// Made once; then, until the game is in play with its heap, "not yet".
    /// The connection is kept between tries: closing it would stop RPCS3
    /// answering.
    fn connect(&mut self, scratch: &Path, _deadline: Instant) -> Result<Self::Backend, String> {
        if self.pending.is_none() {
            let told = |e: std::io::Error| format!("RPCS3's debugger: {e}");
            let stream = UnixStream::connect(scratch.join(DEBUGGER)).map_err(told)?;
            stream.set_read_timeout(Some(ANSWER)).map_err(told)?;
            stream.set_write_timeout(Some(ANSWER)).map_err(told)?;
            let gdb = GdbRemote::connect(stream).map_err(|e| {
                format!(
                    "RPCS3 did not answer ({e}). If EmuWiz stopped unexpectedly just before, \
                     RPCS3 may be holding the game stopped: stop the game in RPCS3 and start it \
                     again"
                )
            })?;
            let mut backend = Rpcs3Backend::new(gdb, &self.title_id);
            // Connecting stopped the game: let it run while it starts.
            backend.resume().map_err(|e| e.to_string())?;
            self.pending = Some(backend);
        }
        let backend = self.pending.as_mut().ok_or("no connection")?;
        backend.probe().map_err(|e| e.to_string())?;
        if !backend.regions().iter().any(|r| HEAP.contains(&r.start)) {
            return Err("the game is still starting".into());
        }
        let backend = self.pending.take().ok_or("no connection")?;
        Ok(Rpcs3Work::new(
            backend,
            &self.title_id,
            &self.flatpak.commit,
        ))
    }

    /// The game runs first, then RPCS3 is asked to leave.
    fn ask_to_quit(&mut self, backend: &mut Self::Backend) -> Result<(), String> {
        backend.backend().let_run();
        Ok(())
    }

    /// Writes what the player asked to keep, now that this session's RPCS3
    /// has gone. The program's hash is read from this session's own log: it
    /// is never taken from anywhere else.
    fn after_exit(
        &mut self,
        scratch: &Path,
        keeps: &[(u32, u8, u32)],
        _quit_cleanly: bool,
    ) -> Vec<String> {
        use crate::patch_manager::rpcs3_keep::ProgramHash;
        use crate::patch_manager::rpcs3_keep_files::{hash_in_log, keep_all, rpcs3_state};
        if keeps.is_empty() {
            return Vec::new();
        }
        let Some(config) = self.keep_config.clone() else {
            return vec![
                "Cheats could not be kept: no RPCS3 settings folder to keep them in.".into(),
            ];
        };
        let Some(content) = self.content.clone() else {
            return vec!["Cheats could not be kept: the game was not known.".into()];
        };
        let Some(version) = player::app_version_of(&content) else {
            return vec![
                "Cheats could not be kept: EmuWiz could not read the game's version.".into(),
            ];
        };
        let hash = log_candidates(scratch)
            .iter()
            .filter_map(|file| read_log(file))
            .find_map(|text| hash_in_log(&text))
            .and_then(|h| ProgramHash::from_own_session(&h, true).ok());
        let Some(hash) = hash else {
            return vec![
                "Cheats could not be kept: EmuWiz could not read the game's program hash from \
                 this session's own RPCS3 log."
                    .into(),
            ];
        };
        keep_all(
            &config,
            rpcs3_state(),
            &hash,
            &self.title_id,
            &version,
            keeps,
        )
    }

    fn quits_when_asked_to_terminate(&self) -> Option<&'static str> {
        Some("rpcs3")
    }
}

/// Where this session's RPCS3 may have written its log.
fn log_candidates(scratch: &Path) -> Vec<PathBuf> {
    let app = scratch.join("home/.var/app").join(APP_ID);
    vec![
        app.join("cache/rpcs3/RPCS3.log"),
        app.join("config/rpcs3/RPCS3.log"),
        app.join("config/rpcs3/log/RPCS3.log"),
        scratch.join(super::standalone::LOG_NAME),
    ]
}

/// A log read whole up to a limit; a log that is not there is not an error.
fn read_log(file: &Path) -> Option<String> {
    use std::io::Read as _;
    let meta = std::fs::symlink_metadata(file).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(file)
        .ok()?
        .take(32 * 1024 * 1024)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

#[cfg(test)]
mod tests;
