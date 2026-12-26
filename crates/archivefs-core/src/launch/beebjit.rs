//! BBC Micro launch through beebjit.
//!
//! Contract, read from beebjit's source (`main.c`, `disc.c`, `config.c`) and
//! checked against an installed build:
//!
//! * It reads no configuration file and writes none, so nothing a person set
//!   up elsewhere can be inherited or changed.
//! * ROMs are opened relative to the working directory (`roms/os12.rom`, ...),
//!   so it must be started inside a folder that has them. EmuWiz never
//!   supplies or copies a ROM.
//! * A disc is opened read-only and write-protected unless `-mutable` and
//!   `-writeable` are given. With both, a track the game changed is written
//!   to the file as soon as the drive moves on or stops, not at exit
//!   (measured: the file held a saved value two seconds after `CLOSE#`, and
//!   still did when beebjit was then killed).
//! * The game saves onto a private copy of its disc that EmuWiz keeps between
//!   sessions ([`super::game_working_copy`]). The game file is only read; a
//!   disc in a ZIP is taken out of it first.
//! * The disc format is chosen by the file extension.
//!
//! The machine is a Model B with one 16K sideways RAM bank (`-swram 4`). Every
//! disc of a 298-disc collection that starts on a plain Model B also starts on
//! it, and the six that stop with "sideways RAM required" start too. A Master
//! (`-master`) is not used: it breaks games written for the Model B.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};

use super::game_working_copy::{History, KeptDisk, keep_disk_for_row_as, names_in_history};
use super::process_spawn::{PreparedProcessCommand, WatchedProcess, spawn_watched_process};
use crate::memory_card_inventory::restore_guard::{CardLeaseAttempt, CardWriteLease};
use crate::safe_read::{TrustedRoots, open_bounded_read};
use crate::save_snapshots::SaveArtifactType;
use crate::save_snapshots::history::default_closure_observer;
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider, ResolvedSaveGame,
};

pub const ADAPTER_ID: &str = "beebjit";
pub const PLATFORM_ID: &str = "BBC Micro";
const EXECUTABLE: &str = "beebjit";

/// The ROMs a Model B with the default disc controller needs.
pub const REQUIRED_ROMS: [&str; 3] = ["roms/os12.rom", "roms/basic.rom", "roms/DFS-0.9.rom"];

/// Where beebjit comes from, and where a person is told to put it.
pub const OFFICIAL_SOURCE: &str = "https://github.com/scarybeasts/beebjit";
pub const INSTALL_FOLDER: &str = "Applications/beebjit";

const SECTOR: usize = 256;
/// Two 80-track sides.
pub const MAX_DISC_BYTES: u64 = 2 * 800 * SECTOR as u64;
/// A ZIP around one disc image; far above any real one.
const MAX_ZIP_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ZIP_MEMBERS: usize = 64;
/// Read-only copies an earlier EmuWiz made for each start are cleared when old.
const SESSION_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscKind {
    Ssd,
    Dsd,
}

impl DiscKind {
    fn from_name(name: &str) -> Option<Self> {
        let extension = Path::new(name).extension()?.to_str()?;
        if extension.eq_ignore_ascii_case("ssd") {
            Some(Self::Ssd)
        } else if extension.eq_ignore_ascii_case("dsd") {
            Some(Self::Dsd)
        } else {
            None
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Ssd => "ssd",
            Self::Dsd => "dsd",
        }
    }
}

/// One catalogue entry, with the address BASIC or the OS would start it at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscFile {
    pub directory: char,
    pub name: String,
    pub execution: u32,
}

