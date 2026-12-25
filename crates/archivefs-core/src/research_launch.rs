//! "Explore": starts a verified hidden-content discovery in a DISPOSABLE
//! RetroArch session, so a person can experience it without touching their
//! own games, saves or emulator settings.
//!
//! Hard rules (the Cheat Finder's, applied here):
//! - The launch data is validated data, never a script ([`KnownLaunch::validate`]).
//! - Only the cores on a fixed list ([`SYSTEMS`]) are run, each with the game
//!   file types it takes.
//! - The game file must be the discovery's exact ROM: its COMPLETE SHA-1 (N64
//!   files are first put in z64 byte order, all others are hashed exactly as
//!   they are, headers included) must equal `rom_sha1`. Any difference, or a
//!   missing or partial hash, refuses to start.
//! - The core may be another build than the tested one (`core_sha256`): the
//!   session is disposable, so trying it risks nothing, and the person is
//!   told. A saved starting point is loaded only in the tested build.
//! - Everything the session writes lives in one new `0700` folder: a copy of
//!   the game, a copy of the core, its own settings, core options, saves,
//!   states, cheat file and `HOME`. The player's own files are only read.
//! - The one cheat the discovery needs is written into the session's cheat
//!   file, enabled; no other cheat is, and the file is rebuilt on every start.
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};

use sha1::{Digest as _, Sha1};
use sha2::Sha256;

use crate::cheat_finder::retroarch_stdin::profiles::{copy_filtered_profiles, profile_source};
use crate::cheat_finder::retroarch_stdin::session::{CoreOption, core_options_text};
use crate::patch_manager::{KnownLaunch, KnownLaunchRefusal};

#[path = "research_launch_scummvm.rs"]
mod scummvm;

/// The largest game file read (a 64 MiB N64 cartridge is the biggest).
pub const MAX_ROM_BYTES: u64 = 80 * 1024 * 1024;
const MAX_CORE_BYTES: u64 = 256 * 1024 * 1024;

/// A core Explore will run. Nothing outside this list starts.
struct System {
    core: &'static str,
    /// RetroArch's own name for the core, which names its cheat folder.
    cheat_folder: &'static str,
    /// Accepted game file types, lowercase.
    extensions: &'static [&'static str],
    /// A disc image is too big to copy: it is read where it is, read only.
    disc: bool,
}

const N64_CORE: &str = "parallel_n64_libretro";

const NES_CORE: &str = "fceumm_libretro";
const MESEN_CORE: &str = "mesen_libretro";

/// The two NES cores. A recipe names the one its code was proven on: FCEUmm
/// needs the 16-byte iNES header in the file, Mesen also takes a headerless
/// file (the usual library copy) through its own game database.
fn is_nes(core: &str) -> bool {
    core == NES_CORE || core == MESEN_CORE
}

const SYSTEMS: [System; 8] = [
    System {
        core: N64_CORE,
        cheat_folder: "ParaLLEl N64",
        extensions: &["z64", "n64", "v64"],
        disc: false,
    },
    System {
        core: "genesis_plus_gx_libretro",
        cheat_folder: "Genesis Plus GX",
        extensions: &["md", "gen", "bin", "sms", "gg"],
        disc: false,
    },
    System {
        core: "gambatte_libretro",
        cheat_folder: "Gambatte",
        extensions: &["gb", "gbc"],
        disc: false,
    },
    System {
        core: "mgba_libretro",
        cheat_folder: "mGBA",
        extensions: &["gba"],
        disc: false,
    },
    System {
        core: "snes9x_libretro",
        cheat_folder: "Snes9x",
        extensions: &["sfc", "smc"],
        disc: false,
    },
    System {
        core: NES_CORE,
        cheat_folder: "FCEUmm",
        extensions: &["nes"],
        disc: false,
    },
    System {
        core: MESEN_CORE,
        cheat_folder: "Mesen",
        extensions: &["nes", "unh"],
        disc: false,
    },
    System {
        core: "pcsx_rearmed_libretro",
        cheat_folder: "PCSX-ReARMed",
        extensions: &["chd"],
        disc: true,
    },
];

/// The SHA-1 a recipe names for a game file. A NES file with the 16-byte
/// iNES header is hashed without it, as the catalogues do, so a headered copy
/// and a headerless one of the same game both match; the emulator is still
/// given the file as it is. Every other system hashes the whole file.
fn game_sha1(core: &str, rom: &[u8]) -> String {
    let hashed = if is_nes(core) && rom.len() > 16 && rom.starts_with(b"NES\x1a") {
        &rom[16..]
    } else {
        rom
    };
    hex(&Sha1::digest(hashed))
}

/// The largest disc image hashed (a dual-layer DVD).
const MAX_DISC_BYTES: u64 = 9 * 1024 * 1024 * 1024;

/// The complete SHA-1 of a disc image, read a piece at a time.
fn disc_sha1(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_DISC_BYTES {
        return Err("not a plain file of a sensible size".into());
    }
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha1::new();
    let mut piece = vec![0u8; 1 << 20];
    loop {
        match file.read(&mut piece).map_err(|e| e.to_string())? {
            0 => return Ok(hex(&hasher.finalize())),
            n => hasher.update(&piece[..n]),
        }
    }
}

/// A PlayStation 2 recipe names this instead of a libretro core. Its
/// `core_sha256` is the exact Flatpak deployment (commit) it was verified on,
/// its `bios-sha1` option the BIOS its saved state was made with, and the
/// request's `core` is the player's copy of that BIOS.
const PCSX2: &str = "pcsx2";

/// Keyboard and first-controller bindings for the disposable profile.
const PCSX2_PAD: &[(&str, &str, &str)] = &[
    ("Up", "Up", "DPadUp"),
    ("Down", "Down", "DPadDown"),
    ("Left", "Left", "DPadLeft"),
    ("Right", "Right", "DPadRight"),
    ("LUp", "I", "-LeftY"),
    ("LDown", "K", "+LeftY"),
    ("LLeft", "J", "-LeftX"),
    ("LRight", "L", "+LeftX"),
    ("RUp", "T", "-RightY"),
    ("RDown", "G", "+RightY"),
    ("RLeft", "F", "-RightX"),
    ("RRight", "H", "+RightX"),
    ("Cross", "X", "FaceSouth"),
    ("Circle", "C", "FaceEast"),
    ("Square", "Z", "FaceWest"),
    ("Triangle", "V", "FaceNorth"),
    ("L1", "1", "LeftShoulder"),
    ("R1", "2", "RightShoulder"),
    ("L2", "4", "+LeftTrigger"),
    ("R2", "3", "+RightTrigger"),
    ("Start", "Return", "Start"),
    ("Select", "Backspace", "Back"),
];

/// The settings of a profile that exists only for one session: every folder it
/// can write is inside `root`, so the player's memory cards, states and
/// settings are never touched.
fn pcsx2_settings(root: &Path, bios: &str) -> String {
    let root = root.display();
    let mut text = format!(
        "[UI]\nSettingsVersion = 1\nSetupWizardIncomplete = false\nConfirmShutdown = false\n\
         [AutoUpdater]\nCheckAtStartup = false\n\
         [Folders]\nBios = {root}/bios\nSavestates = {root}/sstates\nMemoryCards = {root}/memcards\n\
         Snapshots = {root}/snaps\nCheats = {root}/cheats\nPatches = {root}/patches\n\
         [Filenames]\nBIOS = {bios}\n\
         [EmuCore]\nEnableCheats = false\nSaveStateOnShutdown = false\n\
         [InputSources]\nKeyboard = true\nSDL = true\n\
         [Pad1]\nType = DualShock2\n"
    );
    for (button, key, pad) in PCSX2_PAD {
        text.push_str(&format!(
            "{button} = Keyboard/{key}\n{button} = SDL-0/{pad}\n"
        ));
    }
    text
}

