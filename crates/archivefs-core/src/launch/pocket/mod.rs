//! Starting Java phone games (FreeJ2ME-Plus) and Palm OS programs (PumpkinOS).
//!
//! Both emulators run a program someone else wrote and keep everything it
//! saves in their working folder. EmuWiz therefore gives every game one
//! folder of its own under its data folder:
//!
//! * `game/`: EmuWiz's own copy of the game file, bound read-only;
//! * `data/`: the working folder, the only place the game can write. It stays
//!   between runs, so saves and settings survive;
//! * `running.lock` and `record.json`: EmuWiz's, not visible to the game.
//!
//! The emulator runs only inside the bubblewrap sandbox EmuWiz already uses
//! for DOS games ([`super::dosbox_sandbox`]): no network, no home folder, no
//! other files. There is no unsandboxed path. The original game is only read.

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::dosbox_sandbox::{BWRAP_PATH, DosBoxHostAccess, base_arguments, probe_sandbox};
use super::process_spawn::{
    PreparedProcessCommand, WatchedProcess, spawn_watched_process_closing_fds_until_exit,
};

pub mod freej2me;
pub mod pumpkinos;

#[cfg(test)]
mod tests;

const SETUP_FILE: &str = "pocket_emulators.json";
const LOCK_FILE: &str = "running.lock";
const MAX_SMALL_FILE: u64 = 64 * 1024;
const MAX_ZIP_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ZIP_MEMBERS: usize = 512;

/// The two systems this module starts games for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PocketSystem {
    Phone,
    Palm,
}

impl PocketSystem {
    pub const ALL: [Self; 2] = [Self::Phone, Self::Palm];

    pub fn platform_id(self) -> &'static str {
        match self {
            Self::Phone => crate::midlet::PLATFORM_ID,
            Self::Palm => crate::palm_database::PLATFORM_ID,
        }
    }

    pub fn adapter_id(self) -> &'static str {
        match self {
            Self::Phone => "freej2me",
            Self::Palm => "pumpkinos",
        }
    }

    pub fn emulator(self) -> &'static str {
        match self {
            Self::Phone => "FreeJ2ME-Plus",
            Self::Palm => "PumpkinOS",
        }
    }

    pub fn download_page(self) -> &'static str {
        match self {
            Self::Phone => "https://github.com/TASEmulators/freej2me-plus/releases",
            Self::Palm => "https://github.com/migueletto/PumpkinOS/releases",
        }
    }

    /// The folder under EmuWiz's data folder that holds one folder per game.
    fn folder(self) -> &'static str {
        match self {
            Self::Phone => "phone-games",
            Self::Palm => "palm-games",
        }
    }

    pub fn for_platform(platform: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|system| system.platform_id() == platform)
    }

    /// The system a library file belongs to, from its name and the system the
    /// library recorded; nothing is read. A loose `.jar`, `.prc` or `.pdb` is
    /// only in the library because its own content said so, a ZIP needs the
    /// recorded system.
    pub fn for_library_file(path: &Path, recorded: Option<&str>) -> Option<Self> {
        let recorded = recorded.and_then(crate::canonical_platform_for_alias);
        let by_name = if crate::midlet::is_jar_name(path) {
            Some(Self::Phone)
        } else if crate::palm_database::is_palm_name(path) {
            Some(Self::Palm)
        } else {
            None
        };
        match (by_name, recorded) {
            (Some(system), None) => Some(system),
            (Some(system), Some(platform)) => (system.platform_id() == platform).then_some(system),
            (None, Some(platform)) if is_zip(path) => Self::for_platform(platform),
            _ => None,
        }
    }
}

fn is_zip(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

/// What the game file itself says, read before Play is offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PocketGame {
    pub title: String,
    pub details: Vec<String>,
    /// Binds the start to the bytes that were checked.
    pub sha256: String,
}

pub fn check_game(path: &Path, system: PocketSystem) -> Result<PocketGame, String> {
    match system {
        PocketSystem::Phone => freej2me::read_game(path).map(|game| game.summary()),
        PocketSystem::Palm => pumpkinos::read_program(path).map(|program| program.summary()),
    }
}