impl DiscFile {
    /// What a person types to start this file: a BASIC program is entered
    /// inside the language ROM, anything else runs as machine code.
    pub fn start_command(&self) -> String {
        let name = if self.directory == '$' {
            self.name.clone()
        } else {
            format!("{}.{}", self.directory, self.name)
        };
        if matches!(self.execution & 0xffff, 0x8000..=0xbfff) {
            format!("CHAIN\"{name}\"")
        } else {
            format!("*RUN {name}")
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disc {
    pub kind: DiscKind,
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub title: String,
    /// The catalogue's `*OPT 4` value.
    pub boot_option: u8,
    pub files: Vec<DiscFile>,
}

impl Disc {
    /// Whether Shift+Break starts this disc by itself.
    pub fn starts_itself(&self) -> bool {
        self.boot_option != 0
            && self
                .files
                .iter()
                .any(|f| f.directory == '$' && f.name.eq_ignore_ascii_case("!BOOT"))
    }

    /// What to type when the disc does not start itself.
    pub fn manual_commands(&self) -> Vec<String> {
        if self.starts_itself() {
            return Vec::new();
        }
        self.files.iter().map(DiscFile::start_command).collect()
    }
}

const SECTORS_PER_TRACK: usize = 10;

/// Strict Acorn DFS catalogue check that, unlike [`crate::disk_format`]'s
/// full-size one, accepts images trimmed after their last used sector (the
/// usual form of a distributed `.ssd`).
fn parse_catalogue(bytes: &[u8], kind: DiscKind) -> Result<(String, u8, Vec<DiscFile>), String> {
    let invalid = |why: &str| format!("this is not a valid Acorn DFS disc: {why}");
    if bytes.len() < 2 * SECTOR {
        return Err(invalid("the catalogue is missing"));
    }
    let count = usize::from(bytes[0x105]);
    if !count.is_multiple_of(8) || count > 31 * 8 {
        return Err(invalid("the file count is impossible"));
    }
    let option = bytes[0x106];
    let sectors = usize::from(option & 3) << 8 | usize::from(bytes[0x107]);
    if !matches!(sectors, 400 | 800) {
        return Err(invalid("it declares neither 40 nor 80 tracks"));
    }
    let sides = if kind == DiscKind::Dsd { 2 } else { 1 };
    if bytes.len() > sides * sectors.max(800) * SECTOR {
        return Err(invalid("it is larger than the disc it describes"));
    }
    let printable = |b: u8| (0x20..0x7f).contains(&(b & 0x7f));
    let mut files = Vec::with_capacity(count / 8);
    for entry in (0..count).step_by(8) {
        let name = &bytes[8 + entry..8 + entry + 7];
        let directory = bytes[8 + entry + 7] & 0x7f;
        let info = &bytes[SECTOR + 8 + entry..SECTOR + 8 + entry + 8];
        if !name.iter().copied().all(printable) || !printable(directory) {
            return Err(invalid("a file name is unreadable"));
        }
        let high = usize::from(info[6]);
        let start = (high & 3) << 8 | usize::from(info[7]);
        let length = (high >> 4 & 3) << 16 | usize::from(info[5]) << 8 | usize::from(info[4]);
        let end = start + length.div_ceil(SECTOR);
        if start < 2 || end > sectors {
            return Err(invalid("a file lies outside the disc"));
        }
        // The file's data must really be there. (Some trimmed images lose
        // only the last sector's padding.) A double-sided image interleaves
        // the sides track by track, so side 0's track `t` is stored at
        // physical track `2t`; its last byte is checked where it is stored.
        if length > 0 {
            let last = start * SECTOR + length - 1;
            let sector = last / SECTOR;
            let stored = match kind {
                DiscKind::Ssd => sector,
                DiscKind::Dsd => {
                    sector / SECTORS_PER_TRACK * 2 * SECTORS_PER_TRACK + sector % SECTORS_PER_TRACK
                }
            };
            if stored * SECTOR + last % SECTOR >= bytes.len() {
                return Err(invalid("the image is cut short"));
            }
        }
        files.push(DiscFile {
            directory: char::from(directory),
            name: name
                .iter()
                .map(|b| char::from(b & 0x7f))
                .collect::<String>()
                .trim_end()
                .to_string(),
            execution: u32::from(info[2])
                | u32::from(info[3]) << 8
                | u32::from(high as u8 >> 6) << 16,
        });
    }
    if files.is_empty() {
        return Err(invalid("it contains no files"));
    }
    let title: String = bytes[..8]
        .iter()
        .chain(&bytes[0x100..0x104])
        .map(|b| b & 0x7f)
        .take_while(|b| *b != 0)
        .filter(|b| printable(*b))
        .map(char::from)
        .collect();
    Ok((title.trim().to_string(), option >> 4 & 3, files))
}

fn read_bounded(mut reader: impl Read, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("the disc could not be read: {e}"))?;
    if bytes.len() as u64 > limit {
        return Err("the disc image is larger than any BBC Micro disc".into());
    }
    Ok(bytes)
}

/// Whether `path` is a ZIP holding exactly one valid DFS disc, asked as
/// BBC Micro. It says nothing about which machine the disc is for: the
/// Electron shares the structure. The answer is cached by the file's stamp.
pub fn is_zipped_disc(path: &Path, platform_id: &str) -> bool {
    use std::collections::HashMap;
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Mutex, OnceLock};
    type Stamp = (u64, u64, u64, i64, i64);
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Stamp, bool)>>> = OnceLock::new();
    if platform_id != PLATFORM_ID
        || !path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        return false;
    }
    let Ok(m) = std::fs::symlink_metadata(path) else {
        return false;
    };
    let stamp = (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec());
    let cache = CACHE.get_or_init(Default::default);
    if let Ok(map) = cache.lock()
        && let Some((seen, answer)) = map.get(path)
        && *seen == stamp
    {
        return *answer;
    }
    let answer = read_disc(path).is_ok();
    if let Ok(mut map) = cache.lock() {
        if map.len() >= 256 {
            map.clear();
        }
        map.insert(path.to_path_buf(), (stamp, answer));
    }
    answer
}