fn prepare_pcsx2(request: &ResearchRequest<'_>) -> Result<Prepared, Refusal> {
    use std::os::unix::fs::DirBuilderExt;
    let Runner::Flatpak { program, user_dir } = &request.runner else {
        return Err(Refusal::Setting(
            "PlayStation 2 discoveries need the Flatpak net.pcsx2.PCSX2.".into(),
        ));
    };
    let extension = request
        .rom
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !["iso", "chd"].contains(&extension.as_str()) {
        return Err(Refusal::WrongFileType {
            expected: ".iso, .chd".into(),
        });
    }
    let found = disc_sha1(request.rom).map_err(Refusal::RomUnreadable)?;
    if found != request.launch.rom_sha1.trim().to_ascii_lowercase() {
        return Err(Refusal::RomMismatch { found });
    }
    let bios = read_capped(request.core, MAX_BIOS_BYTES).map_err(Refusal::CoreUnreadable)?;
    let want_bios = request.launch.core_options.get("bios-sha1");
    if want_bios.map(|s| s.to_ascii_lowercase()) != Some(hex(&Sha1::digest(&bios))) {
        return Err(Refusal::Setting(
            "Your PlayStation 2 BIOS is not the one this starting point was made with.".into(),
        ));
    }
    let original =
        std::fs::canonicalize(request.rom).map_err(|e| Refusal::RomUnreadable(e.to_string()))?;
    // A colon would change what the sandbox rule below grants.
    if original.to_string_lossy().contains(':') {
        return Err(Refusal::RomUnreadable("its name cannot be used".into()));
    }
    let want_state = request.launch.state_sha256.trim().to_ascii_lowercase();
    let state = request
        .state
        .filter(|_| !want_state.is_empty())
        .and_then(|path| read_capped(path, crate::patch_manager::MAX_SESSION_STATE_BYTES).ok())
        .filter(|bytes| sha256_hex(bytes) == want_state);

    let scratch = new_session_folder(request.scratch_parent);
    let root = scratch.join("pcsx2");
    let home = scratch.join("home");
    for path in [
        scratch.clone(),
        home.clone(),
        root.clone(),
        root.join("PCSX2"),
        root.join("PCSX2").join("inis"),
        root.join("bios"),
        root.join("memcards"),
        root.join("sstates"),
    ] {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| Refusal::Scratch(format!("{}: {e}", path.display())))?;
    }
    let write = |path: &Path, bytes: &[u8]| {
        std::fs::write(path, bytes)
            .map_err(|e| Refusal::Scratch(format!("{}: {e}", path.display())))
    };
    write(&root.join("bios").join("bios.bin"), &bios)?;
    // With -datapath, PCSX2 reads its settings from a PCSX2 folder inside it.
    write(
        &root.join("PCSX2").join("inis").join("PCSX2.ini"),
        pcsx2_settings(&root, "bios.bin").as_bytes(),
    )?;

    let mut env: Vec<(OsString, OsString)> = request.passthrough_env.clone();
    for (key, sub) in [
        ("HOME", ""),
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_DATA_HOME", ".local/share"),
        ("XDG_CACHE_HOME", ".cache"),
    ] {
        let path = if sub.is_empty() {
            home.clone()
        } else {
            home.join(sub)
        };
        let _ = std::fs::create_dir_all(&path);
        env.push((key.into(), path.into_os_string()));
    }
    let no_input = env.iter().any(|(k, _)| k == "EMUWIZ_EXPLORE_NO_INPUT");
    env.retain(|(k, _)| k != "EMUWIZ_EXPLORE_NO_INPUT");
    env.push(("FLATPAK_USER_DIR".into(), user_dir.clone().into_os_string()));

    let mut args: Vec<OsString> = [
        "run".to_string(),
        format!("--commit={}", request.launch.core_sha256),
        "--nofilesystem=host:reset".into(),
        format!("--filesystem={}", scratch.display()),
        format!("--filesystem={}:ro", original.display()),
        "--unshare=network".into(),
        "--nosocket=session-bus".into(),
        // A game session needs neither the accessibility bus nor file portals.
        "--no-a11y-bus".into(),
        "--no-documents-portal".into(),
        // If EmuWiz is killed, the game closes with it.
        "--die-with-parent".into(),
        format!("--env=HOME={}", home.display()),
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    if no_input {
        args.push("--nodevice=all".into());
        args.push("--device=dri".into());
    }
    args.push("net.pcsx2.PCSX2".into());
    args.push("-datapath".into());
    args.push(root.clone().into_os_string());
    args.push("-batch".into());
    let mut instructions = Vec::new();
    match &state {
        Some(bytes) => {
            let start = root.join("start.p2s");
            write(&start, bytes)?;
            args.push("-statefile".into());
            args.push(start.into_os_string());
            instructions.push("You start inside the discovery.".to_string());
        }
        None => instructions.push(
            "The saved starting point is missing or does not match, so the game starts from the \
             beginning. Follow the steps below."
                .to_string(),
        ),
    }
    args.push("--".into());
    args.push(original.into_os_string());
    instructions.extend(request.launch.steps.iter().cloned());
    instructions.push(
        "This session has its own blank memory cards. Your saves cannot be reached, and anything \
         saved here is deleted when you close it."
            .into(),
    );
    Ok(Prepared {
        scratch,
        program: program.clone(),
        args,
        env,
        instructions,
    })
}

/// PlayStation 2 BIOS images are 4 MiB.
const MAX_BIOS_BYTES: u64 = 8 * 1024 * 1024;

/// A new, unused session folder name, `research-<pid>-<time>`.
pub(crate) fn new_session_folder(parent: &Path) -> PathBuf {
    parent.join(format!(
        "research-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

/// The platform name zipped-cartridge staging knows a catalogue system by.
fn zip_platform(system: &str) -> Option<&'static str> {
    let s = system.to_ascii_lowercase();
    // Longest names first: "Game Boy" is inside "Game Boy Advance".
    [
        ("game boy advance", "gba"),
        ("game boy color", "gbc"),
        ("game boy", "gb"),
        ("mega drive", "megadrive"),
        ("master system", "sms"),
        ("game gear", "game gear"),
        ("32x", "32x"),
        ("nintendo 64", "n64"),
        ("virtual boy", "virtual boy"),
        ("super nintendo", "snes"),
        ("nintendo entertainment system", "nes"),
    ]
    .into_iter()
    .find(|(name, _)| s.contains(name))
    .map(|(_, hint)| hint)
}

/// A game inside a ZIP, taken out into a private temporary folder for one
/// session (the ZIP is never changed), or inside a 7z, read through the same
/// read-only mount Play uses (nothing is unpacked). The folder or mount goes
/// away when the result is dropped, so keep it until the game has closed. The
/// caller still checks the file's SHA-1 against the recipe, so a different
/// game or version in the archive is refused there.
pub fn stage_zipped_game(
    system: &str,
    zip: &Path,
) -> Result<crate::zip_cartridge_stage::StagedCartridge, String> {
    use crate::zip_cartridge_stage::{StageZipError, stage_zip_cartridge_for_launch};
    let Some(platform) = zip_platform(system) else {
        return Err(format!(
            "EmuWiz cannot open archived games for {system} here yet. Extract the game next to the \
             archive, then try again."
        ));
    };
    if zip
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("7z"))
    {
        return crate::archive_mount_stage::stage_archive_mount_for_launch(zip, platform, |_| true)
            .map_err(|error| match error {
                StageZipError::Refused(why) => {
                    format!("This 7z cannot be opened: {why}")
                }
                _ => "This 7z does not hold one game file EmuWiz can open. Extract the game \
                      next to it, then try again."
                    .to_string(),
            });
    }
    stage_zip_cartridge_for_launch(zip, platform).map_err(|error| match error {
        StageZipError::Refused(why) => format!("This ZIP cannot be opened: {why}"),
        _ => "This ZIP does not hold one game file EmuWiz can open. Extract the game next to it, \
              then try again."
            .to_string(),
    })
}

fn system_of(launch: &KnownLaunch) -> Result<&'static System, Refusal> {
    SYSTEMS
        .iter()
        .find(|s| s.core == launch.core)
        .ok_or_else(|| Refusal::UnsupportedCore(launch.core.clone()))
}

/// How RetroArch is started.
#[derive(Debug, Clone)]
pub enum Runner {
    /// RetroArch's own program.
    Native { program: PathBuf },
    /// The Flatpak: `program` is `flatpak`, `user_dir` the REAL flatpak user
    /// folder (so the installation is found while `HOME` is the session's).
    Flatpak { program: PathBuf, user_dir: PathBuf },
}

/// The one cheat to enable, from a discovery entry.
#[derive(Debug, Clone)]
pub struct ResearchCheat<'a> {
    pub description: &'a str,
    /// RetroArch cheat code text (`800A0000+81000001`).
    pub code: &'a str,
}

#[derive(Debug, Clone)]
pub struct ResearchRequest<'a> {
    pub launch: &'a KnownLaunch,
    pub cheat: Option<ResearchCheat<'a>>,
    /// The player's game file; only read.
    pub rom: &'a Path,
    /// The core file; only read.
    pub core: &'a Path,
    /// The saved starting point, if the list has one beside it; only read.
    pub state: Option<&'a Path>,
    pub runner: Runner,
    /// A folder owned by the user, where the session folder is created.
    pub scratch_parent: &'a Path,
    /// The user's `HOME`, only to find controller profiles (read only).
    pub real_home: Option<&'a Path>,
    /// Display and runtime variables to pass on; nothing else is inherited.
    pub passthrough_env: Vec<(OsString, OsString)>,
}

