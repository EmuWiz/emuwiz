//! What made a save state: the emulator, its exact build, and for a libretro
//! core the exact core file. One record format for every emulator and every
//! caller (the Saves page, Cheat Finder, the FS-UAE route).
//!
//! A record is written only by [`record_after_run`], after a run EmuWiz itself
//! launched with that exact build, and only for states written during it. It
//! is kept in EmuWiz's own data, keyed by the state's SHA-256, so it describes
//! exactly those bytes wherever the state is copied or kept.
//!
//! Compatibility has three levels (owner, 2026-12-02):
//! - **Verified**: recorded, and the same emulator build and core would load
//!   it. Restored like any save.
//! - **Unknown**: no record, or not enough recorded (every state made before
//!   EmuWiz recorded, or outside EmuWiz). Never called compatible; it goes
//!   back only when the person explicitly chooses Try restore, after a
//!   verified backup of the current state, with Undo.
//!   A state made by another build of the same emulator or core is Unknown
//!   too: it may well load, and nothing proves either way.
//! - **Incompatible**: recorded as made by another emulator or another core,
//!   or (FS-UAE) tied to disk overlays a single file cannot carry. Kept and
//!   explained; never written over the current state.

use crate::persistent_state_inventory::StateEmulator;
use crate::save_snapshots::{SaveSnapshot, StateCompatibility, StateRestoreGate};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_RECORD_BYTES: u64 = 64 * 1024;