/// Whether the file name is one this route reads: a disc image, or a ZIP that
/// may hold one.
pub fn is_candidate_path(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| {
            DiscKind::from_name(name).is_some()
                || Path::new(name)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
        })
}

/// Reads and validates the one disc at `path`, which may be a ZIP holding
/// exactly one disc image. Never writes.
pub fn read_disc(path: &Path) -> Result<Disc, String> {
    let file: File = open_bounded_read(path, &TrustedRoots::none())
        .map_err(|e| e.detail())?
        .into_file();
    let length = file.metadata().map_err(|e| e.to_string())?.len();
    let name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or("the file name is not readable text")?;
    let (kind, bytes) = match DiscKind::from_name(name) {
        Some(kind) => (kind, read_bounded(file, MAX_DISC_BYTES)?),
        None => {
            if length > MAX_ZIP_BYTES {
                return Err("the ZIP is larger than any BBC Micro disc".into());
            }
            read_zip_member(file)?
        }
    };
    let (title, boot_option, files) = parse_catalogue(&bytes, kind)?;
    let sha256 = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(Disc {
        kind,
        bytes,
        sha256,
        title,
        boot_option,
        files,
    })
}

fn read_zip_member(file: File) -> Result<(DiscKind, Vec<u8>), String> {
    let mut archive =
        crate::zip_open::open_zip_for_use(file).map_err(|e| format!("invalid ZIP: {e}"))?;
    if archive.len() > MAX_ZIP_MEMBERS {
        return Err("the ZIP holds too many files".into());
    }
    let mut found = None;
    for index in 0..archive.len() {
        let member = archive
            .by_index(index)
            .map_err(|e| format!("invalid ZIP: {e}"))?;
        let name = crate::zip_member_name::owned(member.name()).map_err(|e| e.to_string())?;
        if let Some(kind) = DiscKind::from_name(&name) {
            if found.is_some() {
                return Err(
                    "this ZIP holds more than one disc; EmuWiz cannot tell which one starts the game"
                        .into(),
                );
            }
            found = Some((index, kind));
        }
    }
    let (index, kind) = found.ok_or("this ZIP holds no BBC Micro disc image (.ssd or .dsd)")?;
    let member = archive
        .by_index(index)
        .map_err(|e| format!("invalid ZIP: {e}"))?;
    Ok((kind, read_bounded(member, MAX_DISC_BYTES)?))
}

/// beebjit and the folder it must be started in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub executable: PathBuf,
    /// Holds `roms/`.
    pub working_directory: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallationError {
    NotInstalled,
    /// beebjit is here, but no folder with the machine's ROMs is.
    RomsNotFound {
        executable: PathBuf,
    },
    /// More than one beebjit is installed and none is chosen.
    Several {
        executables: Vec<PathBuf>,
    },
}