/// Why Explore did not start, and what the person can do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    Launch(KnownLaunchRefusal),
    NoCoreHash,
    RomUnreadable(String),
    /// The game file is not the discovery's exact ROM.
    RomMismatch {
        found: String,
    },
    CoreUnreadable(String),
    /// The core copied into the session is not the one that was read.
    CoreChanged,
    BadCheat,
    /// A core that is not on the fixed list.
    UnsupportedCore(String),
    /// A game file type the discovery's core does not take.
    WrongFileType {
        expected: String,
    },
    /// A core setting or controller binding that is not on the fixed lists.
    Setting(String),
    Scratch(String),
    /// Already a complete sentence for the person, with the next step.
    Plain(String),
}

impl Refusal {
    /// A sentence for the person, with the next step.
    pub fn explain(&self) -> String {
        match self {
            Self::Launch(_) | Self::NoCoreHash => {
                "This discovery has no complete, valid launch recipe yet, so it cannot be started \
                 for you. Read its steps and try it yourself."
                    .into()
            }
            Self::RomUnreadable(why) => format!("Your game file could not be read: {why}"),
            Self::RomMismatch { found } => format!(
                "Your game file is a different version from the one this was verified on \
                 (its SHA-1 is {found}), so it was not used. Use the exact version named on \
                 the entry."
            ),
            Self::CoreUnreadable(why) => format!(
                "The emulator core could not be read ({why}). Install the tested core, then try again."
            ),
            Self::CoreChanged => {
                "The emulator core changed while it was being read (perhaps RetroArch is updating \
                 it). Try again in a moment."
                    .into()
            }
            Self::BadCheat => "The cheat in this entry is not in a form Explore accepts.".into(),
            Self::UnsupportedCore(core) => format!(
                "Explore cannot start {core} games yet. Read the steps and try it yourself."
            ),
            Self::WrongFileType { expected } => format!(
                "This needs the plain game file ({expected}). Unpack your copy, then try again."
            ),
            Self::Setting(why) => format!("This cannot be used as it is: {why}"),
            Self::Scratch(why) => format!("The disposable session folder could not be made: {why}"),
            Self::Plain(text) => text.clone(),
        }
    }
}

/// A prepared, not yet started session.
#[derive(Debug)]
pub struct Prepared {
    pub scratch: PathBuf,
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    /// What the person should do once the game is up.
    pub instructions: Vec<String>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The game's bytes in z64 (big-endian) order, or `None` for a file that is
/// not an N64 ROM. v64 swaps each byte pair; n64 swaps each 32-bit word.
pub fn to_z64(mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    match bytes.get(..4)? {
        [0x80, 0x37, 0x12, 0x40] => {}
        [0x37, 0x80, 0x40, 0x12] => bytes.chunks_exact_mut(2).for_each(|c| c.swap(0, 1)),
        [0x40, 0x12, 0x37, 0x80] => bytes.chunks_exact_mut(4).for_each(|c| c.reverse()),
        _ => return None,
    }
    Some(bytes)
}

fn read_capped(path: &Path, cap: u64) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > cap {
        return Err("not a plain file of a sensible size".into());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn safe_stem(rom: &Path) -> String {
    let stem: String = rom
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("game")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || " -_().,!&'".contains(*c))
        .take(80)
        .collect();
    let stem = stem.trim().trim_start_matches('.').to_string();
    if stem.is_empty() { "game".into() } else { stem }
}

/// N64 codes are hexadecimal; other systems also have lettered codes with
/// dashes (Game Genie).
fn cheat_text(cheat: &ResearchCheat<'_>, lettered: bool, enabled: bool) -> Result<String, Refusal> {
    let code_ok = !cheat.code.is_empty()
        && cheat.code.len() <= 400
        && cheat.code.chars().all(|c| {
            matches!(c, ' ' | '+' | ':')
                || c.is_ascii_hexdigit()
                || (lettered && (c.is_ascii_alphabetic() || c == '-'))
        });
    let desc_ok = !cheat.description.is_empty()
        && cheat.description.len() <= 120
        && cheat
            .description
            .chars()
            .all(|c| c.is_ascii_graphic() || c == ' ')
        && !cheat.description.contains('"');
    if !(code_ok && desc_ok) {
        return Err(Refusal::BadCheat);
    }
    Ok(format!(
        "cheats = 1\n\ncheat0_desc = \"{}\"\ncheat0_code = \"{}\"\ncheat0_enable = {enabled}\n",
        cheat.description, cheat.code
    ))
}

/// Controller bindings a discovery may ask for: the left stick on the four
/// arrow keys (some games ignore the D-pad). Exact keys and values only.
const BINDING_KEYS: [&str; 4] = [
    "input_player1_l_x_plus",
    "input_player1_l_x_minus",
    "input_player1_l_y_plus",
    "input_player1_l_y_minus",
];
const BINDING_VALUES: [&str; 4] = ["left", "right", "up", "down"];

fn bindings_text(
    bindings: &[std::collections::BTreeMap<String, String>],
) -> Result<String, Refusal> {
    let mut seen = Vec::new();
    let mut text = String::new();
    for map in bindings {
        for (key, value) in map {
            if !BINDING_KEYS.contains(&key.as_str())
                || !BINDING_VALUES.contains(&value.as_str())
                || seen.contains(key)
            {
                return Err(Refusal::Setting(format!("binding {key}={value:?}")));
            }
            seen.push(key.clone());
            text.push_str(&format!("{key} = \"{value}\"\n"));
        }
    }
    Ok(text)
}

fn quoted(path: &Path) -> String {
    format!("\"{}\"", path.display())
}

/// The session's own RetroArch settings: every folder inside `scratch`,
/// nothing saved on exit, no network features, cheats applied on load.
/// Said when the protected session cannot be given the player's controller.
const NO_CONTROLLER_NOTE: &str = "A controller cannot be used in this protected session on this \
    computer: its Flatpak is too old to pass one in without opening up every device. Play with \
    the keyboard.";

/// How long Flatpak is given to answer the option check. It stops at option
/// parsing, long before it would look for the application.
const FLATPAK_CHECK_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// What was asked of each Flatpak so far (by program), kept for the run.
static FLATPAK_ASKED: std::sync::Mutex<Vec<(PathBuf, Option<bool>)>> =
    std::sync::Mutex::new(Vec::new());

/// Whether this computer's Flatpak knows the `input` device type (asked of
/// Flatpak itself, once per run, by an option check that starts nothing: a
/// made-up application is named, so a Flatpak that knows the type stops at
/// "not installed", and one that does not stops at "Unknown device type").
/// Waits at most [`FLATPAK_CHECK_LIMIT`]; any doubt (no Flatpak, no answer in
/// time) is "no": nothing is added to the session's permissions on a guess.
/// For a worker, never the window: see [`flatpak_controller_support`].
fn flatpak_passes_controllers(flatpak: &Path) -> bool {
    {
        let asked = FLATPAK_ASKED
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        if let Some((_, Some(known))) = asked.iter().find(|(path, _)| path == flatpak) {
            return *known;
        }
    }
    let known = ask_flatpak_about_input(flatpak);
    let mut asked = FLATPAK_ASKED
        .lock()
        .unwrap_or_else(|held| held.into_inner());
    asked.retain(|(path, _)| path != flatpak);
    asked.push((flatpak.to_path_buf(), Some(known)));
    known
}

fn ask_flatpak_about_input(flatpak: &Path) -> bool {
    use std::process::Stdio;
    let Ok(mut child) = std::process::Command::new(flatpak)
        .args(["run", "--device=input", "org.emuwiz.NoSuchApplication"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return false;
    };
    let began = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if began.elapsed() < FLATPAK_CHECK_LIMIT => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                // This is the process just started above, by its handle.
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
    let mut said = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.take(64 * 1024).read_to_string(&mut said);
    }
    input_device_is_known(&said)
}

/// What the exhibit's page may say before a start: whether a controller can be
/// passed into the protected session on this computer. `None` while it is
/// still being asked (the question runs on a thread of its own, once; the
/// caller never waits) or when no Flatpak is used.
#[must_use]
pub fn flatpak_controller_support() -> Option<bool> {
    let flatpak = Path::new("flatpak");
    {
        let asked = FLATPAK_ASKED
            .lock()
            .unwrap_or_else(|held| held.into_inner());
        if let Some((_, known)) = asked.iter().find(|(path, _)| path == flatpak) {
            return *known;
        }
        drop(asked);
        FLATPAK_ASKED
            .lock()
            .unwrap_or_else(|held| held.into_inner())
            .push((flatpak.to_path_buf(), None));
    }
    let _ = std::thread::Builder::new()
        .name("flatpak-input-check".into())
        .spawn(|| {
            flatpak_passes_controllers(Path::new("flatpak"));
        });
    None
}

/// The words for the exhibit's page, when no controller can be used.
#[must_use]
pub fn no_controller_note() -> &'static str {
    NO_CONTROLLER_NOTE
}