/// `<data dir>/state-origins`: one record per state, named by its SHA-256.
pub fn default_record_root() -> crate::Result<PathBuf> {
    Ok(crate::app_dirs::data_dir()?.join("state-origins"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateOrigin {
    pub emulator: StateEmulator,
    /// As the emulator reports it, for showing only; never decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator_version: Option<String>,
    /// The emulator executable that made (or would load) the state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator_executable: Option<PathBuf>,
    /// SHA-256 of that executable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator_build_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_path: Option<PathBuf>,
    /// SHA-256 of the exact libretro core file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_library_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_version: Option<String>,
}

impl StateOrigin {
    /// Everything a Verified answer needs: the build's fingerprint, and for
    /// RetroArch the core's.
    fn fingerprinted(&self) -> bool {
        sha(&self.emulator_build_sha256).is_some()
            && (self.emulator != StateEmulator::RetroArch || sha(&self.core_sha256).is_some())
    }
}

/// A stored record: the origin, and the state bytes it describes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateOriginRecord {
    pub format_version: u32,
    /// SHA-256 of the state file this record describes.
    pub state_sha256: String,
    pub recorded_unix_seconds: u64,
    pub origin: StateOrigin,
    /// The run that wrote it had cheats on: shown, so a cheated state is never
    /// mistaken for clean progress. It does not change compatibility.
    #[serde(default)]
    pub made_with_cheats: bool,
    /// The verified game key of the game EmuWiz launched for that run: the
    /// evidence that ties this state to its game on the Saves page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_key: Option<String>,
}

/// The build and core EmuWiz last started a game with: what Play loads a
/// state into. Kept per verified game key, replaced by each ended run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastLaunch {
    pub format_version: u32,
    pub game_key: String,
    pub ended_unix_seconds: u64,
    pub origin: StateOrigin,
    /// SHA-1 of the same game bytes whose SHA-256 is `game_key`, read once
    /// for both after a run ended (see [`link_game_sha1_in_background`]). It
    /// lets a game known only by its SHA-1 (a loose file its catalogue
    /// matched on SHA-1) find the states recorded under its key. Kept by
    /// later runs that read none. Older EmuWiz versions ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_sha1: Option<String>,
}

/// One writer at a time for the last-launch files: a run's record and the
/// SHA-1 added to it later come from different threads.
static LAUNCH_WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Held while a last launch is read and written back: the thread lock
/// above, and an exclusive lock on `launches/.writing.lock` so a second
/// EmuWiz process never writes an older last launch back over a newer one.
struct LaunchWriter {
    _file: fs::File,
    _thread: std::sync::MutexGuard<'static, ()>,
}

fn lock_launches(root: &Path) -> Result<LaunchWriter, String> {
    let folder = root.join("launches");
    fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let thread = LAUNCH_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(folder.join(".writing.lock"))
        .map_err(|e| format!("{}: {e}", folder.display()))?;
    lock_or_carry_on(file.lock()).map_err(|e| format!("{}: {e}", folder.display()))?;
    Ok(LaunchWriter {
        _file: file,
        _thread: thread,
    })
}

/// A drive that does not support file locks (some network drives) leaves
/// only the thread lock, as before file locks were taken; any other error
/// stays an error. Returns whether the file lock is held.
fn lock_or_carry_on(locked: std::io::Result<()>) -> std::io::Result<bool> {
    match locked {
        Ok(()) => Ok(true),
        Err(error) if lock_unsupported(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

fn lock_unsupported(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::Unsupported
        || matches!(
            error.raw_os_error(),
            Some(libc::ENOLCK | libc::EOPNOTSUPP | libc::ENOSYS)
        )
}

/// The valid SHA-1 kept with `game_key`'s last launch, if any: a value that
/// is not a well-formed SHA-1 (cut off, say) counts as none.
fn kept_game_sha1(root: &Path, game_key: &str) -> Option<String> {
    last_launch(root, game_key)?
        .game_sha1
        .as_deref()
        .and_then(sha1_hex)
}

fn launch_path(root: &Path, game_key: &str) -> Option<PathBuf> {
    let key = sha(&Some(game_key.to_string()))?;
    Some(root.join("launches").join(format!("{key}.json")))
}

/// Keeps `origin` (fingerprinted) as how EmuWiz last started the game with
/// this verified key, replacing the previous one.
pub fn record_last_launch(
    root: &Path,
    game_key: &str,
    origin: &StateOrigin,
    now_unix_seconds: u64,
) -> Result<(), String> {
    if !origin.fingerprinted() {
        return Err("the emulator build (and core) was not fingerprinted".into());
    }
    let path = launch_path(root, game_key).ok_or("the game has no verified key")?;
    let _one_writer = lock_launches(root)?;
    // The same key is the same bytes: a SHA-1 an earlier run read stays.
    let game_sha1 = kept_game_sha1(root, game_key);
    save_json(
        &path,
        &LastLaunch {
            format_version: 1,
            game_key: game_key.to_ascii_lowercase(),
            ended_unix_seconds: now_unix_seconds,
            origin: origin.clone(),
            game_sha1,
        },
    )
}

/// Adds `game_sha1` to the last launch of `game_key`: only when that SHA-1
/// was read with exactly this key ([`game_sha1_of`]). A different SHA-1
/// already kept for the key is left as it is.
pub fn link_game_sha1(root: &Path, game_key: &str, game_sha1: &str) -> Result<(), String> {
    let sha1 = sha1_hex(game_sha1).ok_or("not a SHA-1")?;
    let path = launch_path(root, game_key).ok_or("the game has no verified key")?;
    let _one_writer = lock_launches(root)?;
    let mut launch = last_launch(root, game_key).ok_or("no launch is recorded for the game")?;
    if launch.game_sha1.as_deref().and_then(sha1_hex).is_some() {
        return Ok(());
    }
    launch.game_sha1 = Some(sha1);
    save_json(&path, &launch)
}

/// After a run's records are written: reads the game once, in a thread of
/// its own, and adds its SHA-1 to the last launch (see [`game_sha1_of`]).
/// At most one such read runs at a time (`busy`); while one does, a later
/// run reads nothing and keeps whatever SHA-1 is already known. A read that
/// never returns (a hung network drive) holds only that thread, never the
/// recording of later runs. Returns whether a read was started.
pub fn link_game_sha1_in_background(
    root: PathBuf,
    run: &RetroArchRun,
    busy: &'static std::sync::atomic::AtomicBool,
) -> bool {
    use std::sync::atomic::Ordering::SeqCst;
    let Some(key) = sha(&run.game_key) else {
        return false;
    };
    // Known already: the same key is the same bytes, so nothing is read.
    if kept_game_sha1(&root, &key).is_some() {
        return false;
    }
    if busy.swap(true, SeqCst) {
        return false;
    }
    struct Release(&'static std::sync::atomic::AtomicBool);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.store(false, SeqCst);
        }
    }
    let content = run.content.clone();
    let launched = run.launched_unix_seconds;
    let started = std::thread::Builder::new()
        .name("state-origin-game-sha1".into())
        .spawn(move || {
            let _release = Release(busy);
            #[cfg(test)]
            if content.file_name() == Some(std::ffi::OsStr::new(PANIC_IN_READ)) {
                panic!("test: the SHA-1 read panics");
            }
            if let Some(sha1) = game_sha1_of(&content, &key, launched) {
                let _ = link_game_sha1(&root, &key, &sha1);
            }
        });
    if started.is_err() {
        busy.store(false, SeqCst);
        return false;
    }
    true
}

/// Test seam: a launched file of this name makes the SHA-1 read panic.
#[cfg(test)]
pub(crate) const PANIC_IN_READ: &str = "panic-in-read.gb";

/// What the recorder does with one ended run: its records first, without
/// reading the game, and only when they were written, the SHA-1 read in its
/// own thread ([`link_game_sha1_in_background`]). Returns the states
/// recorded and whether a read was started.
pub fn record_then_link(
    root: &Path,
    run: &RetroArchRun,
    state_folder: &Path,
    now_unix_seconds: u64,
    busy: &'static std::sync::atomic::AtomicBool,
) -> Result<(usize, bool), String> {
    let recorded = record_retroarch_run(root, run, state_folder, now_unix_seconds)?;
    Ok((
        recorded,
        link_game_sha1_in_background(root.to_path_buf(), run, busy),
    ))
}

/// The SHA-1 of the launched file, read once with its SHA-256, when that
/// SHA-256 is exactly `game_key` and the file did not change during the run
/// or the read. Anything else (a zip, whose key is its ROM's; a file larger
/// than a loose ROM can be; a changed or unreadable file) gives `None`: the
/// key is then never tied to a SHA-1.
pub fn game_sha1_of(content: &Path, game_key: &str, launched_unix_seconds: u64) -> Option<String> {
    use sha1::Sha1;
    use sha2::{Digest, Sha256};
    let key = sha(&Some(game_key.to_string()))?;
    if !unchanged_since(content, launched_unix_seconds) {
        return None;
    }
    let file = fs::File::open(content).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > crate::game_identity::MAX_LOOSE_ROM_BYTES {
        return None;
    }
    let mut sha256 = Sha256::new();
    let mut sha1 = Sha1::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut reader = file.take(crate::game_identity::MAX_LOOSE_ROM_BYTES + 1);
    let mut total = 0u64;
    loop {
        let count = reader.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        total += count as u64;
        sha256.update(&buffer[..count]);
        sha1.update(&buffer[..count]);
    }
    if total != metadata.len() || !unchanged_since(content, launched_unix_seconds) {
        return None;
    }
    (hex(&sha256.finalize()) == key).then(|| hex(&sha1.finalize()))
}

/// The build and core EmuWiz last started the game with this verified key.
pub fn last_launch(root: &Path, game_key: &str) -> Option<LastLaunch> {
    let path = launch_path(root, game_key)?;
    let mut text = String::new();
    {
        use std::io::Read;
        open_plain(&path)
            .ok()?
            .take(MAX_RECORD_BYTES + 1)
            .read_to_string(&mut text)
            .ok()?;
    }
    if text.len() as u64 > MAX_RECORD_BYTES {
        return None;
    }
    let launch: LastLaunch = serde_json::from_str(&text).ok()?;
    (launch.format_version == 1
        && sha(&Some(launch.game_key.clone())) == sha(&Some(game_key.to_string()))
        && launch.origin.fingerprinted())
    .then_some(launch)
}

/// A well-formed SHA-1, lower-cased; anything else counts as not recorded.
fn sha1_hex(value: &str) -> Option<String> {
    (value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

/// A well-formed SHA-256, lower-cased; anything else counts as not recorded.
fn sha(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .filter(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
}

/// Whether a state made by `recorded` will load for `now` (the emulator that
/// would load it). Versions are only shown; fingerprints decide.
pub fn compatibility(recorded: &StateOrigin, now: &StateOrigin) -> StateCompatibility {
    use StateCompatibility::{Incompatible, Unknown};
    let name = recorded.emulator.as_str();
    if recorded.emulator != now.emulator {
        return Incompatible(format!(
            "it was made by {name}, and {} would load it now",
            now.emulator.as_str()
        ));
    }
    // Another core is a known refusal, whatever is known about the builds.
    if let (Some(a), Some(b)) = (&recorded.core_library_name, &now.core_library_name)
        && a != b
    {
        return Incompatible(format!("it was made with the {a} core, not {b}"));
    }
    let shown = |origin: &StateOrigin| {
        origin
            .emulator_version
            .clone()
            .unwrap_or_else(|| "another build".into())
    };
    match (
        sha(&recorded.emulator_build_sha256),
        sha(&now.emulator_build_sha256),
    ) {
        (Some(a), Some(b)) if a == b => {}
        // Another build may or may not load it: not proved either way.
        (Some(_), Some(_)) => {
            return Unknown(format!(
                "it was made by {name} {}, and {name} {} is installed now",
                shown(recorded),
                shown(now)
            ));
        }
        (None, _) => return Unknown(format!("EmuWiz did not record which {name} build made it")),
        (_, None) => {
            return Unknown(format!(
                "EmuWiz cannot tell which {name} build would load it now"
            ));
        }
    }
    let core_used = recorded.emulator == StateEmulator::RetroArch
        || recorded.core_sha256.is_some()
        || now.core_sha256.is_some()
        || recorded.core_path.is_some()
        || now.core_path.is_some();
    if core_used {
        match (sha(&recorded.core_sha256), sha(&now.core_sha256)) {
            (Some(a), Some(b)) if a == b => {}
            (Some(_), Some(_)) => {
                return Unknown(format!(
                    "it was made with another build of the {} core",
                    recorded.core_library_name.as_deref().unwrap_or("libretro")
                ));
            }
            (None, _) => return Unknown("EmuWiz did not record which core made it".into()),
            (_, None) => {
                return Unknown("EmuWiz cannot tell which core file would load it now".into());
            }
        }
    }
    StateCompatibility::Verified
}

/// The emulator and core of `recorded`, as they are on disk now: the recorded
/// executable and core file are hashed again. `None` when something needed
/// was not recorded, or a file is gone or unreadable.
pub fn as_installed_now(recorded: &StateOrigin) -> Option<StateOrigin> {
    let executable = recorded.emulator_executable.as_ref()?;
    let mut now = recorded.clone();
    now.emulator_build_sha256 = Some(file_sha256(executable)?);
    match &recorded.core_path {
        Some(core) => now.core_sha256 = Some(file_sha256(core)?),
        // A core fingerprint with no file to look at, or a RetroArch state
        // with no core: nothing can be proved about the core now.
        None if recorded.core_sha256.is_some() || recorded.emulator == StateEmulator::RetroArch => {
            return None;
        }
        None => {}
    }
    Some(now)
}

/// Opens a regular file without following a link.
fn open_plain(path: &Path) -> std::io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    Ok(file)
}

fn file_sha256(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    // Executables and cores are often links (e.g. /usr/bin/retroarch): the
    // file they lead to is what runs, so it is what is hashed.
    let mut file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).ok()?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Some(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// SHA-256 of a state file itself, which is never followed through a link.
fn state_sha256(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut file = open_plain(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex(&hasher.finalize()))
}

fn record_path(root: &Path, state_sha256: &str) -> Option<PathBuf> {
    let sha = sha(&Some(state_sha256.to_string()))?;
    Some(root.join(format!("{sha}.json")))
}

static NONCE: AtomicU64 = AtomicU64::new(0);

/// Writes `record` to `path` whole: a temporary file of this call's own
/// beside it, synced, then renamed. Only that temporary file is ever removed.
pub fn save(path: &Path, record: &StateOriginRecord) -> Result<(), String> {
    save_json(path, record)
}

pub fn save_json(path: &Path, record: &impl Serialize) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no folder", path.display()))?;
    let bytes = serde_json::to_vec_pretty(record).map_err(|error| error.to_string())?;
    let staging = parent.join(format!(
        ".{}.partial-{}-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("state-origin"),
        std::process::id(),
        NONCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut created = false;
    let written = (|| -> std::io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staging)?;
        created = true;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&staging, path)?;
        created = false;
        fs::File::open(parent)?.sync_all()
    })();
    if let Err(error) = written {
        if created {
            let _ = fs::remove_file(&staging);
        }
        return Err(format!("{} could not be written: {error}", path.display()));
    }
    Ok(())
}

/// Reads a record. A missing, linked, oversized or unreadable record is
/// `None`: the state is then of unknown origin, never assumed compatible.
pub fn load(path: &Path) -> Option<StateOriginRecord> {
    let file = open_plain(path).ok()?;
    if file.metadata().ok()?.len() > MAX_RECORD_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    let record: StateOriginRecord = serde_json::from_slice(&bytes).ok()?;
    (record.format_version == 1).then_some(record)
}

/// After a run EmuWiz launched with `origin` (its exact, fingerprinted build
/// and core) that started at `launched_unix_seconds`: records `origin` for
/// each of `states` written during the run. A state not changed since the
/// launch is left alone, so an older state is never certified by a later run.
/// Returns how many were recorded.
pub fn record_after_run(
    root: &Path,
    states: &[PathBuf],
    origin: &StateOrigin,
    game_key: Option<&str>,
    made_with_cheats: bool,
    launched_unix_seconds: u64,
    now_unix_seconds: u64,
) -> Result<usize, String> {
    if !origin.fingerprinted() {
        return Err("the emulator build (and core) was not fingerprinted".into());
    }
    let mut recorded = 0;
    for state in states {
        if !written_during(state, launched_unix_seconds, now_unix_seconds) {
            continue;
        }
        let state_sha = state_sha256(state)?;
        let path = record_path(root, &state_sha).ok_or("bad state fingerprint")?;
        fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
        save(
            &path,
            &StateOriginRecord {
                format_version: 1,
                state_sha256: state_sha,
                recorded_unix_seconds: now_unix_seconds,
                origin: origin.clone(),
                made_with_cheats,
                game_key: game_key.map(str::to_string),
            },
        )?;
        recorded += 1;
    }
    Ok(recorded)
}

/// A plain file (not a link) last changed between the launch and now: never
/// one from before the run, nor one dated in the future.
fn written_during(path: &Path, launched_unix_seconds: u64, now_unix_seconds: u64) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    metadata.is_file()
        && modified.is_some_and(|m| m >= launched_unix_seconds && m <= now_unix_seconds)
}

/// The file at `path` was not modified or replaced at or after `since`:
/// neither the file the loader opens (through links) nor the path itself
/// (a link re-pointed during the run changes its own ctime).
fn unchanged_since(path: &Path, since: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    let before = |seconds: i64| u64::try_from(seconds).is_ok_and(|s| s < since);
    fs::metadata(path).is_ok_and(|m| before(m.mtime()) && before(m.ctime()))
        && fs::symlink_metadata(path).is_ok_and(|m| before(m.ctime()))
}

/// The record EmuWiz kept for the state with these bytes, if any.
pub fn record_for_sha(root: &Path, state_sha256: &str) -> Option<StateOriginRecord> {
    let record = load(&record_path(root, state_sha256)?)?;
    record
        .state_sha256
        .eq_ignore_ascii_case(state_sha256)
        .then_some(record)
}

/// What made the state with these bytes, if EmuWiz recorded it.
pub fn recorded_for_sha(root: &Path, state_sha256: &str) -> Option<StateOrigin> {
    record_for_sha(root, state_sha256).map(|record| record.origin)
}

/// Whether the state kept in `snapshot` was written by a run with cheats on,
/// as EmuWiz recorded it.
pub fn made_with_cheats(root: &Path, snapshot: &SaveSnapshot) -> bool {
    snapshot_sha(snapshot)
        .and_then(|sha| record_for_sha(root, sha))
        .is_some_and(|record| record.made_with_cheats)
}

/// Whether the state with these bytes will load for `now`.
pub fn compatibility_of_sha(
    root: &Path,
    state_sha256: &str,
    now: Option<&StateOrigin>,
) -> StateCompatibility {
    let Some(recorded) = recorded_for_sha(root, state_sha256) else {
        return StateCompatibility::Unknown(
            "EmuWiz did not see which emulator build made it".into(),
        );
    };
    let Some(now) = now else {
        return StateCompatibility::Unknown(
            "EmuWiz cannot tell which emulator build would load it now".into(),
        );
    };
    compatibility(&recorded, now)
}

/// Whether the live state at `path` will load for `now` (the build and core
/// the caller's launch resolved). The file is only read, never through a link.
pub fn compatibility_of_path(
    root: &Path,
    path: &Path,
    now: Option<&StateOrigin>,
) -> StateCompatibility {
    match state_sha256(path) {
        Ok(state_sha) => compatibility_of_sha(root, &state_sha, now),
        Err(why) => StateCompatibility::Unknown(format!("it could not be read: {why}")),
    }
}

/// What a RetroArch run EmuWiz launched needs, once it has ended, to record
/// the states it wrote.
#[derive(Clone, Debug)]
pub struct RetroArchRun {
    pub executable: PathBuf,
    pub arguments: Vec<std::ffi::OsString>,
    pub content: PathBuf,
    /// The verified game key the launch was for.
    pub game_key: Option<String>,
    pub made_with_cheats: bool,
    pub launched_unix_seconds: u64,
}

/// The states RetroArch keeps for `content` in `folder`: flat or one folder
/// down (sorted by core or content folder), named `<stem>.state`,
/// `.stateN` or `.state.auto`. Plain files only.
pub fn retroarch_states(folder: &Path, content: &Path) -> Vec<PathBuf> {
    let Some(stem) = content.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let named = |name: &str| {
        name.strip_prefix(stem)
            .and_then(|rest| rest.strip_prefix(".state"))
            .is_some_and(|tail| {
                tail.is_empty()
                    || tail == ".auto"
                    || (tail.len() <= 3 && tail.bytes().all(|b| b.is_ascii_digit()))
            })
    };
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    if let Ok(entries) = fs::read_dir(folder) {
        folders.extend(
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path()),
        );
    }
    for dir in folders {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            if e.file_name().to_str().is_some_and(named) && e.file_type().is_ok_and(|t| t.is_file())
            {
                found.push(e.path());
            }
        }
    }
    found.sort();
    found
}

/// After a RetroArch run EmuWiz launched has ended: records the build and
/// core that ran (both hashed now) for each of this game's states in
/// `state_folder` written during the run. A run whose core cannot be named
/// or hashed records nothing, so its states stay Unknown.
pub fn record_retroarch_run(
    root: &Path,
    run: &RetroArchRun,
    state_folder: &Path,
    now_unix_seconds: u64,
) -> Result<usize, String> {
    let core = run
        .arguments
        .iter()
        .position(|argument| argument == "-L")
        .and_then(|at| run.arguments.get(at + 1))
        .map(PathBuf::from)
        .ok_or("the run named no core")?;
    let origin = as_installed_now(&StateOrigin {
        emulator: StateEmulator::RetroArch,
        emulator_version: None,
        emulator_executable: Some(run.executable.clone()),
        emulator_build_sha256: None,
        // The core file's own name tells cores apart (another core's states
        // never load); another build of the same core may.
        core_library_name: core
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_string),
        core_path: Some(core),
        core_sha256: None,
        core_version: None,
    })
    .ok_or("the RetroArch build or core could not be fingerprinted")?;
    // Hashed at the end: only valid if neither changed since the launch.
    for file in [
        &run.executable,
        origin.core_path.as_ref().unwrap_or(&run.executable),
    ] {
        if !unchanged_since(file, run.launched_unix_seconds) {
            return Err(format!(
                "{} changed during the run, so nothing is recorded",
                file.display()
            ));
        }
    }
    let written: Vec<PathBuf> = retroarch_states(state_folder, &run.content)
        .into_iter()
        .filter(|state| written_during(state, run.launched_unix_seconds, now_unix_seconds))
        .collect();
    // States of this name written in more than one folder during the run
    // cannot all be this run's: none is recorded.
    let folders: std::collections::BTreeSet<_> =
        written.iter().filter_map(|state| state.parent()).collect();
    if folders.len() > 1 {
        return Err(
            "states of this game were written in more than one folder during the run".into(),
        );
    }
    if let Some(key) = run.game_key.as_deref() {
        record_last_launch(root, key, &origin, now_unix_seconds)?;
    }
    record_after_run(
        root,
        &written,
        &origin,
        run.game_key.as_deref(),
        run.made_with_cheats,
        run.launched_unix_seconds,
        now_unix_seconds,
    )
}

