//! A finder session: the finder's own RetroArch child, its scratch
//! configuration, the stdin command channel, and the safe stop.
//!
//! **Containment.** Everything RetroArch or the core may write is under the
//! session's scratch folder:
//! - `HOME` is always `scratch/home`, so `~` paths (from the seed or from
//!   RetroArch's defaults) and anything a core writes under HOME land there.
//! - The game and any firmware files are *copied* into `scratch/content`
//!   and `scratch/system`; RetroArch only ever opens the copies. The
//!   originals are only read, once, by the copy. Each file is copied by its
//!   base name alone, so a game made of several files (a `.cue` sheet and
//!   its `.bin` tracks, an `.m3u` playlist, ...) is refused with a clear
//!   message ([`MULTI_FILE_EXTENSIONS`]); support for those is Stage D
//!   work, as are firmware files a core expects in a subfolder.
//! - Every directory and history/favourites path RetroArch writes is set to
//!   scratch by the generated config, which overrides the seed.
//!
//! The user's real `retroarch.cfg` is at most *read* to seed controls and
//! video settings ([`read_seed_config`]); it is never written. Only the
//! settings on [`is_seed_key`]'s allowlist, with plain values, are carried
//! over ([`allowlisted_seed`]); every other line, including credentials
//! ([`is_credential_key`]), any path and any setting RetroArch adds later,
//! is dropped. It is read once ([`read_seed_once`]): the SHA-256 is of the
//! same bytes that are parsed. It is hashed again after RetroArch has
//! stopped ([`SeedCheck`]), and a change is reported. No save state is
//! created or loaded by the finder, and the hotkeys and menu entries that
//! would pause, step, rewind, reset, load or save states or apply cheats
//! are unbound or hidden, so the user cannot move the game behind the
//! adapter's frame count.
//!
//! **D-Bus.** Each session starts its own private session bus
//! ([`super::bus`]) and RetroArch gets only that address in
//! `DBUS_SESSION_BUS_ADDRESS`; its socket is in a short per-session folder
//! under `XDG_RUNTIME_DIR`, not in the scratch root. RetroArch is not given the user's real
//! session bus address; the real socket remains reachable by path outside
//! a sandbox.
//!
//! **Network.** The child starts with an empty environment plus exactly the
//! variables in [`FinderEnvironment`] (no proxy variables). The generated
//! config turns off the network features RetroArch 1.21.0 has a setting
//! for (command port, remote, netplay announce/NAT/relay, achievements,
//! cloud sync, AI service, Discord, online updater, thumbnail downloads)
//! and unbinds the netplay hotkeys. Netplay itself has no off switch: the
//! Netplay main-menu entry (`content_show_netplay`) and the Network
//! settings page (`settings_show_network`) are hidden instead. Whether any
//! other menu path still reaches netplay was not checked (the menu source
//! was not reviewed); a sandbox network namespace removes the route
//! entirely. The command channel itself is stdin/stdout only.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::launch::cheat_runtime_retroarch::{SeedOutcome, compose_base_config};

use super::backend::{RetroArchStdinBackend, StdinOptions};
use super::build_check::Trust;
use super::bus::{DBUS_DAEMON, PrivateBus};
use super::child::{FinderChild, QUIT_WAIT, StopOutcome, TERM_WAIT};
use super::flatpak::FlatpakRetroArch;
use super::link::Link;
use super::live::{LiveCore, LiveProcess};
use crate::cheat_finder::core_ram;
use crate::cheat_finder::write::{
    ActiveEntry, Canary, MachineFact, Order, Refusal, SessionIdentity, SessionState, Span, Value,
    WriteKind, WriteLock, WriteRequest, content_fixes_48k, content_is_game_boy_color,
    content_is_original_game_boy, game_boy_wram1_mapped, may_hold, profile_canary,
    profile_content_header, profile_ram_fact, profile_system,
};
use crate::cheat_finder::write_op::{
    GateInputs, RamProof, WriteOutcome, ram_write_once, write_once,
};

/// The only environment the child gets. Nothing is inherited. `HOME` and
/// `DBUS_SESSION_BUS_ADDRESS` are not fields: they are always the session's
/// `scratch/home` and its private bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinderEnvironment {
    pub display: Option<OsString>,
    /// The X cookie file. `HOME` is scratch, so without it X clients look
    /// for `scratch/home/.Xauthority` and cannot open the display. Passed
    /// through only as an absolute path; RetroArch only reads it.
    pub xauthority: Option<OsString>,
    pub wayland_display: Option<OsString>,
    pub xdg_runtime_dir: Option<OsString>,
    pub path: OsString,
}

impl FinderEnvironment {
    /// The variable names this type can ever set.
    pub const NAMES: [&'static str; 7] = [
        "DISPLAY",
        "XAUTHORITY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "HOME",
        "PATH",
        "DBUS_SESSION_BUS_ADDRESS",
    ];

    /// Exactly these pairs, in this order; absent optional values are left
    /// out. `home` is the session's scratch home, `bus` its private bus.
    pub fn pairs(&self, home: &Path, bus: &str) -> Vec<(OsString, OsString)> {
        let values = [
            self.display.clone(),
            self.xauthority
                .clone()
                .filter(|x| Path::new(x).is_absolute()),
            self.wayland_display.clone(),
            self.xdg_runtime_dir.clone(),
            Some(home.as_os_str().to_owned()),
            Some(self.path.clone()),
            Some(OsString::from(bus)),
        ];
        Self::NAMES
            .iter()
            .zip(values)
            .filter_map(|(name, value)| value.map(|v| (OsString::from(name), v)))
            .collect()
    }

    /// The display variables of this process (and `PATH`, with a plain
    /// default). Nothing else is taken from the caller's environment.
    pub fn from_process() -> Self {
        Self {
            display: std::env::var_os("DISPLAY"),
            xauthority: std::env::var_os("XAUTHORITY"),
            wayland_display: std::env::var_os("WAYLAND_DISPLAY"),
            xdg_runtime_dir: std::env::var_os("XDG_RUNTIME_DIR"),
            path: std::env::var_os("PATH")
                .unwrap_or_else(|| OsString::from("/usr/games:/usr/bin:/bin")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FinderLaunch {
    /// Absolute path of the program to start: RetroArch itself, or a
    /// sandbox launcher whose `program_args` end with RetroArch's path (then
    /// "never SIGKILL" holds only for the launcher; see [`super::child`]).
    pub program: PathBuf,
    pub program_args: Vec<OsString>,
    pub core: PathBuf,
    /// The game file. Only read, to copy it into `scratch/content`.
    pub content: PathBuf,
    /// Real config, read only, to seed settings. `None`: RetroArch defaults.
    pub seed_config: Option<PathBuf>,
    /// Firmware files, each only read, to copy into `scratch/system`.
    pub firmware: Vec<PathBuf>,
    /// An existing, empty, real (not linked) directory owned by this session.
    pub scratch: PathBuf,
    pub environment: FinderEnvironment,
    pub options: StdinOptions,
    pub quit_wait: Duration,
    pub term_wait: Duration,
    /// Absolute path of `dbus-daemon` for the private bus.
    pub dbus_daemon: PathBuf,
    /// Core options written to the scratch core-options file. Only
    /// [`CoreOption`] values exist, so nothing outside the allowlist can be
    /// set; each option name may appear once.
    pub core_options: Vec<CoreOption>,
    /// The player's own progress to start from (owner 2026-12-02): copies
    /// only, placed in the session's scratch folder. `None`: a new game.
    pub progress: Option<FinderProgress>,
    /// A code the core itself applies as the content starts: only for the
    /// build check's own test program ([`super::build_check`]).
    pub start_code: Option<StartCode>,
}

/// A code in the core's own format, and the name RetroArch files the core's
/// cheats under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StartCode {
    pub core_name: &'static str,
    pub code: &'static str,
}

/// Where a finder session starts (owner 2026-12-02). The player's files are
/// only read: each is copied into the session's scratch folder, which is
/// discarded with the session, so the originals never change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinderProgress {
    /// The game's own save: its `.srm` battery file and, when the game has a
    /// clock, the `.rtc` beside it.
    Save(Vec<PathBuf>),
    /// One RetroArch save state for this game and core, loaded as the game
    /// starts.
    State(PathBuf),
}

/// One file the session started from: kept in the session's evidence (never
/// in a cheat's key), so a later check can see which progress a cheat was
/// found in (CALIBURN 2026-12-02).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeededFile {
    pub source: PathBuf,
    pub sha256: String,
    pub bytes: u64,
    /// The session's copy.
    pub copy: PathBuf,
}

/// The largest save or state the finder copies. Real RetroArch states for
/// the cores the finder runs are well under this.
pub const PROGRESS_LIMIT: u64 = 64 * 1024 * 1024;

/// Copies the player's progress into scratch, named as RetroArch looks for
/// it for `content` (the session's own copy of the game). A save keeps its
/// `.srm`/`.rtc` extension; a state becomes the auto-load state. Each source
/// must be a plain file (not a link), read once: the bytes hashed are the
/// bytes written.
fn seed_progress(
    progress: &FinderProgress,
    scratch: &Path,
    content: &Path,
) -> Result<Vec<SeededFile>, FinderStartError> {
    let fail = |why: String| FinderStartError::Scratch(why);
    let stem = content
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fail("the game's copy has no usable name".into()))?;
    let targets: Vec<(&PathBuf, PathBuf)> = match progress {
        FinderProgress::Save(files) => {
            if files.is_empty() {
                return Err(fail("no save file was chosen".into()));
            }
            let mut seen = Vec::new();
            let mut out = Vec::new();
            for file in files {
                let ext = file
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .filter(|e| e == "srm" || e == "rtc")
                    .ok_or_else(|| {
                        fail(format!(
                            "{} is not a RetroArch save (.srm or .rtc)",
                            file.display()
                        ))
                    })?;
                if seen.contains(&ext) {
                    return Err(fail(format!("two .{ext} files were chosen for one game")));
                }
                out.push((file, scratch.join("saves").join(format!("{stem}.{ext}"))));
                seen.push(ext);
            }
            out
        }
        FinderProgress::State(file) => {
            vec![(
                file,
                scratch.join("states").join(format!("{stem}.state.auto")),
            )]
        }
    };
    let mut seeded = Vec::new();
    for (source, target) in targets {
        let meta =
            fs::symlink_metadata(source).map_err(|e| fail(format!("{}: {e}", source.display())))?;
        if !meta.file_type().is_file() {
            return Err(fail(format!("{} is not a plain file", source.display())));
        }
        if meta.len() > PROGRESS_LIMIT {
            return Err(fail(format!(
                "{} is larger than the {PROGRESS_LIMIT} byte limit for a save or state",
                source.display()
            )));
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        std::io::Read::read_to_end(
            &mut std::io::Read::take(
                fs::File::open(source).map_err(|e| fail(format!("{}: {e}", source.display())))?,
                PROGRESS_LIMIT + 1,
            ),
            &mut bytes,
        )
        .map_err(|e| fail(format!("{}: {e}", source.display())))?;
        if bytes.len() as u64 > PROGRESS_LIMIT {
            return Err(fail(format!("{} grew while it was read", source.display())));
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .and_then(|mut f| std::io::Write::write_all(&mut f, &bytes))
            .map_err(|e| fail(format!("{}: {e}", target.display())))?;
        let sha256 = {
            use sha2::Digest;
            sha2::Sha256::digest(&bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        log::info!(
            "cheat finder: started from {} (sha256 {sha256}, {} bytes), copied to {}",
            source.display(),
            bytes.len(),
            target.display()
        );
        seeded.push(SeededFile {
            source: source.clone(),
            sha256,
            bytes: bytes.len() as u64,
            copy: target,
        });
    }
    Ok(seeded)
}

/// The Spectrum model the Fuse core emulates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FuseMachine {
    Spectrum48K,
    Spectrum128K,
}

impl FuseMachine {
    pub const ALL: [Self; 2] = [Self::Spectrum48K, Self::Spectrum128K];

    /// The core's own value text (from `fuse_libretro.so`).
    pub const fn value(self) -> &'static str {
        match self {
            Self::Spectrum48K => "Spectrum 48K",
            Self::Spectrum128K => "Spectrum 128K",
        }
    }
}

/// W7: gambatte's emulated hardware, pinned to the original Game Boy.
/// The installed core offers `Auto|GB|GBA` (read from
/// `gambatte_libretro.so`); only `GB` is allowed. Measured 2026-11-28: a
/// scratch copy of an original Game Boy game with its header Color flag set
/// ran Color hardware under `Auto` (blank screen: its palette writes had no
/// effect) and original hardware under `GB` (drawn as on a Game Boy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GambatteHwmode {
    GameBoy,
}

impl GambatteHwmode {
    pub const ALL: [Self; 1] = [Self::GameBoy];