impl InstallationError {
    pub fn explanation(&self) -> String {
        match self {
            Self::NotInstalled => format!(
                "beebjit, the BBC Micro emulator EmuWiz uses, is not installed. Its official home is {OFFICIAL_SOURCE}, where its author explains how to build it. Put the finished `beebjit` program, with its `roms` folder beside it, in {INSTALL_FOLDER} in your home folder, then re-check. EmuWiz does not supply the BBC's ROMs."
            ),
            Self::Several { executables } => format!(
                "More than one beebjit is installed ({}). Choose the one to use in Emulator Setup (\"Use this installation\"); EmuWiz will not pick one by name.",
                executables
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::RomsNotFound { executable } => format!(
                "beebjit was found at {}, but the BBC's ROMs were not ({}). They belong in beebjit's own `roms` folder: put that folder beside the program, or in {INSTALL_FOLDER} in your home folder, then re-check. beebjit's official home is {OFFICIAL_SOURCE}. EmuWiz does not supply these ROMs.",
                executable.display(),
                REQUIRED_ROMS.join(", ")
            ),
        }
    }
}

fn has_roms(directory: &Path) -> bool {
    REQUIRED_ROMS
        .iter()
        .all(|rom| std::fs::metadata(directory.join(rom)).is_ok_and(|m| m.is_file() && m.len() > 0))
}

fn is_executable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Finds beebjit in `search` (in order) and then a ROM folder: beside the
/// program (links followed), else one of `rom_roots`.
pub fn discover_in(
    search: &[PathBuf],
    rom_roots: &[PathBuf],
) -> Result<Installation, InstallationError> {
    let mut found = None;
    for directory in search.iter().filter(|d| d.is_absolute()) {
        let executable = directory.join(EXECUTABLE);
        if !is_executable(&executable) {
            continue;
        }
        let beside = std::fs::canonicalize(&executable)
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        if let Some(working_directory) = beside
            .into_iter()
            .chain(rom_roots.iter().cloned())
            .find(|d| d.is_absolute() && has_roms(d))
        {
            return Ok(Installation {
                executable,
                working_directory,
            });
        }
        found.get_or_insert(executable);
    }
    Err(match found {
        Some(executable) => InstallationError::RomsNotFound { executable },
        None => InstallationError::NotInstalled,
    })
}

pub fn discover() -> Result<Installation, InstallationError> {
    let mut search: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    let mut rom_roots: Vec<PathBuf> = [
        "/opt/beebjit",
        "/usr/local/share/beebjit",
        "/usr/share/beebjit",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        rom_roots.insert(0, home.join("Applications/beebjit"));
        rom_roots.insert(1, home.join(".local/share/beebjit"));
    }
    search.extend(rom_roots.iter().cloned());
    discover_choosing(search, &rom_roots)
}

/// [`discover_in`] after the player's choice in Emulator Setup: the chosen
/// copy is the only one used; one that has gone uses none (another copy never
/// stands in for it); several copies and none chosen are refused as
/// [`InstallationError::Several`] (never the first by name); a single copy is
/// used as before.
pub fn discover_choosing(
    search: Vec<PathBuf>,
    rom_roots: &[PathBuf],
) -> Result<Installation, InstallationError> {
    let mut programs: Vec<PathBuf> = Vec::new();
    for directory in search.iter().filter(|directory| directory.is_absolute()) {
        let program = directory.join(EXECUTABLE);
        if !is_executable(&program) {
            continue;
        }
        let same = |other: &PathBuf| match (
            std::fs::canonicalize(other),
            std::fs::canonicalize(&program),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => *other == program,
        };
        if !programs.iter().any(same) {
            programs.push(program);
        }
    }
    let chosen = crate::emulator_install_choice::get_in_force("beebjit");
    if let Some(chosen) = chosen
        .as_ref()
        .and_then(|choice| choice.path().map(Path::to_path_buf))
        && chosen.file_name().is_some_and(|name| name == EXECUTABLE)
        && is_executable(&chosen)
        && !programs.contains(&chosen)
    {
        programs.push(chosen);
    }
    let programs =
        crate::emulator_install_choice::prefer_chosen("beebjit", programs, PathBuf::as_path);
    if chosen.is_none() && programs.len() > 1 {
        return Err(InstallationError::Several {
            executables: programs,
        });
    }
    let search: Vec<PathBuf> = programs
        .iter()
        .filter_map(|program| program.parent().map(Path::to_path_buf))
        .collect();
    if search.is_empty() {
        return Err(InstallationError::NotInstalled);
    }
    discover_in(&search, rom_roots)
}

/// beebjit places its code at fixed addresses and, about once in two hundred
/// starts here, the kernel's address randomisation had already used one and it
/// gave up ("mmap in wrong location"). `setarch -R` is util-linux's switch for
/// exactly this, and becomes beebjit without an extra process.
const SETARCH: &str = "/usr/bin/setarch";

/// The command line for `disc`, the game's own kept copy, which beebjit may
/// write.
pub fn command(installation: &Installation, disc: &Path) -> PreparedProcessCommand {
    command_with(installation, disc, Path::new(SETARCH))
}

fn command_with(
    installation: &Installation,
    disc: &Path,
    setarch: &Path,
) -> PreparedProcessCommand {
    let mut arguments: Vec<OsString> = Vec::new();
    let executable = if is_executable(setarch) {
        arguments.push("-R".into());
        arguments.push(installation.executable.clone().into());
        setarch.to_path_buf()
    } else {
        installation.executable.clone()
    };
    arguments.extend([
        "-0".into(),
        disc.as_os_str().to_os_string(),
        "-autoboot".into(),
        "-swram".into(),
        "4".into(),
        "-writeable".into(),
        "-mutable".into(),
    ]);
    PreparedProcessCommand {
        executable,
        arguments,
        working_directory: Some(installation.working_directory.clone()),
    }
}

/// EmuWiz's own session folder, opened so every later step works inside it
/// and nowhere else. A symlink, a folder another user owns, or one others
/// can read or write is refused: nothing is created in it or removed from it.
struct SessionDir {
    fd: std::os::fd::OwnedFd,
}

fn session_dir(path: &Path) -> Result<SessionDir, String> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    let refuse = |why: &str| format!("the BBC Micro session folder {} {why}", path.display());
    let parent = path.parent().ok_or_else(|| refuse("has no parent"))?;
    std::fs::create_dir_all(parent).map_err(|e| refuse(&format!("cannot be created: {e}")))?;
    // Create only the last component, never through a link.
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(refuse(&format!("cannot be created: {e}"))),
    }
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| refuse("has an unusable name"))?;
    // SAFETY: a valid NUL-terminated path; the result is checked.
    let raw = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(refuse("is not a folder EmuWiz made (it may be a link)"));
    }
    // SAFETY: `raw` is a fresh descriptor this function owns.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: zeroed stat is a valid out-parameter for fstat.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: valid descriptor and out-pointer.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(refuse("cannot be checked"));
    }
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    if stat.st_mode & libc::S_IFMT != libc::S_IFDIR
        || stat.st_uid != me
        || stat.st_mode & 0o077 != 0
    {
        return Err(refuse("is not private to this user"));
    }
    Ok(SessionDir { fd })
}