/// What Flatpak's answer to the option check says: it knows `input` unless it
/// refuses the type by name. An answer that is not an error about the device
/// type at all (nothing to say) is taken as "no".
fn input_device_is_known(stderr: &str) -> bool {
    !stderr.contains("Unknown device type") && stderr.contains("not installed")
}

fn config_text(scratch: &Path, autoconfig: Option<&Path>) -> String {
    let dir = |name: &str| quoted(&scratch.join(name));
    let mut lines = vec![
        ("config_save_on_exit", "\"false\"".to_string()),
        ("savefile_directory", dir("saves")),
        ("savestate_directory", dir("states")),
        ("system_directory", dir("system")),
        ("cheat_database_path", dir("cheats")),
        ("libretro_directory", dir("cores")),
        (
            "core_options_path",
            quoted(&scratch.join("cfg/core-options.opt")),
        ),
        ("global_core_options", "\"true\"".into()),
        ("apply_cheats_after_load", "\"true\"".into()),
        ("video_fullscreen", "\"false\"".into()),
        ("cloud_sync_enable", "\"false\"".into()),
        ("ai_service_enable", "\"false\"".into()),
        ("menu_show_online_updater", "\"false\"".into()),
        ("netplay_nat_traversal", "\"false\"".into()),
        ("network_cmd_enable", "\"false\"".into()),
        ("stdin_cmd_enable", "\"false\"".into()),
        ("rewind_enable", "\"false\"".into()),
        ("run_ahead_enabled", "\"false\"".into()),
        ("content_show_netplay", "\"false\"".into()),
    ];
    if let Some(path) = autoconfig {
        lines.push(("joypad_autoconfig_dir", quoted(path)));
    }
    lines
        .into_iter()
        .map(|(k, v)| format!("{k} = {v}\n"))
        .collect()
}

/// The discovery's exact game: its bytes in the order the core wants (`None`
/// for a disc, which is read where it is) and its file type. Refused unless
/// its complete SHA-1 is the one the discovery was made on.
fn read_exact_game(
    system: &System,
    launch: &KnownLaunch,
    rom_path: &Path,
) -> Result<(Option<Vec<u8>>, String), Refusal> {
    let n64 = system.core == N64_CORE;
    // The exact ROM, by its complete SHA-1 (N64 in z64 order).
    let extension = rom_path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    // An N64 file is recognised by its first bytes; the others by their name,
    // which the core also goes by (a Game Gear game must stay `.gg`).
    if !n64 && !system.extensions.contains(&extension.as_str()) {
        return Err(Refusal::WrongFileType {
            expected: format!(".{}", system.extensions.join(", .")),
        });
    }
    let (rom, extension, found) = if system.disc {
        let found = disc_sha1(rom_path).map_err(Refusal::RomUnreadable)?;
        (None, extension, found)
    } else {
        let raw = read_capped(rom_path, MAX_ROM_BYTES).map_err(Refusal::RomUnreadable)?;
        let (rom, extension) = if n64 {
            let rom =
                to_z64(raw).ok_or_else(|| Refusal::RomUnreadable("not an N64 game file".into()))?;
            (rom, "z64".to_string())
        } else if is_nes(system.core) {
            // FCEUmm cannot read a file without its iNES header and says
            // nothing useful; refuse here in plain words. Mesen takes either.
            if system.core == NES_CORE && !raw.starts_with(b"NES\x1a") {
                return Err(Refusal::Setting(
                    "This copy of the game has no iNES header, which the FCEUmm core needs. \
                     Use a headered copy, or an exhibit made for the Mesen core."
                        .into(),
                ));
            }
            // The session's copy is always `.nes`, whatever the library calls it.
            (raw, "nes".to_string())
        } else {
            (raw, extension)
        };
        let found = game_sha1(system.core, &rom);
        (Some(rom), extension, found)
    };
    let named = launch.rom_sha1.trim().to_ascii_lowercase();
    // About half of the NES recipes name the whole file, header included.
    let whole =
        is_nes(system.core) && (rom.as_ref()).is_some_and(|rom| hex(&Sha1::digest(rom)) == named);
    if found != named && !whole {
        return Err(Refusal::RomMismatch { found });
    }
    Ok((rom, extension))
}

/// RetroArch's cheat folder for the core `launch` names, once `game` has been
/// checked to be the exact file its code was verified on. The game is only read.
pub(crate) fn cheat_folder_for_exact_game(
    launch: &KnownLaunch,
    game: &Path,
) -> Result<&'static str, Refusal> {
    launch.validate().map_err(Refusal::Launch)?;
    let system = system_of(launch)?;
    read_exact_game(system, launch, game)?;
    Ok(system.cheat_folder)
}

/// EmuWiz's own name for a catalogue system Explore can run, for records.
pub(crate) fn platform_id(system: &str) -> Option<&'static str> {
    let hint = zip_platform(system).or_else(|| {
        // Discs are never staged from an archive, so they are not in that list.
        system
            .eq_ignore_ascii_case("Sony - PlayStation")
            .then_some("psx")
    })?;
    crate::canonical_platform_for_alias(hint)
}

/// RetroArch's name for a core on Explore's fixed list, which is also the
/// name of its cheat folder.
pub(crate) fn cheat_folder(core: &str) -> Option<&'static str> {
    SYSTEMS
        .iter()
        .find(|s| s.core == core)
        .map(|s| s.cheat_folder)
}