    /// The core's own value text.
    pub const fn value(self) -> &'static str {
        match self {
            Self::GameBoy => "GB",
        }
    }
}

/// A core option the finder may set. This is the whole allowlist: each
/// option name with a fixed list of values. There is no free text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreOption {
    FuseMachine(FuseMachine),
    GambatteHwmode(GambatteHwmode),
    /// An N64 (ParaLLEl) setting, for Museum exploration sessions only.
    ParallelN64(ParallelN64),
}

/// The fixed ParaLLEl N64 settings Museum exploration may use: each is one
/// exact name and value, nothing else (no free text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParallelN64 {
    GfxAngrylion,
    RspCxd4,
    CpuDynamicRecompiler,
    /// For EmuWiz's own build check, which has no window.
    CpuCachedInterpreter,
    Screen320x240,
    AccuracyLow,
    FramerateOriginal,
    SaveTypeNone,
    SaveTypeFlash,
    Pak1Memory,
}

impl ParallelN64 {
    pub const ALL: [Self; 10] = [
        Self::GfxAngrylion,
        Self::RspCxd4,
        Self::CpuDynamicRecompiler,
        Self::CpuCachedInterpreter,
        Self::Screen320x240,
        Self::AccuracyLow,
        Self::FramerateOriginal,
        Self::SaveTypeNone,
        Self::SaveTypeFlash,
        Self::Pak1Memory,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::GfxAngrylion => "parallel-n64-gfxplugin",
            Self::RspCxd4 => "parallel-n64-rspplugin",
            Self::CpuDynamicRecompiler | Self::CpuCachedInterpreter => "parallel-n64-cpucore",
            Self::Screen320x240 => "parallel-n64-screensize",
            Self::AccuracyLow => "parallel-n64-gfxplugin-accuracy",
            Self::FramerateOriginal => "parallel-n64-framerate",
            Self::SaveTypeNone | Self::SaveTypeFlash => "parallel-n64-OverrideSaveType",
            Self::Pak1Memory => "parallel-n64-pak1",
        }
    }

    pub const fn value(self) -> &'static str {
        match self {
            Self::GfxAngrylion => "angrylion",
            Self::RspCxd4 => "cxd4",
            Self::CpuDynamicRecompiler => "dynamic_recompiler",
            Self::CpuCachedInterpreter => "cached_interpreter",
            Self::Screen320x240 => "320x240",
            Self::AccuracyLow => "low",
            Self::FramerateOriginal => "original",
            Self::SaveTypeNone => "None",
            Self::SaveTypeFlash => "Flash",
            Self::Pak1Memory => "memory",
        }
    }
}

impl CoreOption {
    pub const fn name(self) -> &'static str {
        match self {
            Self::FuseMachine(_) => "fuse_machine",
            Self::GambatteHwmode(_) => "gambatte_gb_hwmode",
            Self::ParallelN64(o) => o.name(),
        }
    }

    pub const fn value(self) -> &'static str {
        match self {
            Self::FuseMachine(m) => m.value(),
            Self::GambatteHwmode(m) => m.value(),
            Self::ParallelN64(o) => o.value(),
        }
    }

    /// The option for an exact `name` and `value` from the allowlist.
    /// Anything else (another name, another value, different case or
    /// spacing) is refused.
    pub fn from_pair(name: &str, value: &str) -> Result<Self, String> {
        match name {
            "fuse_machine" => FuseMachine::ALL
                .into_iter()
                .find(|m| m.value() == value)
                .map(Self::FuseMachine)
                .ok_or_else(|| {
                    format!(
                        "core option fuse_machine cannot be {value:?}; allowed: {}",
                        FuseMachine::ALL.map(FuseMachine::value).join(", ")
                    )
                }),
            "gambatte_gb_hwmode" => GambatteHwmode::ALL
                .into_iter()
                .find(|m| m.value() == value)
                .map(Self::GambatteHwmode)
                .ok_or_else(|| {
                    format!(
                        "core option gambatte_gb_hwmode cannot be {value:?}; allowed: {}",
                        GambatteHwmode::ALL.map(GambatteHwmode::value).join(", ")
                    )
                }),
            _ if name.starts_with("parallel-n64-") => ParallelN64::ALL
                .into_iter()
                .find(|o| o.name() == name && o.value() == value)
                .map(Self::ParallelN64)
                .ok_or_else(|| format!("core option {name}={value:?} is not on the N64 list")),
            _ => Err(format!(
                "core option {name:?} is not one the finder may set (allowed: fuse_machine, \
                 gambatte_gb_hwmode, and the fixed N64 settings of Museum exploration)"
            )),
        }
    }
}

/// The scratch core-options file: one line per option, names unique.
pub fn core_options_text(options: &[CoreOption]) -> Result<String, String> {
    let mut text = String::new();
    for (i, option) in options.iter().enumerate() {
        if options[..i].iter().any(|o| o.name() == option.name()) {
            return Err(format!("core option {} is given twice", option.name()));
        }
        text.push_str(&format!("{} = \"{}\"\n", option.name(), option.value()));
    }
    Ok(text)
}

impl FinderLaunch {
    pub const DEFAULT_QUIT_WAIT: Duration = QUIT_WAIT;
    pub const DEFAULT_TERM_WAIT: Duration = TERM_WAIT;
    pub const DEFAULT_DBUS_DAEMON: &'static str = DBUS_DAEMON;
}

/// How a session ended: RetroArch, then its private bus.
#[derive(Debug)]
pub struct SessionStop {
    pub retroarch: StopOutcome,
    /// The daemon is always stopped with its one SIGTERM, so `ForceClosed`
    /// is the normal outcome here; it is not shown to the user.
    pub bus: StopOutcome,
    pub stderr: Vec<u8>,
    /// The real config's hash, before the session and after RetroArch
    /// stopped.
    pub seed: SeedCheck,
}

/// Whether the real config (the seed) is unchanged after a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeedCheck {
    /// No seed config was given.
    NoSeed,
    /// Same SHA-256 (or still absent) before and after.
    Unchanged,
    /// The file changed while the finder ran. The finder never writes it,
    /// so something else did; this is reported, never "repaired".
    Changed,
    /// One of the two checks could not read it.
    Unreadable(String),
}

impl SeedCheck {
    /// A sentence for the closing notice, or nothing when all is well.
    pub fn notice(&self) -> Option<String> {
        match self {
            Self::NoSeed | Self::Unchanged => None,
            Self::Changed => Some(
                "Your real RetroArch settings file changed while the finder ran. The finder \
                 only reads it, so another program changed it."
                    .into(),
            ),
            Self::Unreadable(why) => Some(format!(
                "Your real RetroArch settings file could not be checked after the finder ran \
                 ({why})."
            )),
        }
    }
}

/// Largest real config used as a seed (the shared launch code's limit).
pub const SEED_LIMIT: u64 = 256 * 1024;

/// The real config, read once.
#[derive(Debug, Clone)]
pub struct SeedRead {
    /// Its text, when it can be used as a seed.
    pub text: Option<String>,
    pub outcome: SeedOutcome,
    /// The SHA-256 of exactly the bytes read (`Ok(None)`: no file), for
    /// [`SeedCheck`]; `None` when no seed config was given.
    pub hash: Option<Result<Option<[u8; 32]>, String>>,
}

fn open_seed(path: &Path) -> std::io::Result<fs::File> {
    // No-follow and non-blocking: a link is refused, a pipe is not waited on.
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
}

/// Reads the real config once, without following a link or changing it,
/// and hashes the same bytes that are parsed, so the two cannot disagree.
/// The same files are refused as by the shared launch code: a link, a
/// non-regular file, one larger than [`SEED_LIMIT`], or one that is not
/// text.
pub fn read_seed_once(path: Option<&Path>) -> SeedRead {
    use sha2::{Digest, Sha256};
    let Some(path) = path else {
        return SeedRead {
            text: None,
            outcome: SeedOutcome::NoRealConfig,
            hash: None,
        };
    };
    let unusable = |why: String, hash: Result<Option<[u8; 32]>, String>| SeedRead {
        text: None,
        outcome: SeedOutcome::Unusable { why },
        hash: Some(hash),
    };
    let file = match open_seed(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return SeedRead {
                text: None,
                outcome: SeedOutcome::NoRealConfig,
                hash: Some(Ok(None)),
            };
        }
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            let why = "real config is a symbolic link, which is not followed here";
            return unusable(why.into(), Err(why.into()));
        }
        Err(e) => {
            let why = format!("cannot inspect real config: {e}");
            return unusable(why.clone(), Err(why));
        }
    };
    match file.metadata() {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            let why = "real config is not a regular file";
            return unusable(why.into(), Err(why.into()));
        }
        Err(e) => {
            let why = format!("cannot inspect real config: {e}");
            return unusable(why.clone(), Err(why));
        }
    }
    let mut bytes = Vec::new();
    if let Err(e) = file.take(SEED_LIMIT + 1).read_to_end(&mut bytes) {
        let why = format!("real config could not be read: {e}");
        return unusable(why.clone(), Err(why));
    }
    if bytes.len() as u64 > SEED_LIMIT {
        let why = "real config is larger than the seeding limit";
        return unusable(why.into(), Err(why.into()));
    }
    let hash: [u8; 32] = Sha256::digest(&bytes).into();
    match String::from_utf8(bytes) {
        Ok(text) => SeedRead {
            text: Some(text),
            outcome: SeedOutcome::Seeded { lines: 0 },
            hash: Some(Ok(Some(hash))),
        },
        Err(_) => unusable(
            "real config could not be read as text".into(),
            Ok(Some(hash)),
        ),
    }
}

/// The SHA-256 of the real config now (after a session), read the same
/// way as [`read_seed_once`]. `None` when there is no file.
pub fn seed_fingerprint(path: &Path) -> Result<Option<[u8; 32]>, String> {
    use sha2::{Digest, Sha256};
    let mut file = match open_seed(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    let mut hash = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(Some(hash.finalize().into()))
}

/// R0 core identity (Phase 2 W1b, design rev 3 §4 R0): what the session
/// started with, re-checked before every write batch (R2.2).
///
/// - The core file's SHA-256 is recorded once, just before RetroArch starts
///   (and loads it). Every batch then re-checks the file's identity cheaply
///   ([`FileStamp`]: device, inode, size, modification and change times): a
///   replaced file has another inode, a rewritten one new times, and the
///   change time cannot be set back without root. A full re-hash on every
///   50 ms freeze tick would cost more than the tick.
/// - The generated core-options file is small and is fully re-hashed on
///   every batch. `None`: the session wrote none (so none may appear).
/// - Read without following links, like the seed: a core that is a link is
///   refused for writing (the record fails), never followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreIdentity {
    core: PathBuf,
    core_sha256: [u8; 32],
    core_stamp: FileStamp,
    options: PathBuf,
    options_sha256: Option<[u8; 32]>,
}

/// Where the session writes its generated core options, under scratch.
pub const CORE_OPTIONS_FILE: &str = "core-options/retroarch-core-options.cfg";

/// A file's identity as `stat` reports it, without following a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl FileStamp {
    fn of(path: &Path) -> Result<Self, String> {
        use std::os::unix::fs::MetadataExt;
        let m = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !m.file_type().is_file() {
            return Err(format!("{} is not a regular file", path.display()));
        }
        Ok(Self {
            dev: m.dev(),
            ino: m.ino(),
            size: m.size(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        })
    }
}

impl CoreIdentity {
    /// Records the core and options files. The core's stamp is taken before
    /// and after hashing and must agree, so the hash is of the file stamped.
    pub fn record(core: &Path, options: &Path) -> Result<Self, String> {
        let before = FileStamp::of(core)?;
        let core_sha256 =
            seed_fingerprint(core)?.ok_or_else(|| format!("{} is missing", core.display()))?;
        if FileStamp::of(core)? != before {
            return Err(format!("{} changed while it was read", core.display()));
        }
        Ok(Self {
            core: core.to_path_buf(),
            core_sha256,
            core_stamp: before,
            options: options.to_path_buf(),
            options_sha256: seed_fingerprint(options)?,
        })
    }

