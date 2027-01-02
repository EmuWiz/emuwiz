//! Independent metadata and artwork engine.
//!
//! EmuWiz collects descriptive metadata and artwork from several providers
//! without depending on any one of them. RomM is one provider among others,
//! and everything here works with RomM absent.
//!
//! The rules, in the order they are applied:
//!
//! 1. **A correction the user made always wins** and survives every refresh.
//! 2. **A verified catalogue (DAT) fact is never replaced** by a provider. A
//!    provider title that differs from the verified name is kept as a
//!    reviewable suggestion; nothing is renamed and nothing is blocked.
//! 3. **Providers are ordered by the user's priority list**, with the next
//!    provider used only for what is still missing (fallback).
//! 4. **A match that is not proven stays a suggestion** until the user
//!    confirms it. Proven means: a hash, a serial, a provider id that came
//!    from a hash lookup, or an exact verified catalogue name on the same
//!    platform.
//! 5. **Nothing here is identity evidence.** No function in this module
//!    writes a platform, a hash, a DAT result or a verified identity.
//!
//! Results live in files under the engine root (beside the library database,
//! see [`default_engine_root`]), not in the database: no schema change.
//!
//! - [`policy`]: provider priority, fallback and scraping mode.
//! - [`evidence`]: what is known about a game, and how strong a match is.
//! - [`store`]: per-game provider results with provenance, suggestions and
//!   the user's corrections.
//! - [`assets`]: the artwork cache and resumable downloads.
//! - [`local_thumbnails`]: thumbnails the libretro front end already keeps on
//!   this computer, used in place by verified catalogue name.
//! - [`limiter`]: the one request limiter every provider's requests pass.
//! - [`provider`] and [`providers`]: the provider interface and its clients.
//! - [`engine`]: single-game and bulk scraping.

pub mod arcade_versions;
pub mod assets;
pub mod beside_games;
pub mod cache_index;
pub mod catch_up;
pub mod engine;
pub mod evidence;
pub mod http;
pub mod keys;
pub mod limiter;
pub mod local_thumbnails;
pub mod policy;
pub mod provider;
pub mod provider_registry;
pub mod provider_status;
pub mod providers;
pub mod runner;
pub mod store;

use std::path::PathBuf;

/// Directory name of the engine root inside the EmuWiz data directory.
pub const ENGINE_DIRECTORY_NAME: &str = "metadata-engine";

/// `<data dir>/metadata-engine`, beside the library database.
pub fn default_engine_root() -> Result<PathBuf, String> {
    let database = crate::database::default_database_path().map_err(|error| error.to_string())?;
    Ok(database
        .parent()
        .ok_or_else(|| "the data directory could not be resolved".to_string())?
        .join(ENGINE_DIRECTORY_NAME))
}

/// An advisory lock on a file in the engine folder, released when dropped.
/// It coordinates EmuWiz processes with each other; it is not a security
/// boundary.
#[derive(Debug)]
pub struct EngineLock {
    _file: std::fs::File,
}

static JOBS_WANTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// See [`EngineLock::wait_for_job`].
#[must_use]
pub struct JobWanted(());

impl Drop for JobWanted {
    fn drop(&mut self) {
        JOBS_WANTED.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Bytes free where the engine keeps its pictures.
pub fn room_left(engine_root: &std::path::Path) -> Result<u64, String> {
    crate::recovery::prepared_media::available_bytes(engine_root)
}

/// File name of the lock one long job (a scrape or a download run) holds.
pub const JOB_LOCK_FILE_NAME: &str = "job.lock";

impl EngineLock {
    fn open(path: &std::path::Path) -> Result<std::fs::File, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        options
            .open(path)
            .map_err(|error| format!("could not open {}: {error}", path.display()))
    }

    /// The lock a scrape or a download run holds for as long as it runs, so
    /// two of them never work on the same queue and records at once. An
    /// error when another one is running; it never waits.
    pub fn try_job(engine_root: &std::path::Path) -> Result<Self, String> {
        let file = Self::open(&engine_root.join(JOB_LOCK_FILE_NAME))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => Err(
                "another metadata scrape or download run is already working; wait for it to finish"
                    .to_string(),
            ),
            Err(std::fs::TryLockError::Error(error)) => Err(format!(
                "could not lock the metadata engine folder: {error}"
            )),
        }
    }

    /// For work somebody is waiting for: asks the background work in this
    /// program to step aside, and waits up to `patience` until no run works in
    /// the folder. Keep the answer until the run is over.
    pub fn wait_for_job(engine_root: &std::path::Path, patience: std::time::Duration) -> JobWanted {
        JOBS_WANTED.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let wanted = JobWanted(());
        let asked = std::time::Instant::now();
        while asked.elapsed() < patience && Self::try_job(engine_root).is_err() {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        wanted
    }

    /// Whether somebody is waiting for, or doing, a run others step aside for.
    pub fn job_is_wanted() -> bool {
        JOBS_WANTED.load(std::sync::atomic::Ordering::Acquire) > 0
    }

    /// A short lock around one read-change-write. Waits for its turn.
    pub(crate) fn wait(path: &std::path::Path) -> Result<Self, String> {
        let file = Self::open(path)?;
        file.lock()
            .map_err(|error| format!("could not lock {}: {error}", path.display()))?;
        Ok(Self { _file: file })
    }
}

/// Seconds since the Unix epoch.
pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

pub(crate) fn write_json<T: serde::Serialize>(
    path: &std::path::Path,
    value: &T,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| format!("could not encode {}: {error}", path.display()))?;
    crate::atomic_write_text(path, &text)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// `Ok(None)` when the file does not exist. A file that exists but cannot be
/// read or decoded is an error, never an empty value: treating it as empty
/// would let the next save erase the user's corrections.
pub(crate) fn read_json<T: serde::de::DeserializeOwned>(
    path: &std::path::Path,
    limit_bytes: u64,
) -> Result<Option<T>, String> {
    use std::io::Read;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not open {}: {error}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(limit_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    if bytes.len() as u64 > limit_bytes {
        return Err(format!(
            "{} is larger than {limit_bytes} bytes",
            path.display()
        ));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| format!("could not decode {}: {error}", path.display()))
}