/// The save-state folder RetroArch uses for `profile`, as its own settings
/// say (the same discovery Play uses). Read only.
pub fn retroarch_state_folder(
    profile: crate::emulator_environment::retroarch::ProfileRef,
) -> Result<PathBuf, String> {
    retroarch_state_folder_in(
        profile,
        &crate::emulator_environment::HostReadOnlyFilesystem,
    )
}

/// [`retroarch_state_folder`] with every look at the disk made through
/// `filesystem` (the Save Centre's check passes one that gives up on storage
/// that does not answer: the folder is then still named, as configured).
pub fn retroarch_state_folder_in(
    profile: crate::emulator_environment::retroarch::ProfileRef,
    filesystem: &dyn crate::emulator_environment::ReadOnlyHostFilesystem,
) -> Result<PathBuf, String> {
    retroarch_folder_in(
        profile,
        crate::emulator_environment::retroarch::PathPurpose::SaveStates,
        filesystem,
    )
    .map_err(|error| {
        if error == FOLDER_NOT_KNOWN {
            "RetroArch's save-state folder is not known".into()
        } else {
            error
        }
    })
}

const FOLDER_NOT_KNOWN: &str = "RetroArch's folder for this is not known";

/// The folder RetroArch's settings name for `purpose` (saves, save states),
/// as configured: looked at only through `filesystem`.
pub fn retroarch_folder_in(
    profile: crate::emulator_environment::retroarch::ProfileRef,
    purpose: crate::emulator_environment::retroarch::PathPurpose,
    filesystem: &dyn crate::emulator_environment::ReadOnlyHostFilesystem,
) -> Result<PathBuf, String> {
    use crate::emulator_environment::retroarch::{
        DiscoveryEnvironment, discover_retroarch_environment,
    };
    let env = DiscoveryEnvironment::from_process_environment();
    let report = discover_retroarch_environment(filesystem, &env).map_err(|e| format!("{e:?}"))?;
    let found = report
        .profiles
        .iter()
        .find(|p| p.profile_kind == profile.profile_kind && p.scope == profile.scope)
        .ok_or("the RetroArch settings Play used are unavailable")?;
    let path = found
        .paths
        .iter()
        .find(|p| p.purpose == purpose)
        .and_then(|p| p.resolved_path.as_ref())
        .filter(|p| !p.lossy)
        .ok_or(FOLDER_NOT_KNOWN)?;
    Ok(PathBuf::from(&path.display))
}