    pub fn core_sha256(&self) -> [u8; 32] {
        self.core_sha256
    }

    /// The core file's device and inode.
    pub fn core_dev_ino(&self) -> (u64, u64) {
        (self.core_stamp.dev, self.core_stamp.ino)
    }

    pub fn options_sha256(&self) -> Option<[u8; 32]> {
        self.options_sha256
    }
}

/// Limits of the cheap stamp check (review of W1b): a same-size rewrite in
/// place within one timestamp tick of the stamp is not seen by it (the full
/// re-hash for set-once writes and restores sees it); a FUSE or network
/// filesystem reports whatever stamps it likes. The gap between recording
/// and RetroArch loading the core is the same: a same-user process that can
/// rewrite the core can also do worse. Any error is "changed".
impl crate::cheat_finder::write::CoreCheck for CoreIdentity {
    fn core_unchanged(&self) -> bool {
        FileStamp::of(&self.core).is_ok_and(|s| s == self.core_stamp)
    }

    fn core_hash_unchanged(&self) -> bool {
        FileStamp::of(&self.core).is_ok_and(|s| s == self.core_stamp)
            && seed_fingerprint(&self.core).is_ok_and(|h| h == Some(self.core_sha256))
    }

    fn options_unchanged(&self) -> bool {
        seed_fingerprint(&self.options).is_ok_and(|h| h == self.options_sha256)
    }
}

pub(super) fn seed_check(
    path: Option<&Path>,
    before: &Option<Result<Option<[u8; 32]>, String>>,
) -> SeedCheck {
    let (Some(path), Some(before)) = (path, before) else {
        return SeedCheck::NoSeed;
    };
    // Both sides borrowed, so the error arm binds one type (&String).
    match (before, &seed_fingerprint(path)) {
        (Ok(a), Ok(b)) if a == b => SeedCheck::Unchanged,
        (Ok(_), Ok(_)) => SeedCheck::Changed,
        (Err(e), _) | (_, Err(e)) => SeedCheck::Unreadable(e.clone()),
    }
}

#[derive(Debug)]
pub enum FinderStartError {
    Scratch(String),
    Config(String),
    /// RetroArch could not be started; `bus` is how the private bus
    /// (already running) was stopped.
    Spawn {
        error: super::SpawnError,
        bus: StopOutcome,
    },
    /// The private bus could not be started.
    Bus(String),
    /// The launched core's RetroArch core information was not found or
    /// cannot be used ([`resolve_core_info`]). Found before anything is
    /// created or started.
    CoreInfo(String),
    /// The game is in a prepared-copy folder and may not be started: not a
    /// verified copy's launch file, or its ZIP changed
    /// ([`crate::recovery::prepared_media::finder_refusal`], as for Play).
    /// Found before anything is created or started.
    PreparedCopy(String),
    /// The game is a kind of file the finder does not start with this core
    /// (see [`PUAE_SINGLE_FILES`]). Found before anything is created.
    Content(String),
    /// RetroArch started but the session could not be set up; it was stopped.
    Connect {
        error: archivefs_memscan::BackendError,
        stop: StopOutcome,
        stderr: Vec<u8>,
        /// How the private bus was stopped.
        bus: StopOutcome,
    },
}

impl fmt::Display for FinderStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scratch(m) => write!(f, "scratch folder: {m}"),
            Self::Config(m) => write!(f, "finder config: {m}"),
            Self::Spawn { error, .. } => write!(f, "could not start RetroArch: {error}"),
            Self::Bus(m) => write!(f, "private D-Bus: {m}"),
            Self::CoreInfo(m) | Self::PreparedCopy(m) | Self::Content(m) => write!(f, "{m}"),
            Self::Connect { error, stop, .. } => {
                write!(
                    f,
                    "RetroArch did not set up a finder session: {error}. {}. {}",
                    stop.describe(),
                    stop.notice()
                )
            }
        }
    }
}

impl std::error::Error for FinderStartError {}

/// Folders created under the scratch root.
const SUBDIRS: [&str; 16] = [
    "saves",
    "states",
    "system",
    "cheats",
    "logs",
    "config",
    "core-options",
    "cache",
    "screenshots",
    "playlists",
    "thumbnails",
    "home",
    "content",
    "recordings",
    "downloads",
    "autoconfig",
];

/// Game formats that name other files, which the single-file copy cannot
/// bring along. Compared without regard to case.
pub const MULTI_FILE_EXTENSIONS: [&str; 6] = ["cue", "m3u", "gdi", "ccd", "toc", "mds"];

/// Refuses a game whose file lists other files (see [`MULTI_FILE_EXTENSIONS`]).
fn refuse_multi_file(content: &Path) -> Result<(), FinderStartError> {
    let ext = content
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext {
        Some(ext) if MULTI_FILE_EXTENSIONS.contains(&ext.as_str()) => {
            Err(FinderStartError::Scratch(format!(
                "{} is a multi-file game (a .{ext} file lists other files). The finder copies \
                 one file into its scratch folder, so it cannot run this game yet. Choose a \
                 single-file game instead (for example .tzx, .tap, .z80 or .sna for the \
                 Spectrum, .gb or .gbc for the Game Boy). Multi-file games are planned for \
                 Stage D.",
                content.display()
            )))
        }
        _ => Ok(()),
    }
}

/// Most bytes copied into scratch (game plus firmware) for one session.
pub const COPY_LIMIT: u64 = 1024 * 1024 * 1024;

/// Every RetroArch 1.21.0 hotkey (the `DECLARE_META_BIND` list in its
/// configuration.c, checked against the installed binary) except
/// `game_focus_toggle`, which stays on Scroll Lock as optional
/// troubleshooting. Cheat Finder owns the session: no RetroArch shortcut may
/// pause, reset, quit, load or save, rewind, open the menu or otherwise change
/// the game behind its back, and the keys (F-keys included) reach the game.
/// Each is unbound for keyboard, joypad button, axis and mouse in the
/// session's own config (owner, G4 2026-11-26). Stop uses stdin QUIT, which
/// needs no binding; the window's close control still works.
pub(super) const UNBOUND_HOTKEYS: [&str; 54] = [
    "menu_toggle",
    "exit_emulator",
    "close_content",
    "reset",
    "toggle_fast_forward",
    "hold_fast_forward",
    "toggle_slowmotion",
    "hold_slowmotion",
    "rewind",
    "pause_toggle",
    "frame_advance",
    "audio_mute",
    "volume_up",
    "volume_down",
    "load_state",
    "save_state",
    "state_slot_increase",
    "state_slot_decrease",
    "play_replay",
    "record_replay",
    "halt_replay",
    "replay_slot_increase",
    "replay_slot_decrease",
    "disk_eject_toggle",
    "disk_next",
    "disk_prev",
    "shader_toggle",
    "shader_next",
    "shader_prev",
    "cheat_toggle",
    "cheat_index_plus",
    "cheat_index_minus",
    "screenshot",
    "recording_toggle",
    "streaming_toggle",
    "turbo_fire_toggle",
    "grab_mouse_toggle",
    "toggle_fullscreen",
    "desktop_menu_toggle",
    "toggle_vrr_runloop",
    "runahead_toggle",
    "preempt_toggle",
    "fps_toggle",
    "toggle_statistics",
    "ai_service",
    "netplay_ping_toggle",
    "netplay_host_toggle",
    "netplay_game_watch",
    "netplay_player_chat",
    "netplay_fade_chat_toggle",
    "overlay_next",
    "osk_toggle",
    "send_debug_info",
    "enable_hotkey",
];

/// Quick Menu entries hidden for the same reason.
const HIDDEN_MENU_ENTRIES: [&str; 8] = [
    "quick_menu_show_save_load_state",
    "quick_menu_show_undo_save_load_state",
    "quick_menu_show_savestate_submenu",
    "quick_menu_show_cheats",
    "quick_menu_show_replay",
    "quick_menu_show_restart_content",
    "quick_menu_show_start_recording",
    "quick_menu_show_start_streaming",
];

/// Seed keys that hold credentials or account details. They are dropped
/// from the seed before it is composed, so they never reach scratch.
pub fn is_credential_key(key: &str) -> bool {
    matches!(
        key,
        "cheevos_username" | "cheevos_password" | "cheevos_token"
    ) || key.starts_with("webdav_")
        || key.ends_with("_stream_key")
        || key.ends_with("_password")
}

/// Seed settings that may come from the real config (owner, G0): the video
/// driver and window size, the audio driver, the input drivers and
/// controller autoconfiguration. With [`SEED_PLAYER_KEYS`] this is the whole
/// allowlist. Fullscreen and the monitor are not on it: the finder always
/// runs windowed, so the wizard window stays reachable (owner, G2).
pub const SEED_KEYS: [&str; 9] = [
    "video_driver",
    "video_context_driver",
    "video_fullscreen_x",
    "video_fullscreen_y",
    "video_scale",
    "audio_driver",
    "input_driver",
    "input_joypad_driver",
    "input_autodetect_enable",
];

/// Controller settings for players 1 to [`SEED_PLAYERS`]: the pad each
/// player uses and the game buttons and sticks. Hotkeys are not player
/// settings, so none can come from the seed (the finder unbinds them).
pub const SEED_PLAYER_KEYS: [&str; 26] = [
    "joypad_index",
    "analog_dpad_mode",
    "b",
    "y",
    "select",
    "start",
    "up",
    "down",
    "left",
    "right",
    "a",
    "x",
    "l",
    "r",
    "l2",
    "r2",
    "l3",
    "r3",
    "l_x_plus",
    "l_x_minus",
    "l_y_plus",
    "l_y_minus",
    "r_x_plus",
    "r_x_minus",
    "r_y_plus",
    "r_y_minus",
];

pub const SEED_PLAYERS: u32 = 4;

/// The suffixes a button may carry: key, pad button, pad axis, mouse.
const BIND_SUFFIXES: [&str; 4] = ["", "_btn", "_axis", "_mbtn"];

/// True only for a setting on the seed allowlist.
pub fn is_seed_key(key: &str) -> bool {
    if SEED_KEYS.contains(&key) {
        return true;
    }
    let Some(rest) = key.strip_prefix("input_player") else {
        return false;
    };
    let Some((player, setting)) = rest.split_once('_') else {
        return false;
    };
    let player_ok = player
        .parse::<u32>()
        .is_ok_and(|p| (1..=SEED_PLAYERS).contains(&p) && player == p.to_string());
    player_ok
        && (setting == "joypad_index"
            || setting == "analog_dpad_mode"
            || SEED_PLAYER_KEYS[2..].iter().any(|button| {
                BIND_SUFFIXES
                    .iter()
                    .any(|suffix| setting == format!("{button}{suffix}"))
            }))
}

/// A plain seed value: quoted, short, and only letters, digits and
/// `_ + - .` (driver names, numbers, key names, pad binds such as
/// `h0up` or `+1`). Never a path, a URL or a list.
fn is_plain_seed_value(value: &str) -> bool {
    let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return false;
    };
    inner.len() <= 32
        && inner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-' | b'.'))
}

/// How the seed was filtered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SeedFilter {
    pub kept: usize,
    pub dropped: usize,
}

/// Only the allowlisted settings with plain values, one line each (the
/// last one wins, as in RetroArch), sorted. Everything else is dropped.
pub fn allowlisted_seed(seed: &str) -> (String, SeedFilter) {
    let mut kept = std::collections::BTreeMap::new();
    let mut filter = SeedFilter::default();
    for line in seed.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            filter.dropped += 1;
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if is_seed_key(key) && !is_credential_key(key) && is_plain_seed_value(value) {
            kept.insert(key.to_string(), value.to_string());
        } else {
            filter.dropped += 1;
        }
    }
    filter.kept = kept.len();
    let text = kept
        .into_iter()
        .map(|(key, value)| format!("{key} = {value}\n"))
        .collect();
    (text, filter)
}

fn quoted(path: &Path) -> Result<String, String> {
    let text = path
        .to_str()
        .ok_or_else(|| format!("{} is not valid text", path.display()))?;
    if text.contains('"') || text.contains('\n') {
        return Err(format!("{text} cannot be written into a config value"));
    }
    Ok(format!("\"{text}\""))
}