/// Whether `name` is exactly the name an earlier EmuWiz gave a copy:
/// `bbc-<16 hex>-<pid>-<nanoseconds>.ssd|dsd`.
fn is_copy_name(name: &str) -> bool {
    let Some(stem) = name
        .strip_suffix(".ssd")
        .or_else(|| name.strip_suffix(".dsd"))
        .and_then(|rest| rest.strip_prefix("bbc-"))
    else {
        return false;
    };
    let parts: Vec<&str> = stem.split('-').collect();
    parts.len() == 3
        && parts[0].len() == 16
        && parts[0].bytes().all(|b| b.is_ascii_hexdigit())
        && [parts[1], parts[2]]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Removes this module's own copies once they are old: inside the opened
/// session folder only, never through a link, and only a regular, read-only
/// file this user owns under a copy's exact name. beebjit reads the whole
/// disc at start, so a running game does not need its file.
fn prune(dir: &SessionDir, age: Duration) {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let Ok(entries) = std::fs::read_dir(format!("/proc/self/fd/{}", dir.fd.as_raw_fd())) else {
        return;
    };
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_str().is_some_and(is_copy_name) {
            continue;
        }
        let Ok(c_name) = std::ffi::CString::new(name.as_bytes()) else {
            continue;
        };
        // SAFETY: zeroed stat is a valid out-parameter.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: valid directory descriptor, NUL-terminated name, out-pointer.
        let found = unsafe {
            libc::fstatat(
                dir.fd.as_raw_fd(),
                c_name.as_ptr(),
                &mut stat,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } == 0;
        let ours = found
            && stat.st_mode & libc::S_IFMT == libc::S_IFREG
            && stat.st_uid == me
            && stat.st_mode & 0o7777 == 0o400
            && now - stat.st_mtime > age.as_secs() as i64;
        if ours {
            // SAFETY: valid directory descriptor and NUL-terminated name.
            unsafe { libc::unlinkat(dir.fd.as_raw_fd(), c_name.as_ptr(), 0) };
        }
    }
}

/// Re-reads everything that was checked when Play was offered, then starts the
/// game. `expected_sha256` binds the disc to the one that was checked.
pub fn launch(content: &Path, expected_sha256: &str) -> Result<WatchedProcess, String> {
    let installation = discover().map_err(|e| e.explanation())?;
    let disc = launch_disc(content, expected_sha256)?;
    let root = super::game_working_copy::root()?;
    let kept = keep_disc(
        &root,
        content,
        &disc,
        &names_in_history,
        &default_closure_observer(),
    )?;
    if let Some(sessions) = root.parent().map(|data| data.join("bbc-sessions"))
        && sessions.is_dir()
        && let Ok(old) = session_dir(&sessions)
    {
        prune(&old, SESSION_AGE);
    }
    spawn_watched_process(&command(&installation, &kept.handed))
        .map_err(|e| format!("beebjit could not start: {e}"))
}

/// The kept disc the game at `content` saves onto, checked to be one beebjit
/// will really write: it goes back to a write-protected disc without a word
/// when it cannot open the file for writing.
fn keep_disc(
    root: &Path,
    content: &Path,
    disc: &Disc,
    history: History,
    observer: &dyn QuiescenceProvider,
) -> Result<KeptDisk, String> {
    let real = match super::linked_content::linked_real_file(content) {
        Some(real) => real?,
        None => content.to_path_buf(),
    };
    let kept = keep_disk_for_row_as(
        root,
        content,
        &real,
        ADAPTER_ID,
        history,
        Some(disc.kind.extension()),
    )
    .map_err(|refusal| refusal.reason().to_owned())?;
    let saved = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&kept.disk)
        .and_then(|file| file.metadata())
        .map_err(|e| {
            format!(
                "your saved disc for this game ({}) cannot be written, so nothing could be saved: {e}",
                kept.disk.display()
            )
        })?;
    if saved.len() == 0
        || saved.len() > MAX_DISC_BYTES
        || !saved.len().is_multiple_of(SECTOR as u64)
    {
        return Err(format!(
            "your saved disc for this game ({}) is not a whole disc any more. It was left as it is; Reset on this page starts again from the original and keeps it",
            kept.disk.display()
        ));
    }
    let use_now = match disc_lease(&kept.disk) {
        CardLeaseAttempt::Held(_) => EmulatorQuiescence::Closed,
        CardLeaseAttempt::Writers => EmulatorQuiescence::CardInUse,
        CardLeaseAttempt::Changed => EmulatorQuiescence::Unknown,
        // No lease on this kind of storage (FUSE, a network folder): the
        // running programs are looked through instead.
        CardLeaseAttempt::Unavailable => observer.observe(&DirectorySaveBinding {
            game: ResolvedSaveGame::Unique(format!("emuwiz-bbc-{}", disc.sha256)),
            emulator: ADAPTER_ID.into(),
            profile: kept.disk.to_string_lossy().into_owned(),
            artifact_type: SaveArtifactType::SaveDirectory,
        }),
    };
    match use_now {
        EmulatorQuiescence::Closed => Ok(kept),
        EmulatorQuiescence::CardInUse => Err(
            "this game's saved disc is open in another program. Close it first, so that neither overwrites the other's saves"
                .into(),
        ),
        EmulatorQuiescence::Running => Err(
            "beebjit is already running, and on this storage EmuWiz cannot tell which disc it has open. Close it first, so that neither overwrites the other's saves"
                .into(),
        ),
        EmulatorQuiescence::Unknown => Err(format!(
            "EmuWiz cannot check whether another program has this game's saved disc open, so it was not started: two at once could overwrite each other's saves. The disc is {}",
            kept.disk.display()
        )),
    }
}

/// How long a disc that looks open is asked about again before the start is
/// refused.
const LEASE_PATIENCE: Duration = Duration::from_millis(500);

/// The lease on the kept disc, waited for a little longer than
/// [`CardWriteLease::acquire`] does by itself. On a busy computer a process
/// started just now (by any thread) can keep a copy of a handle that was
/// already closed for longer than that, until it executes. Only "open
/// elsewhere" is asked again; a disc that stays open is still refused.
fn disc_lease(disc: &Path) -> CardLeaseAttempt {
    let deadline = std::time::Instant::now() + LEASE_PATIENCE;
    loop {
        match CardWriteLease::acquire(disc, None) {
            CardLeaseAttempt::Writers if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            answer => return answer,
        }
    }
}

/// The disc read now, refused when its content is not what was checked.
fn launch_disc(content: &Path, expected_sha256: &str) -> Result<Disc, String> {
    let disc = read_disc(content)?;
    if disc.sha256 != expected_sha256 {
        return Err("the disc changed after it was checked; nothing was started".into());
    }
    Ok(disc)
}

#[cfg(test)]
mod tests;