/// Ties each RetroArch save state in `inventory` to its game where EmuWiz
/// recorded that game's launch writing exactly those bytes: the launch's
/// verified loose-ROM key becomes the state's identity. A state with no such
/// record keeps no identity (a file name is never evidence), and any state
/// that already carries identity is left alone.
/// How the provenance of a game key attached by [`attach_recorded_games`]
/// begins. Such a key rests on the state's file name and the time it was
/// written, so whoever restores the state is asked to confirm it is this
/// game's (owner 2026-12-04: a file-name match is an unverified candidate).
pub const RECORDED_BY_RUN: &str = "state-origin record: ";

pub fn attach_recorded_games(
    root: &Path,
    inventory: &mut crate::persistent_state_inventory::PersistentStateInventory,
) {
    use crate::game_identity::{
        IdentityConfidence, IdentityEvidence, IdentityKind, IdentityProvenance, IdentityStatus,
    };
    use crate::persistent_state_inventory::PersistentStateType;
    // Each key's SHA-1 is read from its last launch once, not per state.
    let mut sha1_by_key = std::collections::BTreeMap::<String, Option<String>>::new();
    for record in &mut inventory.records {
        if record.emulator != StateEmulator::RetroArch
            || record.state_type != PersistentStateType::SaveState
            || !record.game_identity.is_empty()
        {
            continue;
        }
        let Some(kept) = record
            .sha256
            .as_deref()
            .and_then(|sha| record_for_sha(root, sha))
        else {
            continue;
        };
        let Some(key) = sha(&kept.game_key) else {
            continue;
        };
        let game_sha1 = sha1_by_key
            .entry(key.clone())
            .or_insert_with(|| kept_game_sha1(root, &key))
            .clone();
        record.game_identity.push(IdentityEvidence {
            kind: IdentityKind::LooseRomSha256,
            // A file-name-and-time match is a candidate, never a verified
            // identity (owner rule; review of #780): another program can
            // write a state of that name during the run.
            status: IdentityStatus::Candidate,
            value: Some(key),
            // The game's key, not these bytes: EmuWiz's own launch record.
            confidence: IdentityConfidence::StructuredMetadata,
            provenance: IdentityProvenance {
                archive_path: record.path.clone(),
                member_path: None,
                member_index: None,
                method: format!(
                    "{RECORDED_BY_RUN}a state with this game's file name was written in the state folder while EmuWiz ran the game with this verified key. EmuWiz did not see which program wrote it; this is not the state's own bytes"
                ),
            },
            diagnostic: game_sha1
                .map(|sha1| format!("{RUN_GAME_SHA1}{sha1}"))
                .unwrap_or_default(),
        });
    }
}