/// Where RetroArch looks for core information files when nothing more
/// specific is found, in this order (Debian/Ubuntu, Arch and Fedora
/// packages; local builds).
pub const SYSTEM_CORE_INFO_DIRS: [&str; 2] =
    ["/usr/share/libretro/info", "/usr/local/share/libretro/info"];

/// Most bytes read from a core information file.
const CORE_INFO_LIMIT: u64 = 64 * 1024;

/// The folders RetroArch is given so that it knows the launched core.
///
/// RetroArch 1.21.0 answers `GET_STATUS` from its list of known cores,
/// built from `libretro_directory` (core files) and `libretro_info_path`
/// (their `.info` files). When the launched core is not in that list it
/// crashes (SIGSEGV, NULL read) on the finder's first `GET_STATUS`
/// (practical acceptance, 2026-11-26: both keys are needed; either alone
/// still crashes). Both folders are only read: `core_info_cache_enable`
/// stays off, so no cache file is written into them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreInfo {
    /// The launched core's own folder.
    pub cores_dir: PathBuf,
    /// A folder holding `<core stem>.info` with a non-empty `systemid`.
    pub info_dir: PathBuf,
}

/// The seed's own `libretro_info_path`, when it is an absolute path or
/// starts with `~/` and `home` is known. Read from the raw seed text, so
/// the allowlist does not need to pass it.
fn seed_info_path(seed: Option<&str>, home: Option<&Path>) -> Option<PathBuf> {
    seed_folder(seed, "libretro_info_path", home)
}

/// The system folder of the RetroArch `config` belongs to: the one it names,
/// or the folder beside it, RetroArch's own default.
pub fn system_folder(config: &Path, home: Option<&Path>) -> Option<PathBuf> {
    let seed = read_seed_once(Some(config)).text;
    seed_folder(seed.as_deref(), "system_directory", home)
        .or_else(|| Some(config.parent()?.join("system")))
}

fn seed_folder(seed: Option<&str>, key: &str, home: Option<&Path>) -> Option<PathBuf> {
    let value = seed?
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim().trim_matches('"').to_string())
        .next_back()?;
    if let Some(rest) = value.strip_prefix("~/") {
        return home.filter(|h| h.is_absolute()).map(|h| h.join(rest));
    }
    let path = PathBuf::from(value);
    path.is_absolute().then_some(path)
}

/// The `<prefix>/share/libretro/info` folder that matches a core folder
/// `<prefix>/lib[64]/[<triplet>/]libretro`.
fn info_dir_for_layout(cores_dir: &Path) -> Option<PathBuf> {
    if cores_dir.file_name()? != "libretro" {
        return None;
    }
    let mut up = cores_dir.parent()?;
    if !matches!(up.file_name()?.to_str()?, "lib" | "lib64") {
        up = up.parent()?;
        if !matches!(up.file_name()?.to_str()?, "lib" | "lib64") {
            return None;
        }
    }
    Some(up.parent()?.join("share/libretro/info"))
}

/// `Ok(())` when `dir/<stem>.info` is a regular file of at most 64 KiB
/// with a non-empty `systemid`; otherwise why not.
fn check_info_file(dir: &Path, stem: &str) -> Result<(), String> {
    let path = dir.join(format!("{stem}.info"));
    // Non-blocking, so a pipe in its place is never waited on.
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > CORE_INFO_LIMIT {
        return Err(format!("{} is larger than 64 KiB", path.display()));
    }
    let mut text = String::new();
    file.take(CORE_INFO_LIMIT)
        .read_to_string(&mut text)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let has_system_id = text.lines().any(|l| {
        l.split_once('=').is_some_and(|(k, v)| {
            k.trim() == "systemid" && !v.trim().trim_matches('"').trim().is_empty()
        })
    });
    if has_system_id {
        Ok(())
    } else {
        Err(format!("{} has no systemid", path.display()))
    }
}

/// Finds the launched core's information file. Tried in order, first
/// usable one wins:
/// 1. the seed's own `libretro_info_path` (the user's RetroArch setting);
/// 2. the core's own folder (portable and Online Updater layouts);
/// 3. `<prefix>/share/libretro/info` for a core in `<prefix>/lib…/libretro`;
/// 4. each of `system_dirs`.
///
/// Only reads. A refusal names every folder tried and what to do.
pub fn resolve_core_info_in(
    core: &Path,
    seed: Option<&str>,
    home: Option<&Path>,
    system_dirs: &[&Path],
) -> Result<CoreInfo, String> {
    let name = core
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (Some(cores_dir), Some(stem)) = (
        core.parent().filter(|p| p.is_absolute()),
        core.file_stem().and_then(|s| s.to_str()),
    ) else {
        return Err(format!(
            "The core {} is not an absolute path to a core file. Nothing was started.",
            core.display()
        ));
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    candidates.extend(seed_info_path(seed, home));
    candidates.push(cores_dir.to_path_buf());
    candidates.extend(info_dir_for_layout(cores_dir));
    candidates.extend(system_dirs.iter().map(|d| d.to_path_buf()));
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut tried: Vec<String> = Vec::new();
    for dir in candidates {
        if seen.contains(&dir) {
            continue;
        }
        seen.push(dir.clone());
        match check_info_file(&dir, stem) {
            Ok(()) => {
                return Ok(CoreInfo {
                    cores_dir: cores_dir.to_path_buf(),
                    info_dir: dir,
                });
            }
            Err(why) => tried.push(format!("{}: {why}", dir.display())),
        }
    }
    Err(format!(
        "The finder cannot start {name}: RetroArch's core information file {stem}.info was not \
         found. RetroArch needs it to report on the running game, and without it RetroArch \
         crashes when the finder connects. Install your system's libretro core-info package \
         (on Debian and Ubuntu: libretro-core-info), or set RetroArch's Core Info directory \
         (Settings > Directory) to the folder that has {stem}.info, then try again. Nothing was \
         started. Looked in: {}.",
        tried.join("; ")
    ))
}

/// [`resolve_core_info_in`] with [`SYSTEM_CORE_INFO_DIRS`].
pub fn resolve_core_info(
    core: &Path,
    seed: Option<&str>,
    home: Option<&Path>,
) -> Result<CoreInfo, String> {
    let system: Vec<&Path> = SYSTEM_CORE_INFO_DIRS.iter().map(Path::new).collect();
    resolve_core_info_in(core, seed, home, &system)
}

/// The config lines for [`CoreInfo`]. Written with the finder's own keys.
pub fn core_info_config(info: &CoreInfo) -> Result<String, String> {
    // RetroArch reads these folders as given; a trailing slash as it writes.
    let slash = |p: &Path| -> Result<String, String> {
        // Only an absolute path with no control characters is written.
        if !p.is_absolute() || p.to_string_lossy().chars().any(char::is_control) {
            return Err(format!(
                "{} cannot be written into a config value",
                p.display()
            ));
        }
        let q = quoted(p)?;
        Ok(if q.ends_with("/\"") {
            q
        } else {
            format!("{}/\"", &q[..q.len() - 1])
        })
    };
    Ok(format!(
        "libretro_directory = {}\nlibretro_info_path = {}\n",
        slash(&info.cores_dir)?,
        slash(&info.info_dir)?
    ))
}

/// The keys the finder owns. Written last, so they override the seed.
pub fn generated_config(scratch: &Path, system: &Path) -> Result<String, String> {
    let dir = |name: &str| quoted(&scratch.join(name));
    let lines = vec![
        ("config_save_on_exit", "\"false\"".to_string()),
        // One stdin QUIT must be enough (default needs two within 3 s).
        ("quit_press_twice", "\"false\"".into()),
        ("cloud_sync_enable", "\"false\"".into()),
        ("ai_service_enable", "\"false\"".into()),
        ("menu_show_online_updater", "\"false\"".into()),
        ("netplay_nat_traversal", "\"false\"".into()),
        ("netplay_use_mitm_server", "\"false\"".into()),
        ("core_info_cache_enable", "\"false\"".into()),
        ("rewind_enable", "\"false\"".into()),
        // Use core_options_path (scratch) for core options; with this off,
        // RetroArch reads and writes per-core option files instead.
        ("global_core_options", "\"true\"".into()),
        // Hidden frames with in-memory save/restore: never under the finder.
        ("run_ahead_enabled", "\"false\"".into()),
        ("preemptive_frames_enable", "\"false\"".into()),
        // Hide the Netplay main-menu entry and the Network settings page.
        ("content_show_netplay", "\"false\"".into()),
        ("settings_show_network", "\"false\"".into()),
        ("stdin_cmd_enable", "\"true\"".into()),
        // Stage A: memory registrations are INFO lines; a seed at warning
        // level or above would hide them and every session would refuse.
        ("frontend_log_level", "\"1\"".into()),
        // Always windowed, so the wizard window stays reachable (owner, G2).
        ("video_fullscreen", "\"false\"".into()),
        ("video_windowed_fullscreen", "\"false\"".into()),
        // Automatic Game Focus "detect" (2), in this scratch config only (owner,
        // G4 2026-11-26): focus turns on only for a core that asks for the
        // keyboard. Measured in G4: Spectrum (Fuse) and Game Boy (gambatte) keys
        // work with mode 2, and the mouse and window switching stay free without
        // Scroll Lock; mode 1 trapped the mouse and blocked Game Boy keys.
        // Scroll Lock is offered only as optional troubleshooting.
        ("input_auto_game_focus", "\"2\"".into()),
        // Controllers: only the filtered scratch copies of the user's profiles
        // (no RetroArch actions on controller buttons; see `profiles`), and no
        // menu or quit button combinations (owner, G4 2026-11-26).
        ("joypad_autoconfig_dir", dir("autoconfig")?),
        ("input_menu_toggle_gamepad_combo", "\"0\"".into()),
        ("input_quit_gamepad_combo", "\"0\"".into()),
        ("network_cmd_enable", "\"false\"".into()),
        ("network_remote_enable", "\"false\"".into()),
        ("netplay_public_announce", "\"false\"".into()),
        ("netplay_start_as_spectator", "\"false\"".into()),
        ("cheevos_enable", "\"false\"".into()),
        ("discord_allow", "\"false\"".into()),
        ("network_on_demand_thumbnails", "\"false\"".into()),
        ("menu_show_core_updater", "\"false\"".into()),
        ("auto_overrides_enable", "\"false\"".into()),
        ("auto_remaps_enable", "\"false\"".into()),
        ("game_specific_options", "\"false\"".into()),
        ("pause_nonactive", "\"false\"".into()),
        // An on-screen overlay can carry a menu button (O4, rev 3 R0).
        ("input_overlay_enable", "\"false\"".into()),
        // O4 defence in depth (W1b review): no desktop companion UI, settings
        // locked, and the mouse does nothing in a menu.
        ("ui_companion_enable", "\"false\"".into()),
        ("ui_companion_start_on_boot", "\"false\"".into()),
        ("kiosk_mode_enable", "\"true\"".into()),
        ("menu_mouse_enable", "\"false\"".into()),
        ("menu_pointer_enable", "\"false\"".into()),
        ("savestate_auto_save", "\"false\"".into()),
        ("savestate_auto_load", "\"false\"".into()),
        ("savestate_auto_index", "\"false\"".into()),
        // W4 §7: the slot is fixed and its file name exact (measured:
        // `<scratch>/states/<content stem>.state`).
        ("state_slot", "\"0\"".into()),
        ("sort_savestates_enable", "\"false\"".into()),
        ("sort_savestates_by_content_enable", "\"false\"".into()),
        ("savestate_thumbnail_enable", "\"false\"".into()),
        ("autosave_interval", "\"0\"".into()),
        ("savefiles_in_content_dir", "\"false\"".into()),
        ("savestates_in_content_dir", "\"false\"".into()),
        ("systemfiles_in_content_dir", "\"false\"".into()),
        ("screenshots_in_content_dir", "\"false\"".into()),
        ("apply_cheats_after_load", "\"false\"".into()),
        ("history_list_enable", "\"false\"".into()),
        ("content_runtime_log", "\"false\"".into()),
        ("content_runtime_log_aggregate", "\"false\"".into()),
        ("log_to_file", "\"true\"".into()),
        // RetroArch's own log is written only with this on; it is kept as
        // a diagnostic when a session fails (see the finder).
        ("log_verbosity", "\"true\"".into()),
        ("savefile_directory", dir("saves")?),
        ("savestate_directory", dir("states")?),
        ("system_directory", quoted(system)?),
        ("cheat_database_path", dir("cheats")?),
        ("log_dir", dir("logs")?),
        ("rgui_config_directory", dir("config")?),
        ("input_remapping_directory", dir("config")?),
        (
            "core_options_path",
            quoted(&scratch.join(CORE_OPTIONS_FILE))?,
        ),
        ("cache_directory", dir("cache")?),
        ("screenshot_directory", dir("screenshots")?),
        ("playlist_directory", dir("playlists")?),
        ("thumbnails_directory", dir("thumbnails")?),
        ("core_assets_directory", dir("downloads")?),
        ("runtime_log_directory", dir("logs")?),
        ("recording_output_directory", dir("recordings")?),
        ("recording_config_directory", dir("config")?),
        (
            "content_favorites_path",
            quoted(&scratch.join("playlists/content_favorites.lpl"))?,
        ),
        (
            "content_history_path",
            quoted(&scratch.join("playlists/content_history.lpl"))?,
        ),
        (
            "content_image_history_path",
            quoted(&scratch.join("playlists/content_image_history.lpl"))?,
        ),
        (
            "content_music_history_path",
            quoted(&scratch.join("playlists/content_music_history.lpl"))?,
        ),
        (
            "content_video_history_path",
            quoted(&scratch.join("playlists/content_video_history.lpl"))?,
        ),
    ];
    let mut lines: Vec<(String, String)> =
        lines.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    for hotkey in UNBOUND_HOTKEYS {
        for suffix in ["", "_btn", "_axis", "_mbtn"] {
            lines.push((format!("input_{hotkey}{suffix}"), "\"nul\"".into()));
        }
    }
    for entry in HIDDEN_MENU_ENTRIES {
        lines.push((entry.to_string(), "\"false\"".into()));
    }
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(lines
        .into_iter()
        .map(|(k, v)| format!("{k} = {v}\n"))
        .collect())
}

/// Stage A: RetroArch's log goes to standard error, where it is read live
/// ([`super::registrations`]), and not to a file. With a file the lines that
/// report memory would not be seen, and the session would be refused.
fn with_live_log(generated: &str) -> String {
    generated.replace("log_to_file = \"true\"\n", "log_to_file = \"false\"\n")
}

/// An input driver that reads the terminal takes stdin, which RetroArch
/// then refuses to use for commands.
fn seed_grabs_stdin(seed: &str) -> bool {
    seed.lines().any(|l| {
        l.split_once('=').is_some_and(|(k, v)| {
            k.trim() == "input_driver" && v.trim().trim_matches('"') == "linuxraw"
        })
    })
}

/// Copies `source` (only read) to `dir/<its file name>`; refuses non-files,
/// two sources with one name, and anything past the session's copy budget.
fn copy_in(source: &Path, dir: &Path, budget: &mut u64) -> Result<PathBuf, FinderStartError> {
    let meta = fs::metadata(source)
        .map_err(|e| FinderStartError::Scratch(format!("{}: {e}", source.display())))?;
    if !meta.is_file() {
        return Err(FinderStartError::Scratch(format!(
            "{} is not a file",
            source.display()
        )));
    }
    if meta.len() > *budget {
        return Err(FinderStartError::Scratch(format!(
            "copying {} would pass the {COPY_LIMIT} byte limit",
            source.display()
        )));
    }
    let name = source
        .file_name()
        .ok_or_else(|| FinderStartError::Scratch(format!("{} has no name", source.display())))?;
    let target = dir.join(name);
    if target.exists() {
        return Err(FinderStartError::Scratch(format!(
            "two files named {} would share one scratch copy",
            target.display()
        )));
    }
    let copied = fs::copy(source, &target)
        .map_err(|e| FinderStartError::Scratch(format!("copy {}: {e}", source.display())))?;
    *budget = budget.saturating_sub(copied);
    Ok(target)
}

fn check_scratch(scratch: &Path) -> Result<(), FinderStartError> {
    let meta = fs::symlink_metadata(scratch)
        .map_err(|e| FinderStartError::Scratch(format!("{}: {e}", scratch.display())))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(FinderStartError::Scratch(format!(
            "{} is not a real directory",
            scratch.display()
        )));
    }
    if !scratch.is_absolute() {
        return Err(FinderStartError::Scratch(
            "the path must be absolute".into(),
        ));
    }
    let empty = fs::read_dir(scratch)
        .map_err(|e| FinderStartError::Scratch(e.to_string()))?
        .next()
        .is_none();
    if !empty {
        return Err(FinderStartError::Scratch(format!(
            "{} must be empty: a session never reuses scratch data",
            scratch.display()
        )));
    }
    Ok(())
}