/// Why the emulator cannot be used here, in words with the next step.
pub fn missing_emulator(system: PocketSystem) -> Option<String> {
    match system {
        PocketSystem::Phone => freej2me::discover().err(),
        PocketSystem::Palm => pumpkinos::discover().err(),
    }
}

/// Re-reads the game, then starts it. `screen_height` (pixels) only decides
/// how large the window is.
pub fn launch(
    path: &Path,
    system: PocketSystem,
    expected_sha256: &str,
    screen_height: Option<u32>,
) -> Result<WatchedProcess, String> {
    let root = crate::app_dirs::data_dir()
        .map_err(|error| error.to_string())?
        .join(system.folder());
    let access = DosBoxHostAccess::from_session_environment();
    if !access.environment.iter().any(|(name, _)| name == "DISPLAY") {
        return Err(format!(
            "{} needs an X11 display (XWayland on a Wayland desktop), and this session has none",
            system.emulator()
        ));
    }
    probe_sandbox(Path::new(BWRAP_PATH)).map_err(|error| {
        format!(
            "games from other people only run inside EmuWiz's sandbox, and it is not available: {}",
            error.detail()
        )
    })?;
    let (session, run) = match system {
        PocketSystem::Phone => {
            let installation = freej2me::discover()?;
            let game = freej2me::read_game(path)?;
            same_game(&game.sha256, expected_sha256)?;
            freej2me::prepare(&root, &installation, &game, screen_height)?
        }
        PocketSystem::Palm => {
            let installation = pumpkinos::discover()?;
            let program = pumpkinos::read_program(path)?;
            same_game(&program.sha256, expected_sha256)?;
            let companions = pumpkinos::companions(path, &program);
            pumpkinos::prepare(&root, &installation, &program, &companions, screen_height)?
        }
    };
    let command = sandboxed(&session, &run, &access);
    // The folder stays this game's until the game has ended.
    spawn_watched_process_closing_fds_until_exit(&command, move |_| drop(session))
        .map_err(|error| format!("{} could not start: {error}", system.emulator()))
}

fn same_game(now: &str, expected: &str) -> Result<(), String> {
    (now == expected)
        .then_some(())
        .ok_or_else(|| "the game file changed after it was checked; nothing was started".into())
}

// --- The player's own copy of the emulator --------------------------------

/// The programs a person pointed to, when EmuWiz did not find them itself.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Chosen {
    #[serde(default)]
    freej2me: Option<PathBuf>,
    #[serde(default)]
    pumpkinos: Option<PathBuf>,
}

impl Chosen {
    fn slot(&mut self, system: PocketSystem) -> &mut Option<PathBuf> {
        match system {
            PocketSystem::Phone => &mut self.freej2me,
            PocketSystem::Palm => &mut self.pumpkinos,
        }
    }
}

fn setup_path() -> Result<PathBuf, String> {
    #[cfg(test)]
    if let Some(path) = tests::setup_path() {
        return Ok(path);
    }
    crate::app_dirs::config_path(SETUP_FILE).map_err(|error| error.to_string())
}

fn load_chosen() -> Chosen {
    setup_path()
        .ok()
        .and_then(|path| read_small(&path))
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The program a person chose for `system`, if any.
pub fn selected_program(system: PocketSystem) -> Option<PathBuf> {
    load_chosen().slot(system).clone()
}

/// Keeps `path` as the emulator for `system`, after checking that it is one.
pub fn select_program(system: PocketSystem, path: &Path) -> Result<String, String> {
    let nothing = |why: String| format!("{why} Nothing was changed.");
    if !path.is_absolute() {
        return Err(nothing("Choose the file with its full path.".into()));
    }
    let real = std::fs::canonicalize(path)
        .map_err(|error| nothing(format!("{} cannot be opened: {error}.", path.display())))?;
    match system {
        PocketSystem::Phone => freej2me::check_emulator(&real).map(|_| ()),
        PocketSystem::Palm => pumpkinos::check_emulator(&real).map(|_| ()),
    }
    .map_err(nothing)?;
    let mut chosen = load_chosen();
    *chosen.slot(system) = Some(real.clone());
    let bytes = serde_json::to_vec_pretty(&chosen).map_err(|error| nothing(error.to_string()))?;
    let file = setup_path().map_err(nothing)?;
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|error| nothing(error.to_string()))?;
    }
    write_file(&file, &bytes, 0o600).map_err(nothing)?;
    Ok(format!(
        "EmuWiz now uses {} for {}.",
        real.display(),
        system.emulator()
    ))
}