/// Checks the exact ROM and core, then builds the disposable session and the
/// command that starts it. Starts nothing.
pub fn prepare(request: &ResearchRequest<'_>) -> Result<Prepared, Refusal> {
    use std::os::unix::fs::DirBuilderExt;
    request.launch.validate().map_err(Refusal::Launch)?;
    let want_core = request.launch.core_sha256.trim().to_ascii_lowercase();
    if want_core.len() != 64 || !want_core.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Refusal::NoCoreHash);
    }
    if request.launch.core == PCSX2 {
        return prepare_pcsx2(request);
    }
    if request.launch.core == scummvm::SCUMMVM {
        return scummvm::prepare_scummvm(request);
    }
    let system = system_of(request.launch)?;
    let n64 = system.core == N64_CORE;
    let cheat_text = match (&request.cheat, request.launch.memory.is_empty()) {
        (Some(cheat), _) => Some(cheat_text(cheat, !n64, !request.launch.cheat_after_boot)?),
        // No code string: the discovery's memory changes, written by the
        // same cheat-file renderer the Cheat Finder exports with.
        (None, false) => Some(
            crate::patch_manager::launch_memory_cht_text(
                &request.launch.core,
                "Explore memory change",
                &request.launch.memory,
                !request.launch.cheat_after_boot,
            )
            .map_err(Refusal::Setting)?,
        ),
        (None, true) => None,
    };
    // Core settings only from the finder's fixed list; bindings from ours.
    let options = request
        .launch
        .core_options
        .iter()
        .map(|(k, v)| CoreOption::from_pair(k, v))
        .collect::<Result<Vec<_>, _>>()
        .map_err(Refusal::Setting)?;
    let options = core_options_text(&options).map_err(Refusal::Setting)?;
    let bindings = bindings_text(&request.launch.input_bindings)?;

    let (rom, extension) = read_exact_game(system, request.launch, request.rom)?;
    // Another build of the core may be tried: the session is disposable and
    // the player is told. Only a saved starting point needs the very build.
    let core = read_capped(request.core, MAX_CORE_BYTES).map_err(Refusal::CoreUnreadable)?;
    let core_found = sha256_hex(&core);
    let tested_core = core_found == want_core;

    // A saved starting point is only loaded if it is exactly the named one;
    // otherwise the game starts from the beginning and the steps say how.
    let want_state = request.launch.state_sha256.trim().to_ascii_lowercase();
    let state = request
        .state
        .filter(|_| !want_state.is_empty() && tested_core)
        .and_then(|path| read_capped(path, crate::patch_manager::MAX_SESSION_STATE_BYTES).ok())
        .filter(|bytes| sha256_hex(bytes) == want_state);

    // One new private folder; every write below is inside it.
    let scratch = new_session_folder(request.scratch_parent);
    let make = |path: &Path| {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|e| Refusal::Scratch(format!("{}: {e}", path.display())))
    };
    make(&scratch)?;
    for name in [
        "home",
        "cfg",
        "cores",
        "saves",
        "states",
        "system",
        "cheats",
        "content",
        "autoconfig",
    ] {
        make(&scratch.join(name))?;
    }
    let write = |path: PathBuf, bytes: &[u8]| {
        std::fs::write(&path, bytes)
            .map_err(|e| Refusal::Scratch(format!("{}: {e}", path.display())))
    };
    // RetroArch names cheats and states after the game file it is given.
    let (stem, game) = match &rom {
        Some(rom) => {
            let stem = safe_stem(request.rom);
            let copy = scratch.join("content").join(format!("{stem}.{extension}"));
            write(copy.clone(), rom)?;
            (stem, copy)
        }
        None => {
            let original = std::fs::canonicalize(request.rom)
                .map_err(|e| Refusal::RomUnreadable(e.to_string()))?;
            // A colon would change what the sandbox rule below grants.
            let stem = original
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|_| !original.to_string_lossy().contains(':'))
                .ok_or_else(|| Refusal::RomUnreadable("its name cannot be used".into()))?;
            (stem.to_string(), original)
        }
    };
    let core_name = request
        .core
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| n.ends_with("_libretro.so"))
        .unwrap_or("core_libretro.so");
    let core_copy = scratch.join("cores").join(core_name);
    write(core_copy.clone(), &core)?;
    // The copy is what runs, so the copy is what was checked.
    if sha256_hex(&read_capped(&core_copy, MAX_CORE_BYTES).map_err(Refusal::CoreUnreadable)?)
        != core_found
    {
        return Err(Refusal::CoreChanged);
    }
    write(scratch.join("cfg/core-options.opt"), options.as_bytes())?;
    if let Some(text) = &cheat_text {
        let folder = scratch.join("cheats").join(system.cheat_folder);
        make(&folder)?;
        write(folder.join(format!("{stem}.cht")), text.as_bytes())?;
    }
    if let Some(bytes) = &state {
        write(
            scratch.join("states").join(format!("{stem}.state.auto")),
            bytes,
        )?;
    }
    // The player's controllers, filtered to game buttons (the finder's copy).
    let autoconfig = profile_source(None, request.real_home).and_then(|source| {
        copy_filtered_profiles(&source, &scratch.join("autoconfig"))
            .ok()
            .map(|_| scratch.join("autoconfig"))
    });
    let after_boot = cheat_text.is_some() && request.launch.cheat_after_boot;
    let toggle = if after_boot {
        "input_cheat_toggle = \"u\"\n"
    } else {
        ""
    };
    // The starting point sits directly in the session's state folder.
    let auto_load = if state.is_some() {
        "savestate_auto_load = \"true\"\nsort_savestates_enable = \"false\"\n\
         sort_savestates_by_content_enable = \"false\"\n"
    } else {
        ""
    };
    write(
        scratch.join("cfg/retroarch.cfg"),
        (config_text(&scratch, autoconfig.as_deref()) + &bindings + toggle + auto_load).as_bytes(),
    )?;

    let config = scratch.join("cfg/retroarch.cfg");
    let mut env: Vec<(OsString, OsString)> = request.passthrough_env.clone();
    let home = scratch.join("home");
    for (key, sub) in [
        ("HOME", ""),
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_DATA_HOME", ".local/share"),
        ("XDG_CACHE_HOME", ".cache"),
    ] {
        let path = if sub.is_empty() {
            home.clone()
        } else {
            home.join(sub)
        };
        let _ = std::fs::create_dir_all(&path);
        env.push((key.into(), path.into_os_string()));
    }
    let no_input = request
        .passthrough_env
        .iter()
        .any(|(k, _)| k == "EMUWIZ_EXPLORE_NO_INPUT");
    env.retain(|(k, _)| k != "EMUWIZ_EXPLORE_NO_INPUT");
    let mut args: Vec<OsString> = Vec::new();
    let mut controller_note: Option<&'static str> = None;
    let program = match &request.runner {
        Runner::Native { program } => program.clone(),
        Runner::Flatpak { program, user_dir } => {
            env.push(("FLATPAK_USER_DIR".into(), user_dir.clone().into_os_string()));
            for a in [
                "run".to_string(),
                "--nofilesystem=host:reset".into(),
                format!("--filesystem={}", scratch.display()),
                "--nodevice=all".into(),
                "--device=dri".into(),
                "--unshare=network".into(),
                "--nosocket=session-bus".into(),
                // Closing or killing EmuWiz must not leave the emulator running.
                "--die-with-parent".into(),
                format!("--env=HOME={}", home.display()),
                "org.libretro.RetroArch".into(),
            ] {
                args.push(a.into());
            }
            if system.disc {
                // Only this one file, and only for reading.
                let at = args.len() - 1;
                args.insert(at, format!("--filesystem={}:ro", game.display()).into());
            }
            // Controllers are shared unless the caller asks for a session
            // with no input devices (a test run beside a live controller).
            // Only where this computer's Flatpak knows the input device type:
            // an older one refuses the whole start ("Unknown device type
            // input"), and the narrowest answer there is none, not "all".
            if !no_input {
                if flatpak_passes_controllers(program) {
                    let at = args.len() - 1;
                    args.insert(at, "--device=input".into());
                } else {
                    controller_note = Some(NO_CONTROLLER_NOTE);
                }
            }
            program.clone()
        }
    };
    for a in [
        OsString::from("--config"),
        config.into_os_string(),
        "-L".into(),
        core_copy.into_os_string(),
        game.clone().into_os_string(),
    ] {
        args.push(a);
    }
    let mut instructions = request.launch.steps.clone();
    if let Some(note) = controller_note {
        instructions.insert(0, note.into());
    }
    if cheat_text.is_some() {
        let note = if after_boot {
            "The cheat starts switched off so the game can boot. Press U on the keyboard to switch \
             it on when the steps say."
        } else {
            "The cheat for this discovery is already switched on in this disposable session."
        };
        instructions.insert(0, note.into());
    }
    if state.is_none() && !want_state.is_empty() {
        let why = if tested_core {
            "The saved starting point is missing or does not match"
        } else {
            "The saved starting point only loads in the core build it was made with"
        };
        instructions.insert(
            0,
            format!("{why}, so the game starts from the beginning. Follow the steps below."),
        );
    }
    if !tested_core {
        instructions.insert(
            0,
            "Your RetroArch core is a different build from the one this was tested with, so it may \
             not work exactly as described."
                .into(),
        );
    }
    if state.is_some() {
        instructions.insert(
            0,
            "This opens straight inside the discovery; the steps below are how to get there \
             yourself."
                .into(),
        );
    }
    instructions.push(
        "This is a disposable session: your own saves, settings and game file are not touched, and \
         nothing you do here is kept."
            .into(),
    );
    Ok(Prepared {
        scratch,
        program,
        args,
        env,
        instructions,
    })
}

#[cfg(test)]
mod tests {
    /// The owner's dev.10.6 error: Flatpak 1.14.6 refuses the input device type
    /// by name. That answer, and only an answer that got as far as looking for
    /// the application, decides it.
    #[test]
    fn the_input_device_type_is_known_only_when_flatpak_does_not_refuse_it() {
        assert!(!input_device_is_known(
            "error: Unknown device type input, valid types are: dri, all, kvm, shm\n"
        ));
        assert!(input_device_is_known(
            "error: app/org.emuwiz.NoSuchApplication/x86_64/master not installed\n"
        ));
        // No answer at all (no Flatpak, a different error): nothing is added.
        assert!(!input_device_is_known(""));
        assert!(!input_device_is_known("error: something else\n"));
    }

    /// A Flatpak that is not there is "no controller", never a panic or "yes".
    #[test]
    fn a_missing_flatpak_passes_no_controller() {
        assert!(!flatpak_passes_controllers(Path::new(
            "/nonexistent/emuwiz-test/flatpak"
        )));
    }

    #[test]
    fn a_nes_file_matches_with_or_without_its_ines_header() {
        let body = vec![7u8; 64];
        let mut headered = b"NES\x1a".to_vec();
        headered.extend_from_slice(&[0u8; 12]);
        headered.extend_from_slice(&body);
        let bare = game_sha1(NES_CORE, &body);
        assert_eq!(game_sha1(NES_CORE, &headered), bare);
        // Another system never drops bytes, and a different game differs.
        assert_ne!(game_sha1("snes9x_libretro", &headered), bare);
        headered[20] ^= 1;
        assert_ne!(game_sha1(NES_CORE, &headered), bare);
    }

    /// The discoveries list names some NES games by the whole file and others by
    /// the file without its header; both are the exact game, another is not.
    #[test]
    fn a_nes_recipe_may_name_the_file_with_or_without_its_header() {
        let dir = tempfile::tempdir().unwrap();
        let game = dir.path().join("Game.nes");
        let mut file = b"NES\x1a".to_vec();
        file.extend_from_slice(&[7u8; 76]);
        std::fs::write(&game, &file).unwrap();
        for (core, folder) in [(NES_CORE, "FCEUmm"), (MESEN_CORE, "Mesen")] {
            for named in [&file[..], &file[16..]] {
                let recipe = serde_json::json!({
                    "core": core,
                    "rom_sha1": hex(&Sha1::digest(named)),
                });
                let launch: KnownLaunch = serde_json::from_value(recipe).unwrap();
                let found = cheat_folder_for_exact_game(&launch, &game);
                assert_eq!(found, Ok(folder));
                std::fs::write(&game, [&file[..], b"!"].concat()).unwrap();
                let other = cheat_folder_for_exact_game(&launch, &game);
                assert!(matches!(other, Err(Refusal::RomMismatch { .. })));
                std::fs::write(&game, &file).unwrap();
            }
        }
    }