/// The only games the PUAE core is started with: single disk images. It also
/// opens files that can name others by their full path (a `.uae` setup), or
/// can hold such a file (archives). Compared without regard to case.
pub const PUAE_SINGLE_FILES: [&str; 10] = [
    "adf", "adz", "dms", "fdi", "ipf", "hdf", "hdz", "iso", "chd", "nrg",
];

/// Refuses, for PUAE, a game that is not on [`PUAE_SINGLE_FILES`]. `core` is
/// the real core file: `puae_libretro.so`, or a versioned
/// `puae_libretro.so.<digits>`.
fn refuse_puae_reference(core: &Path, content: &Path) -> Result<(), FinderStartError> {
    let is_puae = core
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("puae_libretro."));
    let single = content
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|ext| PUAE_SINGLE_FILES.contains(&ext.as_str()));
    if is_puae && !single {
        return Err(FinderStartError::Content(format!(
            "{} can refer to other files, so Cheat Finder does not start it. Choose a single \
             Amiga disk image instead (for example .adf or .iso).",
            content.display()
        )));
    }
    Ok(())
}

/// The config file and argv the session will use. Nothing is started.
pub fn prepare(
    launch: &FinderLaunch,
) -> Result<(PathBuf, Vec<OsString>, SeedOutcome), FinderStartError> {
    prepare_seeded(launch, read_seed_once(launch.seed_config.as_deref()))
        .map(|(config, args, outcome, _)| (config, args, outcome))
}

/// The core options for this content, the session's own copy. A Game Boy
/// Color game keeps the core's own choice of hardware, as without this
/// profile's pin. It is never changed ([`content_is_original_game_boy`]), and
/// the profile's memory map refuses it today (measured: gambatte reports
/// 0x0000-0x11fff). Everything else keeps every option, also when the header
/// cannot be read.
fn options_for_content(options: &[CoreOption], content: &Path) -> Vec<CoreOption> {
    let mut header = [0u8; 0x150];
    let color = fs::File::open(content)
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut header))
        .is_ok()
        && content_is_game_boy_color(&header);
    options
        .iter()
        .copied()
        .filter(|o| !(color && matches!(o, CoreOption::GambatteHwmode(_))))
        .collect()
}

/// [`prepare`] with the real config already read once.
/// The core file RetroArch loads: the player's own (read only), or the copy
/// in scratch that the Flatpak's sandbox can see.
fn core_to_run(launch: &FinderLaunch) -> PathBuf {
    match (
        FlatpakRetroArch::of(&launch.program),
        launch.core.file_name(),
    ) {
        (Some(_), Some(name)) => launch.scratch.join(super::flatpak::CORE_DIR).join(name),
        _ => launch.core.clone(),
    }
}

fn prepare_seeded(
    launch: &FinderLaunch,
    seed_read: SeedRead,
) -> Result<(PathBuf, Vec<OsString>, SeedOutcome, Vec<SeededFile>), FinderStartError> {
    check_scratch(&launch.scratch)?;
    // Before anything is created in scratch.
    refuse_multi_file(&launch.content)?;
    refuse_puae_reference(&launch.core, &launch.content)?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let flatpak = FlatpakRetroArch::of(&launch.program);
    let mut core_info = match &flatpak {
        // Its settings name folders inside the sandbox; its files are here.
        Some(app) => resolve_core_info_in(&launch.core, None, None, &[&app.info_dir()]),
        None => resolve_core_info(&launch.core, seed_read.text.as_deref(), home.as_deref()),
    }
    .map_err(FinderStartError::CoreInfo)?;
    log::info!(
        "cheat finder: core folder {}, core info folder {}",
        core_info.cores_dir.display(),
        core_info.info_dir.display()
    );
    for sub in SUBDIRS {
        fs::create_dir(launch.scratch.join(sub))
            .map_err(|e| FinderStartError::Scratch(format!("{sub}: {e}")))?;
    }
    let core = core_to_run(launch);
    if flatpak.is_some() {
        let folder = launch.scratch.join(super::flatpak::CORE_DIR);
        fs::create_dir(&folder)
            .map_err(|e| FinderStartError::Scratch(format!("{}: {e}", folder.display())))?;
        let mut budget = COPY_LIMIT;
        copy_in(&launch.core, &folder, &mut budget)?;
        if let Some(stem) = launch.core.file_stem() {
            let info = Path::new(stem).with_extension("info");
            copy_in(&core_info.info_dir.join(info), &folder, &mut budget)?;
        }
        core_info = CoreInfo {
            cores_dir: folder.clone(),
            info_dir: folder,
        };
    }
    // Controller profiles, filtered (read-only on the originals). A failure
    // leaves the controller unmapped, never a RetroArch action on a button.
    let profiles_from = super::profiles::profile_source(seed_read.text.as_deref(), home.as_deref());
    match profiles_from.as_deref().map(|from| {
        super::profiles::copy_filtered_profiles(from, &launch.scratch.join("autoconfig"))
    }) {
        Some(Ok(copy)) => log::info!(
            "cheat finder: controller profiles copied {} (filtered, {} lines dropped), skipped {}",
            copy.files,
            copy.dropped_lines,
            copy.skipped
        ),
        Some(Err(e)) => log::warn!("cheat finder: controller profiles not fully copied: {e}"),
        None => log::info!("cheat finder: no controller profile folder known"),
    }
    let mut budget = COPY_LIMIT;
    let content = copy_in(
        &launch.content,
        &launch.scratch.join("content"),
        &mut budget,
    )?;
    if let Some(code) = &launch.start_code {
        let folder = launch.scratch.join("cheats").join(code.core_name);
        let name = Path::new(launch.content.file_stem().unwrap_or_default()).with_extension("cht");
        fs::create_dir(&folder)
            .and_then(|()| {
                fs::write(
                    folder.join(name),
                    format!(
                        "cheats = 1\ncheat0_desc = \"check\"\ncheat0_code = \"{}\"\n\
                         cheat0_enable = true\ncheat0_handler = 0\n",
                        code.code
                    ),
                )
            })
            .map_err(|e| FinderStartError::Scratch(format!("{}: {e}", folder.display())))?;
    }
    for file in &launch.firmware {
        copy_in(file, &launch.scratch.join("system"), &mut budget)?;
    }
    let seeded = match &launch.progress {
        Some(progress) => seed_progress(progress, &launch.scratch, &content)?,
        None => Vec::new(),
    };
    let SeedRead {
        text: seed,
        outcome,
        ..
    } = seed_read;
    let seed = seed.map(|s| {
        let (text, filter) = allowlisted_seed(&s);
        log::info!(
            "cheat finder: seed settings kept {} (allowlist), dropped {}",
            filter.kept,
            filter.dropped
        );
        text
    });
    if seed.as_deref().is_some_and(seed_grabs_stdin) {
        return Err(FinderStartError::Config(
            "the seeded input driver (linuxraw) takes stdin; the finder cannot talk to RetroArch"
                .into(),
        ));
    }
    let system = launch.scratch.join("system");
    let mut generated =
        generated_config(&launch.scratch, &system).map_err(FinderStartError::Config)?;
    if matches!(launch.progress, Some(FinderProgress::State(_))) {
        // The one change for a chosen state: RetroArch loads it as the game
        // starts, so no menu is ever needed.
        const OFF: &str = "savestate_auto_load = \"false\"";
        if generated.lines().filter(|l| *l == OFF).count() != 1 {
            return Err(FinderStartError::Config(
                "the finder's settings do not name the state auto-load once".into(),
            ));
        }
        generated = generated
            .lines()
            .map(|l| {
                if l == OFF {
                    "savestate_auto_load = \"true\"\n".to_string()
                } else {
                    format!("{l}\n")
                }
            })
            .collect();
    }
    generated.push_str(&core_info_config(&core_info).map_err(FinderStartError::Config)?);
    let live_log = launch.options.core_ram.is_some();
    if live_log {
        generated = with_live_log(&generated);
    }
    let (text, kept) = compose_base_config(seed.as_deref(), &generated);
    let outcome = match outcome {
        SeedOutcome::Seeded { .. } => SeedOutcome::Seeded { lines: kept },
        other => other,
    };
    let config = launch.scratch.join("config/retroarch.cfg");
    fs::write(&config, text).map_err(|e| FinderStartError::Config(e.to_string()))?;
    let options = core_options_text(&options_for_content(&launch.core_options, &content))
        .map_err(FinderStartError::Config)?;
    if !options.is_empty() {
        let path = launch.scratch.join(CORE_OPTIONS_FILE);
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, options.as_bytes()))
            .map_err(|e| FinderStartError::Config(format!("{}: {e}", path.display())))?;
    }
    let mut args = launch.program_args.clone();
    if live_log {
        args.push(OsString::from("--verbose"));
    }
    args.extend([
        OsString::from("--config"),
        config.clone().into_os_string(),
        OsString::from("-L"),
        core.into_os_string(),
        content.into_os_string(),
    ]);
    Ok((config, args, outcome, seeded))
}