/// Where EmuWiz looks by itself: the usual folders for programs a person
/// unpacked, under any of `names`.
fn usual_places(names: &[&str]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        roots.push(home.join("Applications"));
        roots.push(home.join(".local/share"));
    }
    roots.push(PathBuf::from("/opt"));
    roots
        .iter()
        .filter(|root| root.is_absolute())
        .flat_map(|root| names.iter().map(|name| root.join(name)))
        .collect()
}

// --- One folder per game --------------------------------------------------

/// A game's own folder, ready to be bound into the sandbox.
#[derive(Debug)]
struct Session {
    root: PathBuf,
    /// Held from before the first write until the game has ended.
    _lease: Lease,
}

/// An exclusive lock on a game's folder among EmuWiz windows.
#[derive(Debug)]
struct Lease(std::fs::File);

impl Drop for Lease {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // Closing alone would leave the lock with a child process that was
        // just forked and has not started its program yet.
        // SAFETY: an owned descriptor.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl Session {
    /// Opens (or makes) the folder for the game `title`, told apart from any
    /// other by `identity`. Refused while the same game is still running.
    fn open(root: &Path, title: &str, identity: &[&str]) -> Result<Self, String> {
        let mut digest = Sha256::new();
        for part in identity {
            digest.update(part.as_bytes());
            digest.update([0]);
        }
        let slug: String = title
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .take(40)
            .collect();
        let slug = slug.trim_matches('-');
        let slug = if slug.is_empty() { "game" } else { slug };
        own_directory(root)?;
        let root = root.join(format!("{slug}-{}", &hex(&digest.finalize())[..12]));
        own_directory(&root)?;
        let _lease = lease(&root.join(LOCK_FILE))?;
        let session = Self { root, _lease };
        own_directory(&session.game())?;
        own_directory(&session.data())?;
        Ok(session)
    }

    fn game(&self) -> PathBuf {
        self.root.join("game")
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn lock(&self) -> PathBuf {
        self.root.join(LOCK_FILE)
    }
}

/// Takes the folder of `path` for one start. Two locks guard it: EmuWiz's own
/// (`flock`), kept until the game has ended, and the sandbox's (`fcntl`),
/// which still stands when the EmuWiz that started the game was closed first.
fn lease(path: &Path) -> Result<Lease, String> {
    use std::os::fd::AsRawFd;
    const RUNNING: &str = "this game is already starting or running; close it first";
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|error| format!("{} cannot be opened: {error}", path.display()))?;
    // SAFETY: a valid, owned descriptor.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(RUNNING.into());
    }
    let lease = Lease(file);
    // SAFETY: zeroed is a valid flock: the whole file, from the start.
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as libc::c_short;
    // SAFETY: valid descriptor and pointer. F_GETLK only asks.
    let asked = unsafe { libc::fcntl(lease.0.as_raw_fd(), libc::F_GETLK, &mut lock) };
    if asked != 0 || lock.l_type != libc::F_UNLCK as libc::c_short {
        return Err(RUNNING.into());
    }
    Ok(lease)
}

/// Makes `path` if it is missing, private to this user. Anything there that is
/// not a real folder of this user (a link, above all) is refused: the game can
/// write below `data/`, so it must not be able to send EmuWiz elsewhere.
fn own_directory(path: &Path) -> Result<(), String> {
    let refuse = |why: String| format!("the game folder {} {why}", path.display());
    if let Some(parent) = path.parent()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| refuse(format!("cannot be made: {error}")))?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(refuse(format!("cannot be made: {error}"))),
    }
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| refuse(format!("cannot be checked: {error}")))?;
    // SAFETY: geteuid has no preconditions.
    if !metadata.is_dir() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(refuse("is not a folder EmuWiz made".into()));
    }
    Ok(())
}

/// Replaces `path` in one step. A link there is replaced, never followed.
fn write_file(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("{} cannot be written: {error}", path.display());
    let parent = path.parent().ok_or("the file has no folder")?;
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(failed)?;
    file.write_all(bytes).map_err(failed)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(mode))
        .map_err(failed)?;
    file.persist(path).map_err(|error| failed(error.error))?;
    Ok(())
}