    #[test]
    fn nes_is_a_system_explore_can_start_on_either_core() {
        let nes = SYSTEMS.iter().find(|s| s.core == NES_CORE).unwrap();
        assert_eq!(nes.cheat_folder, "FCEUmm");
        assert!(nes.extensions.contains(&"nes") && !nes.disc);
        let mesen = SYSTEMS.iter().find(|s| s.core == MESEN_CORE).unwrap();
        assert_eq!(mesen.cheat_folder, "Mesen");
        // The library's headerless copies are named .unh.
        assert!(mesen.extensions.contains(&"unh") && !mesen.disc);
        assert!(is_nes(NES_CORE) && is_nes(MESEN_CORE) && !is_nes("snes9x_libretro"));
    }

    #[test]
    fn mesen_hashes_a_nes_file_after_its_header_too() {
        let body = vec![9u8; 48];
        let mut headered = b"NES\x1a".to_vec();
        headered.extend_from_slice(&[0u8; 12]);
        headered.extend_from_slice(&body);
        assert_eq!(
            game_sha1(MESEN_CORE, &headered),
            game_sha1(MESEN_CORE, &body)
        );
    }

    #[test]
    fn every_system_explore_stages_from_a_zip_is_one_the_7z_mount_takes() {
        for system in [
            "Game Boy Advance",
            "Game Boy Color",
            "Game Boy",
            "Sega Mega Drive",
            "Sega Master System",
            "Sega Game Gear",
            "Sega 32X",
            "Nintendo 64",
            "Virtual Boy",
            "Super Nintendo",
            "Nintendo Entertainment System",
        ] {
            let hint = zip_platform(system).unwrap_or_else(|| panic!("{system}"));
            assert!(
                crate::archive_mount_stage::is_archive_mount_request(Path::new("g.7z"), hint),
                "{system} ({hint})"
            );
        }
    }

    #[test]
    fn an_unknown_system_in_a_7z_is_explained() {
        let why = stage_zipped_game("Imaginary 9000", Path::new("/g/pm.7z")).unwrap_err();
        assert!(why.contains("archived games for Imaginary 9000"), "{why}");
    }

    use super::*;