pub struct FinderSession {
    // Field order is drop order: RetroArch is stopped before its bus.
    child: FinderChild,
    bus: Option<PrivateBus>,
    backend: RetroArchStdinBackend,
    quit_wait: Duration,
    term_wait: Duration,
    seed: SeedOutcome,
    seed_path: Option<PathBuf>,
    /// The seed's SHA-256 before the session started.
    seed_before: Option<Result<Option<[u8; 32]>, String>>,
    /// R0: the core and options files as RetroArch was started with them.
    /// `Err`: they could not be recorded, so the session can never write.
    core_identity: Result<CoreIdentity, String>,
    /// W1c: what writes are bound to ([`Self::write_binding`]); `None`:
    /// nothing can be written.
    write_bound: Option<WriteBinding>,
    /// The session's own copy of the content (`scratch/content/<name>`),
    /// read at binding only.
    content_copy: Option<PathBuf>,
    /// W1c, R3/O1: the session's own write lock; closed for good by any
    /// failed batch or binding.
    write_lock: WriteLock,
    /// W3: the values this session holds (freezes). Owned here, so a tick
    /// can write only an entry the session itself holds (delta review B3).
    held: Vec<Held>,
    /// The player's progress this session started from (evidence only).
    progress: Vec<SeededFile>,
    /// Which programs values may be changed with ([`super::build_check`]).
    trust: Trust,
}

/// W3: a value the session holds, written again on every freeze tick
/// (design rev 3 §5.1-5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    pub address: u32,
    pub value: Value,
}

fn spans_of(held: &[Held]) -> Vec<ActiveEntry> {
    held.iter()
        .map(|h| ActiveEntry {
            span: Span::of(h.address, h.value.width()),
        })
        .collect()
}

/// One freeze tick over `held`: each held value is written again as the
/// session's own freeze tick, in the machine's `byte_order` (the session's,
/// never assumed), with every held place listed as active. Stops at the
/// first write that is not clean; the `bool` is false then, and the caller
/// releases every hold. `write` is [`FinderSession`]'s write path (tests
/// pass the same CORE_RAM write over a mock).
pub(crate) fn tick_held(
    held: &[Held],
    session: &str,
    byte_order: Option<Order>,
    mut write: impl FnMut(&WriteRequest, Option<Order>, &[ActiveEntry]) -> WriteOutcome,
) -> (Vec<(Held, WriteOutcome)>, bool) {
    let active = spans_of(held);
    let mut out = Vec::new();
    for h in held {
        let req = WriteRequest {
            session: session.to_string(),
            address: h.address,
            value: h.value,
            kind: WriteKind::FreezeTick,
        };
        let o = write(&req, byte_order, &active);
        let clean = matches!(o, WriteOutcome::Written(_));
        out.push((*h, o));
        if !clean {
            return (out, false);
        }
    }
    (out, true)
}

/// The session's write binding: private, set once by the session itself.
#[derive(Debug)]
struct WriteBinding {
    identity: SessionIdentity,
    canary: Canary,
    profile_id: String,
    /// The machine fact checked before every write: Spectrum 48K the RAM
    /// fact (may differ later only when the content copy fixed a 48K
    /// machine, [`content_fixes_48k`]); Game Boy the session copy's
    /// cartridge header (W7; must always match).
    fact: MachineFact,
    /// Stage A: set for a core reached through the CORE_RAM commands; the
    /// canary and fact above are then empty and never used.
    ram: Option<RamBinding>,
    /// Game Boy: work RAM bank 1 was discovered as the measured descriptor
    /// ([`game_boy_wram1_mapped`]), so it may be written.
    wram1: bool,
}

/// Stage A: what a CORE_RAM session is bound to besides the game.
#[derive(Debug)]
struct RamBinding {
    live: LiveProcess,
    /// A change has arrived and was read back.
    proved: bool,
}

impl FinderSession {
    pub fn start(launch: FinderLaunch) -> Result<Self, FinderStartError> {
        if let Some(why) = crate::recovery::prepared_media::finder_refusal(&launch.content) {
            return Err(FinderStartError::PreparedCopy(why));
        }
        // Read once, before anything runs: the hash is of what is parsed.
        let seed_read = read_seed_once(launch.seed_config.as_deref());
        let seed_before = seed_read.hash.clone();
        let (_config, args, seed, progress) = prepare_seeded(&launch, seed_read)?;
        let runtime = launch
            .environment
            .xdg_runtime_dir
            .as_deref()
            .map(Path::new)
            .ok_or_else(|| {
                FinderStartError::Bus(
                    "XDG_RUNTIME_DIR is not set, so the finder has no short, private folder for \
                     its D-Bus socket and cannot start RetroArch safely. Start the finder from a \
                     normal desktop login (where XDG_RUNTIME_DIR is /run/user/<your uid>), or set \
                     XDG_RUNTIME_DIR to a folder you own with mode 0700."
                        .into(),
                )
            })?;
        let bus = PrivateBus::start(&launch.dbus_daemon, &launch.scratch, runtime)
            .map_err(FinderStartError::Bus)?;
        let mut env = launch
            .environment
            .pairs(&launch.scratch.join("home"), bus.address());
        let (mut program, mut args) = (launch.program.clone(), args);
        if let Some(app) = FlatpakRetroArch::of(&launch.program) {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let shown = &launch.environment;
            let plan = app
                .plan(
                    &launch.scratch,
                    args,
                    &shown.path,
                    home.as_deref(),
                    shown.display.is_some() || shown.wayland_display.is_some(),
                )
                .and_then(|plan| {
                    env.extend(plan.environment.iter().cloned());
                    FlatpakRetroArch::prove(&plan, &env, &launch.scratch).map(|()| plan)
                })
                .map_err(FinderStartError::Config)?;
            (program, args) = (plan.program, plan.arguments);
        }
        // R0: recorded just before RetroArch starts and loads the core. A
        // failure does not stop a read-only session; it only means this
        // session can never write (logged once).
        let core_identity = CoreIdentity::record(
            &core_to_run(&launch),
            &launch.scratch.join(CORE_OPTIONS_FILE),
        );
        if let Err(why) = &core_identity {
            log::info!("cheat finder: core identity not recorded, no writes: {why}");
        }
        let (mut child, stdin, stdout) = match FinderChild::spawn(&program, &args, &env) {
            Ok(spawned) => spawned,
            Err(error) => {
                let bus = bus.stop();
                log::info!("cheat finder: private bus stopped: {bus:?}");
                return Err(FinderStartError::Spawn { error, bus });
            }
        };
        let link = Link::new_bounded(
            super::link::BoundedPipe::new(stdin, super::link::BATCH_TIMEOUT),
            stdout,
        );
        match RetroArchStdinBackend::connect_with_log(link, launch.options, child.log()) {
            Ok(backend) => Ok(Self {
                child,
                bus: Some(bus),
                backend,
                quit_wait: launch.quit_wait,
                term_wait: launch.term_wait,
                seed,
                seed_path: launch.seed_config.clone(),
                seed_before,
                core_identity,
                write_bound: None,
                write_lock: WriteLock::Open,
                held: Vec::new(),
                content_copy: launch
                    .content
                    .file_name()
                    .map(|n| launch.scratch.join("content").join(n)),
                progress,
                trust: Trust::default(),
            }),
            Err(error) => {
                // The link (and its stdin) is gone; stop without QUIT. Wait
                // `quit_wait` first: a RetroArch whose output closed is
                // usually already ending (a crash still writing its core
                // dump), and must not get the finder's SIGTERM.
                let stop = child.stop(None, launch.quit_wait, launch.term_wait);
                let stderr = child.take_stderr();
                let bus_stop = bus.stop();
                log::info!("cheat finder: private bus stopped: {bus_stop:?}");
                Err(FinderStartError::Connect {
                    error,
                    stop,
                    stderr,
                    bus: bus_stop,
                })
            }
        }
    }

    /// The player's files this session started from; empty for a new game.
    pub fn started_from(&self) -> &[SeededFile] {
        &self.progress
    }

    pub fn backend(&mut self) -> &mut RetroArchStdinBackend {
        &mut self.backend
    }

    /// R0 core identity, or why it could not be recorded (no writes then).
    pub fn core_identity(&self) -> Result<&CoreIdentity, &str> {
        self.core_identity.as_ref().map_err(String::as_str)
    }

    /// Phase 2 W1c, R0: binds this session's writes, once, before any
    /// write. Reads (never writes): the game's identity from GET_STATUS (the
    /// profile's system, CRC32 of the content file, never 0), the profile's
    /// canary at its exact span (the measured bytes), and the profile's RAM
    /// fact ([`profile_ram_fact`]; Fuse 48K: P-RAMT = 0xFFFF, so not a 16K
    /// machine: the ROM alone cannot tell). The binding is kept inside the
    /// session; no caller can supply or change it. Any failure closes the
    /// session's write lock for good. `finder_session` is the finder's own
    /// session id (the scratch folder name).
    pub fn write_binding(&mut self, finder_session: &str, profile_id: &str) -> Result<(), String> {
        if let WriteLock::Closed { reason } = &self.write_lock {
            return Err(format!("writing is closed for this session: {reason}"));
        }
        if self.write_bound.is_some() {
            return Err("this session's writes are already bound".into());
        }
        if let Some(binding) = core_ram::binding(profile_id) {
            let ready = self
                .read_ram_binding(finder_session, binding)
                .and_then(|bound| {
                    self.write_bound = Some(bound);
                    super::build_check::known(self, finder_session, binding)
                });
            return match ready {
                Ok(()) => Ok(()),
                Err(why) => {
                    self.write_bound = None;
                    self.write_lock.close(&why);
                    Err(why)
                }
            };
        }
        match self.read_binding(finder_session, profile_id) {
            Ok((identity, canary, fact)) => {
                let wram1 = game_boy_wram1_mapped(self.backend.segments());
                self.write_bound = Some(WriteBinding {
                    identity,
                    canary,
                    profile_id: profile_id.to_string(),
                    fact,
                    ram: None,
                    wram1,
                });
                Ok(())
            }
            Err(why) => {
                self.write_lock.close(&why);
                Err(why)
            }
        }
    }

    pub(super) fn trust(&self) -> &Trust {
        &self.trust
    }

    /// Set before [`Self::write_binding`].
    pub fn set_trust(&mut self, trust: Trust) {
        self.trust = trust;
    }

    /// The SHA-256 of the running RetroArch and of the core it loaded, as
    /// this bound session recorded them.
    pub(super) fn programs(&self) -> Result<(String, String), String> {
        let bound = self
            .write_bound
            .as_ref()
            .ok_or("this session is not bound to its game")?;
        let core = self.core_identity.as_ref().map_err(String::clone)?;
        let exe = match &bound.ram {
            Some(ram) => ram.live.exe_sha256().to_string(),
            None => LiveProcess::record(self.child.pid(), core.core_dev_ino())?
                .exe_sha256()
                .to_string(),
        };
        let core = core.core_sha256();
        Ok((exe, core.iter().map(|b| format!("{b:02x}")).collect()))
    }