/// How the candidate's diagnostic names the SHA-1 Play read with the key
/// (see [`run_candidate_sha1`]).
pub const RUN_GAME_SHA1: &str = "game SHA-1 Play read with this key: ";

/// The game key a run record names for this state as a candidate (see
/// [`attach_recorded_games`]): a hint for listing it under that game, never
/// identity. `None` for every other record.
pub fn run_candidate_key(
    record: &crate::persistent_state_inventory::PersistentStateRecord,
) -> Option<&str> {
    use crate::game_identity::{IdentityKind, IdentityStatus};
    match record.game_identity.as_slice() {
        [only]
            if only.kind == IdentityKind::LooseRomSha256
                && only.status == IdentityStatus::Candidate
                && only.provenance.method.starts_with(RECORDED_BY_RUN) =>
        {
            only.value.as_deref()
        }
        _ => None,
    }
}

/// The SHA-1 of the game bytes Play read with the candidate's key (see
/// [`attach_recorded_games`]), when it recorded one: `None` for every other
/// record.
pub fn run_candidate_sha1(
    record: &crate::persistent_state_inventory::PersistentStateRecord,
) -> Option<String> {
    run_candidate_key(record)?;
    match record.game_identity.as_slice() {
        [only] => only
            .diagnostic
            .strip_prefix(RUN_GAME_SHA1)
            .and_then(sha1_hex),
        _ => None,
    }
}