    fn zip_of(dir: &Path, name: &str, members: &[(&str, &[u8])]) -> PathBuf {
        use std::io::Write as _;
        let path = dir.join(name);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (member, bytes) in members {
            zip.start_file(*member, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    #[test]
    fn a_game_in_a_zip_is_taken_out_for_one_session_and_the_zip_is_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let game: Vec<u8> = (0..65536u32).map(|i| (i * 7 % 251) as u8).collect();
        let zip = zip_of(
            dir.path(),
            "Some Game (USA).zip",
            &[("Some Game (USA).gb", &game)],
        );
        let before = std::fs::read(&zip).unwrap();
        let staged = stage_zipped_game("Nintendo - Game Boy", &zip).unwrap();
        let path = staged.path().to_path_buf();
        // The staged file is the member itself, so its hash is the game's.
        assert_eq!(
            hex(&Sha1::digest(std::fs::read(&path).unwrap())),
            hex(&Sha1::digest(&game))
        );
        assert_eq!(path.extension().unwrap(), "gb");
        assert_eq!(std::fs::read(&zip).unwrap(), before);
        drop(staged);
        assert!(
            !path.exists(),
            "the temporary copy must go with the session"
        );
    }

    #[test]
    fn a_zip_without_one_game_or_for_another_system_is_explained() {
        let dir = tempfile::tempdir().unwrap();
        let two = zip_of(
            dir.path(),
            "two.zip",
            &[("a.gb", &[1u8; 4096]), ("b.gb", &[2u8; 4096])],
        );
        let message = stage_zipped_game("Nintendo - Game Boy", &two).unwrap_err();
        assert!(message.contains("multiple candidate"), "{message}");
        let message = stage_zipped_game("Sony - PlayStation", &two).unwrap_err();
        assert!(message.contains("cannot open archived games"), "{message}");
    }

    #[test]
    fn catalogue_systems_map_to_the_platform_zipped_games_are_staged_under() {
        assert_eq!(zip_platform("Nintendo - Game Boy Advance"), Some("gba"));
        assert_eq!(zip_platform("Nintendo - Game Boy Color"), Some("gbc"));
        assert_eq!(zip_platform("Nintendo - Game Boy"), Some("gb"));
        assert_eq!(
            zip_platform("Sega - Mega Drive - Genesis"),
            Some("megadrive")
        );
        assert_eq!(zip_platform("Sega - Master System - Mark III"), Some("sms"));
        assert_eq!(
            zip_platform("Nintendo - Super Nintendo Entertainment System"),
            Some("snes")
        );
        assert_eq!(
            zip_platform("Nintendo - Nintendo Entertainment System"),
            Some("nes")
        );
        assert_eq!(zip_platform("Sony - PlayStation 2"), None);
    }

    struct World {
        _dir: tempfile::TempDir,
        parent: PathBuf,
        rom: PathBuf,
        core: PathBuf,
        launch: KnownLaunch,
        z64: Vec<u8>,
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("scratch");
        std::fs::create_dir(&parent).unwrap();
        let mut z64 = vec![0x80, 0x37, 0x12, 0x40];
        z64.extend((0..4092u32).map(|i| (i % 251) as u8));
        let rom = dir.path().join("Paper Mario (USA).z64");
        std::fs::write(&rom, &z64).unwrap();
        let core = dir.path().join("parallel_n64_libretro.so");
        std::fs::write(&core, b"a pretend core").unwrap();
        let launch = KnownLaunch {
            core: "parallel_n64_libretro".into(),
            core_version: "2.0-rc2".into(),
            core_options: [("parallel-n64-rspplugin".to_string(), "cxd4".to_string())].into(),
            input_bindings: vec![],
            rom_sha1: hex(&Sha1::digest(&z64)),
            core_sha256: sha256_hex(b"a pretend core"),
            cheat_after_boot: false,
            state_sha256: String::new(),
            verified_with: "RetroArch 1.22.2".into(),
            steps: vec!["Hold L+R".into()],
            needs: vec![],
            machine: String::new(),
            methods: vec![],
            memory: vec![],
        };
        World {
            _dir: dir,
            parent,
            rom,
            core,
            launch,
            z64,
        }
    }

    fn request<'a>(w: &'a World, cheat: Option<ResearchCheat<'a>>) -> ResearchRequest<'a> {
        ResearchRequest {
            launch: &w.launch,
            cheat,
            rom: &w.rom,
            core: &w.core,
            state: None,
            runner: Runner::Native {
                program: "/usr/bin/retroarch".into(),
            },
            scratch_parent: &w.parent,
            real_home: None,
            passthrough_env: vec![("DISPLAY".into(), ":0".into())],
        }
    }

    const CHEAT: ResearchCheat<'static> = ResearchCheat {
        description: "Paper Mario map warp: tst_01",
        code: "800A0000+81000001",
    };

    #[test]
    fn a_session_is_built_in_one_private_folder_and_the_originals_are_untouched() {
        let w = world();
        let (rom_before, core_before) = (
            std::fs::read(&w.rom).unwrap(),
            std::fs::read(&w.core).unwrap(),
        );
        let prepared = prepare(&request(&w, Some(CHEAT))).unwrap();
        assert_eq!(std::fs::read(&w.rom).unwrap(), rom_before);
        assert_eq!(std::fs::read(&w.core).unwrap(), core_before);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&prepared.scratch)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert!(prepared.scratch.starts_with(&w.parent));
        // Every path the command names is inside the session folder.
        for arg in &prepared.args {
            let text = arg.to_string_lossy();
            if text.starts_with('/') {
                assert!(
                    text.starts_with(&*prepared.scratch.to_string_lossy()),
                    "{text}"
                );
            }
        }
        let env = |k: &str| {
            prepared
                .env
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| PathBuf::from(v))
        };
        assert!(env("HOME").unwrap().starts_with(&prepared.scratch));
        assert!(
            env("XDG_CONFIG_HOME")
                .unwrap()
                .starts_with(&prepared.scratch)
        );
        assert_eq!(env("DISPLAY"), Some(PathBuf::from(":0")));
        let config = std::fs::read_to_string(prepared.scratch.join("cfg/retroarch.cfg")).unwrap();
        assert!(config.contains("config_save_on_exit = \"false\""));
        assert!(config.contains("apply_cheats_after_load = \"true\""));
        assert!(config.contains(&format!(
            "savefile_directory = \"{}",
            prepared.scratch.display()
        )));
        assert!(!config.contains("/.config/retroarch"));
    }

    #[test]
    fn only_the_chosen_cheat_is_enabled_in_a_fresh_file_each_time() {
        let w = world();
        let one = prepare(&request(&w, Some(CHEAT))).unwrap();
        let two = prepare(&request(&w, Some(CHEAT))).unwrap();
        assert_ne!(one.scratch, two.scratch, "a session folder is never reused");
        let cht = one
            .scratch
            .join("cheats/ParaLLEl N64/Paper Mario (USA).cht");
        let text = std::fs::read_to_string(cht).unwrap();
        assert_eq!(text.matches("_enable = true").count(), 1);
        assert!(text.contains("cheat0_code = \"800A0000+81000001\""));
        let core_options =
            std::fs::read_to_string(one.scratch.join("cfg/core-options.opt")).unwrap();
        assert_eq!(core_options, "parallel-n64-rspplugin = \"cxd4\"\n");
        // Without a cheat there is no cheat file at all.
        let none = prepare(&request(&w, None)).unwrap();
        assert!(!none.scratch.join("cheats/ParaLLEl N64").exists());
    }

    #[test]
    fn a_cheat_that_could_carry_anything_else_is_refused() {
        let w = world();
        for (desc, code) in [
            ("ok", "80 0A\n"),
            ("quote\"", "800A0000"),
            ("ok", "800A0000\" cheat1_enable = \"true"),
            ("", "800A0000"),
            ("ok", ""),
        ] {
            let cheat = ResearchCheat {
                description: desc,
                code,
            };
            assert_eq!(
                prepare(&request(&w, Some(cheat))).unwrap_err(),
                Refusal::BadCheat,
                "{desc}/{code}"
            );
        }
        assert_eq!(
            std::fs::read_dir(&w.parent).unwrap().count(),
            0,
            "nothing was created"
        );
    }

    #[test]
    fn another_version_of_the_game_never_starts_and_creates_nothing() {
        let mut w = world();
        let mut other = w.z64.clone();
        other[100] ^= 1;
        std::fs::write(&w.rom, &other).unwrap();
        assert!(matches!(
            prepare(&request(&w, None)),
            Err(Refusal::RomMismatch { .. })
        ));
        std::fs::write(&w.rom, &w.z64).unwrap();
        // A partial or missing hash is never enough.
        w.launch.rom_sha1 = w.launch.rom_sha1[..8].to_string();
        assert_eq!(
            prepare(&request(&w, None)).unwrap_err(),
            Refusal::Launch(KnownLaunchRefusal::RomHash)
        );
        w.launch.rom_sha1 = hex(&Sha1::digest(&w.z64));
        w.launch.core_sha256 = String::new();
        assert_eq!(
            prepare(&request(&w, None)).unwrap_err(),
            Refusal::NoCoreHash
        );
        w.launch.core_sha256 = sha256_hex(b"a pretend core")[..16].to_string();
        assert_eq!(
            prepare(&request(&w, None)).unwrap_err(),
            Refusal::NoCoreHash
        );
        assert_eq!(
            std::fs::read_dir(&w.parent).unwrap().count(),
            0,
            "nothing was created"
        );
    }

    #[test]
    fn a_swapped_byte_order_file_is_the_same_game() {
        let w = world();
        let mut v64 = w.z64.clone();
        v64.chunks_exact_mut(2).for_each(|c| c.swap(0, 1));
        std::fs::write(&w.rom, &v64).unwrap();
        let prepared = prepare(&request(&w, None)).unwrap();
        let copy = std::fs::read(prepared.scratch.join("content/Paper Mario (USA).z64")).unwrap();
        assert_eq!(copy, w.z64, "the copy is in z64 order");
        assert_eq!(
            std::fs::read(&w.rom).unwrap(),
            v64,
            "the original is as it was"
        );
        assert_eq!(to_z64(vec![1, 2, 3, 4]), None);
    }

    #[test]
    fn settings_and_bindings_come_only_from_the_fixed_lists() {
        let mut w = world();
        w.launch
            .core_options
            .insert("parallel-n64-pak1".into(), "memory".into());
        w.launch.input_bindings =
            vec![[("input_player1_l_x_plus".to_string(), "right".to_string())].into()];
        let ok = prepare(&request(&w, None)).unwrap();
        let config = std::fs::read_to_string(ok.scratch.join("cfg/retroarch.cfg")).unwrap();
        assert!(config.contains("input_player1_l_x_plus = \"right\""));
        for (key, value) in [("core_options_path", "/real"), ("parallel-n64-pak1", "x")] {
            w.launch.core_options.insert(key.into(), value.into());
            assert!(
                matches!(
                    prepare(&request(&w, None)),
                    Err(Refusal::Setting(_)) | Err(Refusal::Launch(_))
                ),
                "{key}"
            );
            w.launch.core_options.remove(key);
        }
        for (key, value) in [
            ("input_player1_a", "right"),
            ("input_player1_l_x_plus", "x\nnetwork_cmd_enable = \"true"),
        ] {
            w.launch.input_bindings = vec![[(key.to_string(), value.to_string())].into()];
            assert!(
                matches!(prepare(&request(&w, None)), Err(Refusal::Setting(_))),
                "{key}"
            );
        }
        let _ = std::fs::read_dir(&w.parent);
    }

    #[test]
    fn the_flatpak_runs_with_the_session_as_its_only_folder() {
        let w = world();
        let mut req = request(&w, None);
        req.runner = Runner::Flatpak {
            program: "/usr/bin/flatpak".into(),
            user_dir: "/home/x/.local/share/flatpak".into(),
        };
        let prepared = prepare(&req).unwrap();
        let args: Vec<String> = prepared
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"--nofilesystem=host:reset".to_string()));
        assert!(args.contains(&"--unshare=network".to_string()));
        assert!(args.contains(&"--die-with-parent".to_string()));
        assert!(
            args.iter()
                .any(|a| a == &format!("--filesystem={}", prepared.scratch.display()))
        );
        assert!(args.iter().any(|a| a == "org.libretro.RetroArch"));
        let user_dir = prepared
            .env
            .iter()
            .find(|(k, _)| k == "FLATPAK_USER_DIR")
            .unwrap();
        assert_eq!(user_dir.1, "/home/x/.local/share/flatpak");
    }

    /// The test world with its game and core swapped for another system's.
    fn world_for(core: &str, file_name: &str) -> World {
        let mut w = world();
        let rom = w.rom.with_file_name(file_name);
        let bytes: Vec<u8> = (0..4096u32).map(|i| (i % 249) as u8).collect();
        std::fs::write(&rom, &bytes).unwrap();
        w.rom = rom;
        w.launch.core = core.into();
        w.launch.core_options = Default::default();
        w.launch.rom_sha1 = hex(&Sha1::digest(&bytes));
        w
    }

    fn memory_one(address: u32, kind: &str) -> crate::patch_manager::LaunchMemory {
        crate::patch_manager::LaunchMemory {
            region: "ram".into(),
            address,
            ty: "u8".into(),
            value: 99,
            kind: kind.into(),
        }
    }

    #[test]
    fn a_memory_discovery_gets_its_cheat_file_with_no_code_string() {
        let mut w = world_for("gambatte_libretro", "Kirby.gbc");
        w.launch.memory = vec![memory_one(0x0f00, "freeze")];
        let prepared = prepare(&request(&w, None)).unwrap();
        let text =
            std::fs::read_to_string(prepared.scratch.join("cheats/Gambatte/Kirby.cht")).unwrap();
        assert!(text.contains("cheat0_handler = \"1\""), "{text}");
        assert!(text.contains("cheat0_address = \"3840\""), "{text}");
        assert!(text.contains("cheat0_enable = \"true\""), "{text}");
        // Only the disposable copy changed; the player's game file did not.
        assert_eq!(std::fs::read(&w.rom).unwrap().len(), 4096);
    }

    #[test]
    fn a_memory_discovery_on_a_core_that_is_not_verified_is_refused_plainly() {
        let mut w = world_for("snes9x_libretro", "Mario.sfc");
        w.launch.memory = vec![memory_one(1, "freeze")];
        let refused = prepare(&request(&w, None)).err().unwrap();
        assert!(
            refused.explain().contains("this emulator core"),
            "{}",
            refused.explain()
        );
        let mut w = world_for("gambatte_libretro", "Kirby.gbc");
        w.launch.memory = vec![memory_one(1, "set-once")];
        let refused = prepare(&request(&w, None)).err().unwrap();
        assert!(
            refused.explain().contains("only once"),
            "{}",
            refused.explain()
        );
    }

    #[test]
    fn each_other_system_runs_its_exact_file_with_its_own_cheat_folder() {
        for (core, file, folder, code) in [
            (
                "genesis_plus_gx_libretro",
                "Ristar.md",
                "Genesis Plus GX",
                "ATBT-AA5G+2LGA-L5EW",
            ),
            (
                "genesis_plus_gx_libretro",
                "Columns.gg",
                "Genesis Plus GX",
                "00C123:0001",
            ),
            ("gambatte_libretro", "Kirby.gbc", "Gambatte", "01013BD0"),
            ("mgba_libretro", "Riviera.gba", "mGBA", "3200AEC8 0003"),
            ("snes9x_libretro", "Mario.sfc", "Snes9x", "00CC84F0"),
        ] {
            let w = world_for(core, file);
            let cheat = ResearchCheat {
                description: "A hidden menu",
                code,
            };
            let prepared = prepare(&request(&w, Some(cheat))).unwrap();
            let copy = prepared.scratch.join("content").join(file);
            assert_eq!(
                std::fs::read(&copy).unwrap(),
                std::fs::read(&w.rom).unwrap(),
                "{core}"
            );
            let stem = w.rom.file_stem().unwrap().to_str().unwrap();
            let cht = prepared
                .scratch
                .join("cheats")
                .join(folder)
                .join(format!("{stem}.cht"));
            assert!(
                std::fs::read_to_string(cht).unwrap().contains(code),
                "{core}"
            );
        }
    }

    #[test]
    fn other_systems_refuse_a_wrong_hash_file_type_or_core() {
        let mut w = world_for("genesis_plus_gx_libretro", "Ristar.md");
        w.launch.rom_sha1 = "0".repeat(40);
        assert!(matches!(
            prepare(&request(&w, None)),
            Err(Refusal::RomMismatch { .. })
        ));
        for (core, file) in [
            ("genesis_plus_gx_libretro", "Ristar.zip"),
            ("mgba_libretro", "Ristar.md"),
        ] {
            let w = world_for(core, file);
            assert!(matches!(
                prepare(&request(&w, None)),
                Err(Refusal::WrongFileType { .. })
            ));
        }
        let w = world_for("mednafen_saturn_libretro", "Game.bin");
        assert!(matches!(
            prepare(&request(&w, None)),
            Err(Refusal::UnsupportedCore(_))
        ));
        assert!(
            !w.parent.read_dir().unwrap().any(|_| true),
            "nothing was written"
        );
    }

    #[test]
    fn n64_codes_stay_hexadecimal_only() {
        let w = world();
        let cheat = ResearchCheat {
            description: "Not an N64 code",
            code: "ATBT-AA5G",
        };
        assert_eq!(
            prepare(&request(&w, Some(cheat))).unwrap_err(),
            Refusal::BadCheat
        );
    }

    #[test]
    fn a_cheat_that_would_stop_the_boot_starts_off_with_a_key_to_switch_it_on() {
        let mut w = world_for("genesis_plus_gx_libretro", "Circus.md");
        w.launch.cheat_after_boot = true;
        let cheat = ResearchCheat {
            description: "Test mode",
            code: "00BDA2:0000",
        };
        let prepared = prepare(&request(&w, Some(cheat))).unwrap();
        let cht = prepared.scratch.join("cheats/Genesis Plus GX/Circus.cht");
        assert!(
            std::fs::read_to_string(cht)
                .unwrap()
                .contains("cheat0_enable = false")
        );
        let config = std::fs::read_to_string(prepared.scratch.join("cfg/retroarch.cfg")).unwrap();
        assert!(config.contains("input_cheat_toggle = \"u\""));
        assert!(prepared.instructions[0].contains("Press U"));
    }

    #[test]
    fn a_saved_starting_point_loads_only_when_it_is_exactly_the_named_one() {
        let mut w = world_for("genesis_plus_gx_libretro", "Zone.md");
        let file = w.rom.with_file_name("session.state");
        std::fs::write(&file, b"a starting point").unwrap();
        w.launch.state_sha256 = sha256_hex(b"a starting point");
        let mut wanted = request(&w, None);
        wanted.state = Some(&file);
        let prepared = prepare(&wanted).unwrap();
        let loaded = prepared.scratch.join("states/Zone.state.auto");
        assert_eq!(std::fs::read(loaded).unwrap(), b"a starting point");
        let config = std::fs::read_to_string(prepared.scratch.join("cfg/retroarch.cfg")).unwrap();
        assert!(config.contains("savestate_auto_load = \"true\""));
        std::fs::write(&file, b"something else").unwrap();
        let fallback = prepare(&wanted).unwrap();
        assert!(!fallback.scratch.join("states/Zone.state.auto").exists());
        assert!(fallback.instructions[0].contains("Follow the steps"));
    }

    #[test]
    fn another_core_build_starts_with_a_notice_and_without_the_saved_start() {
        let mut w = world_for("genesis_plus_gx_libretro", "Zone.md");
        let file = w.rom.with_file_name("session.state");
        std::fs::write(&file, b"a starting point").unwrap();
        w.launch.state_sha256 = sha256_hex(b"a starting point");
        std::fs::write(&w.core, b"an updated core").unwrap();
        let mut wanted = request(&w, None);
        wanted.state = Some(&file);
        let prepared = prepare(&wanted).unwrap();
        assert!(prepared.instructions[0].contains("different build"));
        assert!(prepared.instructions[1].contains("only loads in the core build"));
        assert!(!prepared.scratch.join("states/Zone.state.auto").exists());
        let cores = prepared.scratch.join("cores");
        let copied = std::fs::read_dir(cores).unwrap().next().unwrap().unwrap();
        assert_eq!(std::fs::read(copied.path()).unwrap(), b"an updated core");
    }

    #[test]
    fn a_ps2_session_has_its_own_cards_and_only_reads_the_disc() {
        let w = world_for("pcsx_rearmed_libretro", "Colossus.iso");
        let mut launch = w.launch.clone();
        launch.core = "pcsx2".into();
        launch.core_sha256 = "ab".repeat(32);
        let bios = std::fs::read(&w.core).unwrap();
        launch
            .core_options
            .insert("bios-sha1".into(), hex(&Sha1::digest(&bios)));
        let state = w.rom.with_file_name("start.state");
        std::fs::write(&state, b"state").unwrap();
        launch.state_sha256 = sha256_hex(b"state");
        let mut wanted = request(&w, None);
        wanted.launch = &launch;
        wanted.state = Some(&state);
        assert!(matches!(prepare(&wanted), Err(Refusal::Setting(_))));
        wanted.runner = Runner::Flatpak {
            program: "/usr/bin/flatpak".into(),
            user_dir: "/home/x/.local/share/flatpak".into(),
        };
        let prepared = prepare(&wanted).unwrap();
        let text = |a: &OsString| a.to_string_lossy().into_owned();
        let args: Vec<String> = prepared.args.iter().map(text).collect();
        let original = std::fs::canonicalize(&w.rom).unwrap();
        assert!(args.contains(&format!("--filesystem={}:ro", original.display())));
        assert!(args.contains(&"--nofilesystem=host:reset".to_string()));
        // Killing EmuWiz must not leave the emulator running.
        assert!(args.contains(&"--die-with-parent".to_string()));
        assert!(args.contains(&"-statefile".to_string()));
        let ini =
            std::fs::read_to_string(prepared.scratch.join("pcsx2/PCSX2/inis/PCSX2.ini")).unwrap();
        assert!(ini.contains(&format!(
            "MemoryCards = {}/pcsx2/memcards",
            prepared.scratch.display()
        )));
        std::fs::write(&state, b"other").unwrap();
        let fallback = prepare(&wanted).unwrap();
        assert!(!fallback.args.contains(&OsString::from("-statefile")));
        assert!(fallback.instructions[0].contains("Follow the steps"));
    }

    #[test]
    fn a_disc_is_read_where_it_is_and_granted_read_only() {
        let w = world_for("pcsx_rearmed_libretro", "Winks.chd");
        let mut wanted = request(&w, None);
        wanted.runner = Runner::Flatpak {
            program: "/usr/bin/flatpak".into(),
            user_dir: "/home/x/.local/share/flatpak".into(),
        };
        let before = std::fs::read(&w.rom).unwrap();
        let prepared = prepare(&wanted).unwrap();
        let original = std::fs::canonicalize(&w.rom).unwrap();
        assert!(prepared.args.contains(&original.clone().into_os_string()));
        let grant = OsString::from(format!("--filesystem={}:ro", original.display()));
        assert!(prepared.args.contains(&grant));
        assert_eq!(
            prepared.scratch.join("content").read_dir().unwrap().count(),
            0
        );
        assert_eq!(std::fs::read(&w.rom).unwrap(), before);
    }
}