    /// Stage A: binds a CORE_RAM session (read only). The memory was verified
    /// when the session started (R1): the measured work memory first, then
    /// only save RAM, which is never written;
    /// the running program and the mapped core are recorded, and held to
    /// what is known of them after this ([`super::build_check::known`]); the game must be the session's own copy (system,
    /// CRC of the file) and on the machine's positive list (N1).
    fn read_ram_binding(
        &mut self,
        finder_session: &str,
        binding: &'static core_ram::Binding,
    ) -> Result<WriteBinding, String> {
        match self.backend.ram_map() {
            // A save chip adds save RAM after the measured work memory; it
            // never moves it and is never written (RamMap::write_bytes keeps
            // writes inside the proved span).
            Some(map) if std::ptr::eq(map.binding(), binding) => {}
            _ => return Err("the game's memory was not verified".into()),
        }
        let core = self.core_identity.as_ref().map_err(String::clone)?;
        let live = LiveProcess::record(self.child.pid(), core.core_dev_ino())?;
        let status = self
            .backend
            .content_status()
            .map_err(|e| format!("the game's status could not be read: {e}"))?;
        if status.system != binding.system {
            return Err(format!(
                "RetroArch reports system {:?}, not this profile's",
                status.system
            ));
        }
        let copy = self
            .content_copy
            .as_deref()
            .ok_or("the session's game copy could not be read, so nothing is written")?;
        let bytes = fs::read(copy)
            .map_err(|e| format!("the session's game copy could not be read: {e}"))?;
        let mut crc = flate2::Crc::new();
        crc.update(&bytes);
        if status.crc32 == 0 || status.crc32 != crc.sum() {
            return Err("RetroArch's game is not the session's own copy".into());
        }
        if !binding.content.allows(copy, &bytes) {
            return Err(
                "this game file is not a plain game file of this machine, so it is searched but \
                 nothing is changed"
                    .into(),
            );
        }
        Ok(WriteBinding {
            identity: SessionIdentity {
                session: finder_session.to_string(),
                system: status.system,
                basename: status.basename,
                crc32: status.crc32,
            },
            canary: Canary {
                address: 0,
                bytes: Vec::new(),
            },
            profile_id: binding.profile_id.to_string(),
            fact: MachineFact {
                address: 0,
                bytes: Vec::new(),
                may_differ: false,
                what: "verified memory",
            },
            ram: Some(RamBinding {
                live,
                proved: false,
            }),
            wram1: false,
        })
    }

    fn read_binding(
        &mut self,
        finder_session: &str,
        profile_id: &str,
    ) -> Result<(SessionIdentity, Canary, MachineFact), String> {
        use super::protocol::{MemoryReply, Request};
        if profile_id == crate::cheat_finder::write::SPECTRUM_128K {
            return self.read_binding_128k(finder_session);
        }
        let Some((span, expected)) = profile_canary(profile_id) else {
            return Err("writing is not available for this machine and core".into());
        };
        // F-gb-pin-binding: the measured hardware mode is a core option this
        // session wrote; without that file there is no pin, so no write.
        if profile_id == "game-boy-gambatte"
            && !self
                .core_identity
                .as_ref()
                .is_ok_and(|c| c.options_sha256().is_some())
        {
            return Err(
                "the Game Boy hardware setting was not recorded, so nothing is written".into(),
            );
        }
        let status = self
            .backend
            .content_status()
            .map_err(|e| format!("the game's status could not be read: {e}"))?;
        if profile_system(profile_id) != Some(status.system.as_str()) {
            return Err(format!(
                "RetroArch reports system {:?}, not this profile's",
                status.system
            ));
        }
        if status.crc32 == 0 {
            return Err("RetroArch reports no CRC for the game, so nothing is written".into());
        }
        let len = span.len() as u32;
        let link = self.backend.link_mut();
        link.send(&[Request::ReadCoreMemory {
            address: span.start,
            len,
        }])
        .map_err(|e| e.to_string())?;
        let reply = link
            .expect_memory(super::link::BATCH_TIMEOUT, span.start)
            .map_err(|e| e.to_string())?;
        let bytes = match reply {
            MemoryReply::Bytes { bytes, .. } if bytes == expected => bytes,
            MemoryReply::Bytes { .. } => {
                return Err("this is not the machine the profile was measured on".into());
            }
            MemoryReply::Refused { message, .. } => {
                return Err(format!("the machine check could not be read: {message}"));
            }
        };
        // Not the ROM alone (owner 2026-11-27): a RAM fact the machine set.
        // W7 Game Boy (owner 2026-11-28): the cartridge header of the
        // session's own game copy, which must be for the original Game Boy
        // only; in addition to (never instead of) the GET_STATUS identity
        // and the logo.
        let copy = self.content_copy.as_deref().map(|p| (p, fs::read(p)));
        let fact = if let Some(span) = profile_content_header(profile_id) {
            let Some((_, Ok(bytes))) = copy else {
                return Err(
                    "the session's game copy could not be read, so nothing is written".into(),
                );
            };
            if !content_is_original_game_boy(&bytes) {
                return Err(
                    "this is not a game for the original Game Boy (Game Boy Color games are \
                     not changed here yet), so nothing is written"
                        .into(),
                );
            }
            MachineFact {
                address: span.start,
                bytes: bytes[span.start as usize..span.end as usize].to_vec(),
                may_differ: false,
                what: "game header",
            }
        } else {
            let Some((fact_at, fact)) = profile_ram_fact(profile_id) else {
                return Err("writing is not available for this machine and core".into());
            };
            MachineFact {
                address: fact_at,
                bytes: fact.to_vec(),
                may_differ: copy.is_some_and(|(p, r)| r.is_ok_and(|b| content_fixes_48k(p, &b))),
                what: "memory size",
            }
        };
        let (fact_at, fact_bytes) = (fact.address, fact.bytes.clone());
        let link = self.backend.link_mut();
        link.send(&[Request::ReadCoreMemory {
            address: fact_at,
            len: fact_bytes.len() as u32,
        }])
        .map_err(|e| e.to_string())?;
        match link
            .expect_memory(super::link::BATCH_TIMEOUT, fact_at)
            .map_err(|e| e.to_string())?
        {
            MemoryReply::Bytes { bytes, .. } if fact.holds(&bytes) => {}
            MemoryReply::Bytes { bytes, .. } => {
                return Err(format!(
                    "this machine's {} is not the expected one ({fact_at:#x} holds \
                     {bytes:02x?}), so nothing is written",
                    fact.what
                ));
            }
            MemoryReply::Refused { message, .. } => {
                return Err(format!("the {} could not be read: {message}", fact.what));
            }
        }
        Ok((
            SessionIdentity {
                session: finder_session.to_string(),
                system: status.system,
                basename: status.basename,
                crc32: status.crc32,
            },
            Canary {
                address: span.start,
                bytes,
            },
            fact,
        ))
    }

    /// The Spectrum 128K: the whole ROM page is read and hashed once, which
    /// proves the machine ([`rom_128k`]); the bytes of that ROM are then read
    /// again before every write. The game's own memory is no proof here: 128K
    /// games overwrite P-RAMT (measured).
    fn read_binding_128k(
        &mut self,
        finder_session: &str,
    ) -> Result<(SessionIdentity, Canary, MachineFact), String> {
        use super::protocol::{MemoryReply, Request};
        use crate::cheat_finder::{banked, write};
        /// Fuse publishes its memory in 2 KiB pieces; a read stops at each.
        const PIECE: u32 = 0x800;
        let copy = self
            .content_copy
            .clone()
            .ok_or("the session's game copy could not be read, so nothing is written")?;
        let content = fs::read(&copy)
            .map_err(|e| format!("the session's game copy could not be read: {e}"))?;
        let status = self
            .backend
            .content_status()
            .map_err(|e| format!("the game's status could not be read: {e}"))?;
        if profile_system(write::SPECTRUM_128K) != Some(status.system.as_str()) {
            return Err(format!(
                "RetroArch reports system {:?}, not this profile's",
                status.system
            ));
        }
        if status.crc32 == 0 {
            return Err("RetroArch reports no CRC for the game, so nothing is written".into());
        }
        let link = self.backend.link_mut();
        let mut rom = Vec::with_capacity(banked::BANK_LEN);
        while rom.len() < banked::BANK_LEN {
            let address = rom.len() as u32;
            link.send(&[Request::ReadCoreMemory {
                address,
                len: PIECE,
            }])
            .map_err(|e| e.to_string())?;
            match link
                .expect_memory(super::link::BATCH_TIMEOUT, address)
                .map_err(|e| e.to_string())?
            {
                MemoryReply::Bytes { bytes, .. } if bytes.len() == PIECE as usize => {
                    rom.extend(bytes);
                }
                MemoryReply::Bytes { .. } => {
                    return Err("the machine's ROM could not be read whole".into());
                }
                MemoryReply::Refused { message, .. } => {
                    return Err(format!("the machine check could not be read: {message}"));
                }
            }
        }
        let found = write::rom_128k(&rom, &copy, &content)
            .map_err(|why| format!("{why}, so nothing is written"))?;
        Ok((
            SessionIdentity {
                session: finder_session.to_string(),
                system: status.system,
                basename: status.basename,
                crc32: status.crc32,
            },
            Canary {
                address: write::ROM_128K_CANARY.start,
                bytes: found.canary.to_vec(),
            },
            MachineFact {
                address: 0,
                bytes: found.start.to_vec(),
                may_differ: false,
                what: "ROM",
            },
        ))
    }

    /// Phase 2 W1c: one write through the crate's one protected write
    /// operation, with everything that binds it taken from the session
    /// itself: its binding (identity, canary, profile, session id), its own
    /// write lock (a failure closes it for the rest of the session), its own
    /// recorded core identity, its own link. Refused without a binding.
    /// The caller gives only the request and what only it can know: the
    /// session state, the byte order, the active entries and whether it
    /// confirmed the pause (the batch's own status line checks the pause
    /// again).
    pub fn write_once(
        &mut self,
        request: &WriteRequest,
        state: SessionState,
        byte_order: Option<Order>,
        active: &[ActiveEntry],
        pause_confirmed: bool,
        timeout: Duration,
    ) -> WriteOutcome {
        // Delta review B3: a freeze tick is only ever the session's own
        // ([`Self::freeze_tick`]), for an entry it holds; never a caller's.
        if request.kind == WriteKind::FreezeTick {
            return WriteOutcome::Refused(Refusal(
                "a held value is written only by the session's own freeze tick".into(),
            ));
        }
        // Every held entry counts as active, whatever the caller passed.
        let mut all: Vec<ActiveEntry> = active.to_vec();
        all.extend(self.held_spans());
        self.write_inner(request, state, byte_order, &all, pause_confirmed, timeout)
    }

    fn held_spans(&self) -> Vec<ActiveEntry> {
        spans_of(&self.held)
    }

    /// W4: close writing for the rest of the session (after a state load).
    pub fn close_writes(&mut self, reason: &str) {
        self.write_lock.close(reason);
    }

    /// Spectrum 128K: adds the RAM banks RetroArch does not show to the
    /// search. Returns the bank behind 0xC000 and the extra regions, or why
    /// the search stays on the memory RetroArch shows.
    pub fn enable_banks(&mut self) -> Result<(u8, Vec<archivefs_memscan::Region>), String> {
        let copy = self
            .content_copy
            .clone()
            .ok_or("the session's game copy could not be read")?;
        let content = fs::read(&copy)
            .map_err(|e| format!("the session's game copy could not be read: {e}"))?;
        let high = crate::cheat_finder::banked::loaded_bank(&copy, &content)
            .ok_or("this game file does not say which RAM bank it starts with")?;
        let path = self
            .state_slot_path()
            .ok_or("this session has no slot path")?;
        let regions = self
            .backend
            .enable_banks(path, high)
            .map_err(|e| e.to_string())?;
        Ok((high, regions))
    }

    /// W4: this session's slot file path (slot 0 in its scratch folder).
    pub fn state_slot_path(&self) -> Option<PathBuf> {
        self.content_copy
            .as_deref()
            .and_then(crate::cheat_finder::state_op::slot_path)
    }