/// The single state kept in `snapshot`, by its recorded bytes.
fn snapshot_sha(snapshot: &SaveSnapshot) -> Option<&str> {
    match snapshot.manifest.artifacts.as_slice() {
        [artifact] => Some(artifact.sha256.as_str()),
        _ => None,
    }
}

/// Why a single FS-UAE state file cannot go back on its own: a game that
/// wrote to its disks keeps them as overlays (`.sdf`) beside its states, and
/// the state depends on them. Fails closed when the folder cannot be read.
pub fn fs_uae_overlay_reason(state: &Path) -> Option<String> {
    let folder = state.parent()?;
    let Ok(entries) = fs::read_dir(folder) else {
        return Some("its folder could not be checked for disk overlays".into());
    };
    let other = entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        !name.starts_with('.') && !name.ends_with(".uss")
    });
    other.then(|| {
        "FS-UAE keeps disk changes beside its states, and one state file cannot bring them back"
            .into()
    })
}

/// A recorded state against what Play loads it into: the build and core EmuWiz
/// last started this snapshot's game with, both unchanged on disk since. A
/// state recorded for another game, or a game EmuWiz has no launch of, is at
/// most Unknown.
fn state_against_last_launch(
    root: &Path,
    snapshot: &SaveSnapshot,
    state_sha: &str,
) -> StateCompatibility {
    use StateCompatibility::Unknown;
    let Some(record) = record_for_sha(root, state_sha) else {
        return Unknown("EmuWiz did not see which emulator build made it".into());
    };
    let Some(game_key) = snapshot
        .manifest
        .game_identity
        .as_deref()
        .and_then(|identity| identity.strip_prefix("LooseRomSha256:"))
    else {
        return Unknown("this state is not kept for a game with a verified key".into());
    };
    if sha(&record.game_key) != sha(&Some(game_key.to_string())) {
        return Unknown("EmuWiz recorded it while running a different game".into());
    }
    let Some(launch) = last_launch(root, game_key) else {
        return Unknown("EmuWiz has no record of how it last started this game".into());
    };
    match as_installed_now(&launch.origin) {
        Some(now) if now == launch.origin => compatibility(&record.origin, &now),
        _ => Unknown(
            "RetroArch or the core EmuWiz last started this game with has changed since".into(),
        ),
    }
}