/// A small regular file, not through a link in its last component.
fn read_small(path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    file.metadata().ok().filter(std::fs::Metadata::is_file)?;
    let mut bytes = Vec::new();
    file.take(MAX_SMALL_FILE).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// A whole game file of the library, at most `limit` bytes. Never writes.
fn read_library_file(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let file = crate::scan_links::open_scanned_row(path).map_err(|error| error.detail())?;
    read_at_most(file.into_file(), limit)
}

fn read_at_most(reader: impl Read, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("the game could not be read: {error}"))?;
    if bytes.len() as u64 > limit {
        return Err("the file is larger than any game of this system".into());
    }
    Ok(bytes)
}

/// The members of the ZIP at `path` whose file name `wanted` accepts, each at
/// most `limit` bytes.
fn zip_members(
    path: &Path,
    limit: u64,
    wanted: impl Fn(&Path) -> bool,
) -> Result<Vec<(String, Vec<u8>)>, String> {
    let file = crate::scan_links::open_scanned_row(path).map_err(|error| error.detail())?;
    if file.len() > MAX_ZIP_BYTES {
        return Err("the ZIP is larger than any game of this system".into());
    }
    let invalid = |error: zip::result::ZipError| format!("the ZIP cannot be read: {error}");
    let mut archive = crate::zip_open::open_zip_for_use(file.into_file()).map_err(invalid)?;
    if archive.len() > MAX_ZIP_MEMBERS {
        return Err("the ZIP holds too many files to be one game".into());
    }
    let mut found = Vec::new();
    let mut total = 0;
    for index in 0..archive.len() {
        let member = archive.by_index(index).map_err(invalid)?;
        let name =
            crate::zip_member_name::owned(member.name()).map_err(|error| error.to_string())?;
        if member.is_dir() || !wanted(Path::new(&name)) {
            continue;
        }
        let bytes = read_at_most(member, limit)?;
        total += bytes.len() as u64;
        if total > MAX_ZIP_BYTES {
            return Err("the ZIP unpacks to more than any game of this system".into());
        }
        found.push((name, bytes));
    }
    Ok(found)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// The whole number of times `unit` pixels fit in most of the screen.
fn window_scale(screen_height: Option<u32>, unit: u32) -> u32 {
    (screen_height.unwrap_or(1080) * 85 / 100 / unit).clamp(1, 8)
}

// --- The sandbox ----------------------------------------------------------

/// What runs inside the sandbox, with `/data` as its working folder.
#[derive(Debug, Default)]
struct Run {
    /// Host path and the place it has inside, read-only.
    read_only: Vec<(PathBuf, PathBuf)>,
    environment: Vec<(&'static str, &'static str)>,
    program: PathBuf,
    arguments: Vec<OsString>,
}

fn sandboxed(session: &Session, run: &Run, access: &DosBoxHostAccess) -> PreparedProcessCommand {
    let mut arguments = base_arguments();
    let mut bind = |how: &str, from: &Path, to: &Path| {
        arguments.extend([how.into(), from.into(), to.into()]);
    };
    // Only fonts: Java draws nothing without knowing which ones exist.
    bind(
        "--ro-bind-try",
        Path::new("/etc/fonts"),
        Path::new("/etc/fonts"),
    );
    for (from, to) in &run.read_only {
        bind("--ro-bind", from, to);
    }
    for path in &access.read_only_paths {
        bind("--ro-bind", path, path);
    }
    bind("--ro-bind", &session.lock(), Path::new("/running.lock"));
    bind("--bind", &session.data(), Path::new("/data"));
    let shared = access
        .environment
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()));
    for (name, value) in run.environment.iter().copied().chain(shared) {
        arguments.extend(["--setenv".into(), name.into(), value.into()]);
    }
    arguments.extend(
        ["--lock-file", "/running.lock", "--chdir", "/data", "--"]
            .iter()
            .map(OsString::from),
    );
    arguments.push(run.program.clone().into());
    arguments.extend(run.arguments.iter().cloned());
    PreparedProcessCommand {
        executable: PathBuf::from(BWRAP_PATH),
        arguments,
        working_directory: None,
    }
}