    /// W4 §7: save a scratch savestate. Only while writing is bound and the
    /// lock is open, with nothing held. A serious failure closes the lock.
    pub fn save_state(
        &mut self,
        timeout: Duration,
    ) -> Result<crate::cheat_finder::state_op::SlotFile, crate::cheat_finder::state_op::StateFailure>
    {
        use crate::cheat_finder::state_op::{self, StateFailure};
        let refuse = |why: &str| Err(StateFailure::Refused(why.into()));
        if !self.held.is_empty() {
            return refuse("held values must be released first");
        }
        if let WriteLock::Closed { reason } = &self.write_lock {
            return Err(StateFailure::Refused(format!(
                "writes are off for this session: {reason}"
            )));
        }
        let Some(path) = self.state_slot_path() else {
            return refuse("this session has no slot path");
        };
        let Some(bound) = self.write_bound.as_ref() else {
            return refuse("writing has not been bound to this game and machine");
        };
        if bound.ram.is_some() {
            return refuse("saved states are not available for this machine");
        }
        let b = state_op::Bound {
            profile_id: &bound.profile_id,
            identity: &bound.identity,
            canary: &bound.canary,
            fact: &bound.fact,
        };
        let out = state_op::save_state(self.backend.link_mut(), &b, &path, timeout);
        if let Err(StateFailure::Serious { reason, .. }) = &out {
            self.write_lock.close(reason);
        }
        out
    }

    /// W4 §7: load the slot and confirm it by the verification set. Allowed
    /// while the lock is open, or once more after an unconfirmed restore
    /// (`retry`); anything not confirmed closes the lock for good.
    pub fn load_state(
        &mut self,
        set: &[(u32, u8)],
        retry: bool,
        timeout: Duration,
    ) -> Result<(), crate::cheat_finder::state_op::StateFailure> {
        use crate::cheat_finder::state_op::{self, StateFailure};
        if !self.held.is_empty() {
            return Err(StateFailure::Refused(
                "held values must be released first".into(),
            ));
        }
        if !self.write_lock.is_open() && !retry {
            return Err(StateFailure::Refused(
                "writes are off for this session".into(),
            ));
        }
        let Some(bound) = self.write_bound.as_ref() else {
            return Err(StateFailure::Refused(
                "writing has not been bound to this game and machine".into(),
            ));
        };
        if bound.ram.is_some() {
            return Err(StateFailure::Refused(
                "saved states are not available for this machine".into(),
            ));
        }
        let b = state_op::Bound {
            profile_id: &bound.profile_id,
            identity: &bound.identity,
            canary: &bound.canary,
            fact: &bound.fact,
        };
        let out = state_op::load_state(self.backend.link_mut(), &b, set, timeout);
        if let Err(StateFailure::Serious { reason, .. }) = &out {
            self.write_lock.close(reason);
        }
        out
    }

    /// W3: what the session holds now.
    pub fn held(&self) -> &[Held] {
        &self.held
    }

    /// Stage A: a CORE_RAM session that has not yet seen a checked change
    /// arrive. [`Self::hold`] refuses until one has; a caller freezing a value
    /// sets it once first (codex P2 on #598).
    pub fn needs_first_write(&self) -> bool {
        self.write_bound
            .as_ref()
            .and_then(|b| b.ram.as_ref())
            .is_some_and(|r| !r.proved)
    }

    /// W3: start holding a value (written by the next [`Self::freeze_tick`]).
    /// At most four entries, none overlapping (D2, R2.5); only while writing
    /// is bound and the lock is open. Sends nothing.
    pub fn hold(&mut self, address: u32, value: Value) -> Result<(), Refusal> {
        let Some(bound) = self.write_bound.as_ref() else {
            return Err(Refusal(
                "writing has not been bound to this game and machine".into(),
            ));
        };
        if bound.ram.as_ref().is_some_and(|r| !r.proved) {
            return Err(Refusal(
                "change a value once before holding one, so it is known that changes arrive".into(),
            ));
        }
        if let WriteLock::Closed { reason } = &self.write_lock {
            return Err(Refusal(format!(
                "writes are off for this session: {reason}"
            )));
        }
        may_hold(&self.held_spans(), Span::of(address, value.width()))?;
        self.held.push(Held { address, value });
        Ok(())
    }

    /// W3 §5.3: stop holding one value. Ticks run on the caller's own
    /// thread, one at a time, so no batch is in flight once this returns:
    /// the cancellation is confirmed, and nothing is written for it again.
    pub fn release(&mut self, address: u32) -> Option<Held> {
        let i = self.held.iter().position(|h| h.address == address)?;
        Some(self.held.remove(i))
    }

    /// W3 §5.3: stop holding everything (Stop, close, a failure).
    pub fn release_all(&mut self) -> usize {
        let n = self.held.len();
        self.held.clear();
        n
    }

    /// W3 §5.1-5.2: one freeze tick. For each held entry in turn, one full
    /// protected write (identity check, atomic batch, read-back), never two
    /// at once; the game may be running (best effort). Anything but a clean
    /// write releases every held value and ends the tick: a failure has
    /// also closed the write lock (R3).
    /// `byte_order`: the machine's own (the workshop's), checked by the
    /// gate against each held value's, as for a one-off set.
    pub fn freeze_tick(
        &mut self,
        timeout: Duration,
        byte_order: Option<Order>,
    ) -> Vec<(Held, WriteOutcome)> {
        let mut out = Vec::new();
        let Some(session) = self
            .write_bound
            .as_ref()
            .map(|b| b.identity.session.clone())
        else {
            self.held.clear();
            return out;
        };
        let held = self.held.clone();
        let (ticked, clean) = tick_held(&held, &session, byte_order, |req, order, active| {
            self.write_inner(req, SessionState::Active, order, active, false, timeout)
        });
        if !clean {
            self.held.clear();
        }
        out.extend(ticked);
        out
    }

    fn write_inner(
        &mut self,
        request: &WriteRequest,
        state: SessionState,
        byte_order: Option<Order>,
        active: &[ActiveEntry],
        pause_confirmed: bool,
        timeout: Duration,
    ) -> WriteOutcome {
        let Some(bound) = self.write_bound.as_mut() else {
            return WriteOutcome::Refused(Refusal(
                "writing has not been bound to this game and machine".into(),
            ));
        };
        if let Some(ram) = bound.ram.as_mut() {
            let live_core = match &self.core_identity {
                Ok(core) => Some(LiveCore {
                    core,
                    live: &ram.live,
                }),
                Err(_) => None,
            };
            let inputs = GateInputs {
                session: &bound.identity.session,
                state,
                profile_id: &bound.profile_id,
                core: live_core
                    .as_ref()
                    .map(|c| c as &dyn crate::cheat_finder::write::CoreCheck),
                byte_order,
                active,
                pause_confirmed,
                wram1: false,
            };
            let Some((link, map, log)) = self.backend.ram_parts() else {
                return WriteOutcome::Refused(Refusal("the game's memory was not verified".into()));
            };
            let out = ram_write_once(
                link,
                &mut self.write_lock,
                &inputs,
                request,
                bound.identity.clone(),
                RamProof {
                    map,
                    log,
                    proved: ram.proved,
                },
                timeout,
            );
            ram.proved |= matches!(out, WriteOutcome::Written(_));
            return out;
        }
        let core = self
            .core_identity
            .as_ref()
            .ok()
            .map(|c| c as &dyn crate::cheat_finder::write::CoreCheck);
        let inputs = GateInputs {
            session: &bound.identity.session,
            state,
            profile_id: &bound.profile_id,
            core,
            byte_order,
            active,
            pause_confirmed,
            wram1: bound.wram1,
        };
        write_once(
            self.backend.link_mut(),
            &mut self.write_lock,
            &inputs,
            request,
            bound.identity.clone(),
            bound.canary.clone(),
            &bound.fact,
            timeout,
        )
    }

    /// Whether the bound content fixed the machine (see
    /// [`content_fixes_48k`]); `None` before binding.
    pub fn write_machine_from_content(&self) -> Option<bool> {
        self.write_bound.as_ref().map(|b| b.fact.may_differ)
    }

    /// The session's write lock: open until a failure, never reopened.
    pub fn write_lock(&self) -> &WriteLock {
        &self.write_lock
    }

    /// The bound game, once [`Self::write_binding`] succeeded.
    pub fn write_identity(&self) -> Option<&SessionIdentity> {
        self.write_bound.as_ref().map(|b| &b.identity)
    }

    /// Test only: corrupts the bound CRC, to force a failed batch live.
    #[cfg(test)]
    pub(crate) fn corrupt_bound_crc_for_test(&mut self) {
        if let Some(b) = self.write_bound.as_mut() {
            b.identity.crc32 ^= 1;
        }
    }

    pub fn seed(&self) -> &SeedOutcome {
        &self.seed
    }

    pub fn pid(&self) -> u32 {
        self.child.pid()
    }

    /// The private bus's address, as RetroArch got it.
    pub fn bus_address(&self) -> Option<&str> {
        self.bus.as_ref().map(PrivateBus::address)
    }

    /// The private bus's socket folder, while there is one.
    pub fn bus_folder(&self) -> Option<&Path> {
        self.bus.as_ref().map(PrivateBus::folder)
    }

    /// True once RetroArch has exited by itself. Sends nothing.
    pub fn child_exited(&mut self) -> bool {
        self.child.has_exited()
    }

    /// `QUIT` (twice, on separate main-loop passes, in case the setting is
    /// ignored), then at most one SIGTERM to this session's own child.
    /// Every outcome carries [`StopOutcome::notice`] for the user.
    /// Then the private bus gets its one SIGTERM.
    pub fn stop(mut self) -> SessionStop {
        self.backend.send_quit_twice();
        let outcome = self.child.stop(None, self.quit_wait, self.term_wait);
        if outcome.notice() == super::child::CLOSED_NOTICE {
            log::info!("cheat finder: {}", outcome.notice());
        } else {
            log::warn!("cheat finder: {} ({outcome:?})", outcome.notice());
        }
        let stderr = self.child.take_stderr();
        let bus = match self.bus.take() {
            Some(bus) => bus.stop(),
            None => StopOutcome::Failed("no private bus".into()),
        };
        log::info!("cheat finder: private bus stopped: {bus:?}");
        // After RetroArch has stopped (or could not be stopped).
        let seed = seed_check(self.seed_path.as_deref(), &self.seed_before);
        if let Some(notice) = seed.notice() {
            log::warn!("cheat finder: {notice}");
        }
        SessionStop {
            retroarch: outcome,
            bus,
            stderr,
            seed,
        }
    }
}

/// The workshop's view of a RetroArch session: every method is the session's
/// own method of the same meaning, unchanged.
impl crate::cheat_finder::work_session::WorkSession for FinderSession {
    fn memory(&mut self) -> &mut dyn archivefs_memscan::MemoryBackend {
        FinderSession::backend(self)
    }

    fn running_identity(&self) -> Option<String> {
        FinderSession::core_identity(self).ok().map(|c| {
            c.core_sha256()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        })
    }

    fn write_binding(&mut self, finder_session: &str, profile_id: &str) -> Result<(), String> {
        FinderSession::write_binding(self, finder_session, profile_id)
    }

    fn write_once(
        &mut self,
        request: &WriteRequest,
        state: SessionState,
        byte_order: Option<Order>,
        active: &[ActiveEntry],
        pause_confirmed: bool,
        timeout: Duration,
    ) -> WriteOutcome {
        FinderSession::write_once(
            self,
            request,
            state,
            byte_order,
            active,
            pause_confirmed,
            timeout,
        )
    }

    fn needs_first_write(&self) -> bool {
        FinderSession::needs_first_write(self)
    }

    fn hold(&mut self, address: u32, value: Value) -> Result<(), Refusal> {
        FinderSession::hold(self, address, value)
    }

    fn release(&mut self, address: u32) -> Option<Held> {
        FinderSession::release(self, address)
    }

    fn release_all(&mut self) -> usize {
        FinderSession::release_all(self)
    }

    fn freeze_tick(
        &mut self,
        timeout: Duration,
        byte_order: Option<Order>,
    ) -> Vec<(Held, WriteOutcome)> {
        FinderSession::freeze_tick(self, timeout, byte_order)
    }

    fn save_state(
        &mut self,
        timeout: Duration,
    ) -> Result<crate::cheat_finder::state_op::SlotFile, crate::cheat_finder::state_op::StateFailure>
    {
        FinderSession::save_state(self, timeout)
    }

    fn load_state(
        &mut self,
        set: &[(u32, u8)],
        retry: bool,
        timeout: Duration,
    ) -> Result<(), crate::cheat_finder::state_op::StateFailure> {
        FinderSession::load_state(self, set, retry, timeout)
    }

    fn close_writes(&mut self, reason: &str) {
        FinderSession::close_writes(self, reason);
    }
}