/// The gate for restoring the state kept in `snapshot` now: its record
/// against the build and core EmuWiz last started its game with (see
/// `state_against_last_launch`), and `try_unknown` only as the person chose
/// it.
pub fn gate_now(root: &Path, snapshot: &SaveSnapshot, try_unknown: bool) -> StateRestoreGate {
    let compatibility = match snapshot_sha(snapshot) {
        None => {
            StateCompatibility::Incompatible("only a snapshot of one state file can go back".into())
        }
        // Without an absolute record folder nothing is looked up.
        Some(_) if !root.is_absolute() => {
            StateCompatibility::Unknown("EmuWiz's records cannot be read".into())
        }
        Some(state_sha) => state_against_last_launch(root, snapshot, state_sha),
    };
    let fs_uae = snapshot
        .manifest
        .emulator
        .as_deref()
        .is_some_and(|e| e.eq_ignore_ascii_case("fs-uae"));
    let compatibility = match fs_uae
        .then(|| fs_uae_overlay_reason(&snapshot.manifest.original_save_path))
        .flatten()
    {
        Some(reason) => StateCompatibility::Incompatible(reason),
        None => compatibility,
    };
    StateRestoreGate {
        compatibility,
        try_unknown,
    }
}

#[cfg(test)]
mod tests;
