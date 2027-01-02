//! The engine's artwork cache and resumable downloads.
//!
//! One file per asset, named from the game key, the provider, the asset kind
//! and the provider's address for it, so nothing is downloaded twice and no
//! address or key appears in a file name. A download is written to a `.part`
//! file beside its destination; if the connection drops, the next attempt
//! asks the provider for the remaining bytes only, and only when the
//! provider confirms the file is still the same one (`If-Range` with the
//! validator kept beside the `.part`); otherwise it starts again from the
//! first byte. A finished file is checked
//! to be the kind of file it should be, then linked into place: an existing
//! destination is never replaced or removed.
//!
//! Downloads that could not finish are kept in a queue file, so they resume
//! after a restart. Downloads that can never succeed (not found, wrong kind
//! of file, too large, host not approved) are remembered and not retried.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use super::evidence::GameKey;
use super::http::{EngineTransport, HttpRequest, approved_https_url, resume_validator};
use super::provider::AssetReference;
use crate::metadata_aggregation::{AssetKind, Provider, artwork_cache_key};

pub const ASSETS_DIRECTORY_NAME: &str = "assets";
pub const QUEUE_FILE_NAME: &str = "download-queue.json";
pub const MAX_IMAGE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_VIDEO_BYTES: u64 = 96 * 1024 * 1024;
pub const MAX_MANUAL_BYTES: u64 = 96 * 1024 * 1024;
pub const MAX_ATTEMPTS: u32 = 5;
/// Ceiling for everything in the artwork cache together. A download is not
/// started once the cache holds this much; nothing is deleted to make room.
pub const DEFAULT_MAX_CACHE_BYTES: u64 = 20 * 1024 * 1024 * 1024;
const MAX_QUEUE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_REMEMBERED_FAILURES: usize = 20_000;
const DEFAULT_RATE_LIMIT_PAUSE_SECONDS: u64 = 60 * 60;
const EXTENSIONS: [&str; 6] = ["png", "jpg", "webp", "mp4", "webm", "pdf"];

/// The only hosts each provider's assets may be downloaded from.
pub fn approved_hosts(provider: Provider) -> &'static [&'static str] {
    match provider {
        Provider::LibretroThumbnails => &["thumbnails.libretro.com"],
        Provider::TheGamesDb => &["cdn.thegamesdb.net"],
        Provider::Igdb => &["images.igdb.com"],
        Provider::SteamGridDb => &["cdn2.steamgriddb.com"],
        _ => &[],
    }
}

pub const fn max_bytes(kind: AssetKind) -> u64 {
    match kind {
        AssetKind::Video => MAX_VIDEO_BYTES,
        AssetKind::Manual => MAX_MANUAL_BYTES,
        _ => MAX_IMAGE_BYTES,
    }
}

/// The file extension for content that is an acceptable `kind`, from its
/// first bytes. A provider's content type or file name is never trusted.
pub fn accepted_extension(kind: AssetKind, head: &[u8]) -> Option<&'static str> {
    let image = || {
        if head.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some("png")
        } else if head.starts_with(b"\xff\xd8\xff") {
            Some("jpg")
        } else if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
            Some("webp")
        } else {
            None
        }
    };
    match kind {
        AssetKind::Video => {
            if head.len() >= 12 && &head[4..8] == b"ftyp" {
                Some("mp4")
            } else if head.starts_with(b"\x1a\x45\xdf\xa3") {
                Some("webm")
            } else {
                None
            }
        }
        AssetKind::Manual => head.starts_with(b"%PDF-").then_some("pdf"),
        _ => image(),
    }
}

#[derive(Debug, Clone)]
pub struct AssetCache {
    root: PathBuf,
    max_total_bytes: u64,
    /// The cache index (see `cache_index`), read when the file changes.
    pub(super) memo: std::sync::Arc<std::sync::Mutex<super::cache_index::IndexMemo>>,
}

impl AssetCache {
    pub fn new(engine_root: &Path) -> Self {
        Self::at_root(engine_root.join(ASSETS_DIRECTORY_NAME))
    }

    /// A cache in a folder the user chose (see `from_settings`).
    pub(super) fn at_root(root: PathBuf) -> Self {
        Self {
            root,
            max_total_bytes: DEFAULT_MAX_CACHE_BYTES,
            memo: Default::default(),
        }
    }

    /// Changes the ceiling for the whole cache.
    pub fn with_max_total_bytes(mut self, max_total_bytes: u64) -> Self {
        self.max_total_bytes = max_total_bytes;
        self
    }

    /// Refuses a cache folder that is a link or not a folder: a download
    /// must never be written through a link to somewhere else.
    fn check_root(&self) -> Result<(), String> {
        match fs::symlink_metadata(&self.root) {
            Ok(metadata) if metadata.file_type().is_dir() => Ok(()),
            Ok(_) => Err("the artwork cache folder is a link or not a folder".to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.kind().to_string()),
        }
    }

    /// Bytes held by regular files in the cache (links are not followed).
    pub fn total_bytes(&self) -> u64 {
        fn walk(directory: &Path, depth: u32) -> u64 {
            let Ok(entries) = fs::read_dir(directory) else {
                return 0;
            };
            entries
                .flatten()
                .map(|entry| match entry.metadata() {
                    // The index is bookkeeping, not downloaded artwork.
                    Ok(metadata)
                        if depth == 0
                            && metadata.file_type().is_file()
                            && matches!(
                                entry.file_name().to_str(),
                                Some("index.jsonl" | "index.lock")
                            ) =>
                    {
                        0
                    }
                    Ok(metadata) if metadata.file_type().is_file() => metadata.len(),
                    Ok(metadata) if metadata.file_type().is_dir() && depth < 4 => {
                        walk(&entry.path(), depth + 1)
                    }
                    _ => 0,
                })
                .sum()
        }
        walk(&self.root, 0)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn stem(&self, key: &GameKey, provider: Provider, reference: &AssetReference) -> PathBuf {
        let name = artwork_cache_key(key.as_str(), provider, reference.kind, &reference.url);
        self.root.join(provider.slug()).join(&name[..2]).join(name)
    }

    /// Where a download of this asset is kept, without its extension.
    #[doc(hidden)]
    pub fn stem_for_test(
        &self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) -> PathBuf {
        self.stem(key, provider, reference)
    }

    /// The finished file for this asset, if it was downloaded.
    pub fn cached(
        &self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) -> Option<PathBuf> {
        let stem = self.stem(key, provider, reference);
        EXTENSIONS
            .iter()
            .map(|extension| stem.with_extension(extension))
            .find(|path| {
                fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
            })
    }

    fn part_path(&self, key: &GameKey, provider: Provider, reference: &AssetReference) -> PathBuf {
        self.stem(key, provider, reference).with_extension("part")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    /// The address is not on the provider's approved hosts, or the provider
    /// tried to send the client elsewhere.
    NotAllowed(String),
    NotFound,
    TooLarge {
        limit: u64,
    },
    WrongKind,
    Refused {
        status: u16,
    },
    RateLimited {
        retry_after_seconds: Option<u64>,
    },
    /// The connection dropped; what arrived is kept for the next attempt.
    Interrupted {
        bytes_kept: u64,
    },
    Transient(String),
    Cancelled,
    Storage(String),
    /// The cache holds as much as it may; nothing more is downloaded.
    CacheFull {
        limit: u64,
    },
}

impl DownloadError {
    /// Whether trying again later could work.
    pub fn is_permanent(&self) -> bool {
        matches!(
            self,
            Self::NotAllowed(_)
                | Self::NotFound
                | Self::TooLarge { .. }
                | Self::WrongKind
                | Self::Refused { .. }
        )
    }

    pub fn detail(&self) -> String {
        match self {
            Self::NotAllowed(detail) => format!("not downloaded: {detail}"),
            Self::NotFound => "the provider does not have this file".to_string(),
            Self::TooLarge { limit } => format!("the file is larger than {limit} bytes"),
            Self::WrongKind => "the file is not the kind of file it should be".to_string(),
            Self::Refused { status } => {
                format!("the provider refused the download (HTTP {status})")
            }
            Self::RateLimited { .. } => "the provider asked EmuWiz to slow down".to_string(),
            Self::Interrupted { bytes_kept } => format!(
                "the connection dropped; {bytes_kept} bytes are kept and the download will resume"
            ),
            Self::Transient(detail) => format!("temporary failure: {detail}"),
            Self::Cancelled => "cancelled".to_string(),
            Self::Storage(detail) => format!("could not store the file: {detail}"),
            Self::CacheFull { limit } => {
                format!("the artwork cache is full ({limit} bytes); nothing more is downloaded")
            }
        }
    }
}

pub struct AssetDownloader<'a> {
    cache: &'a AssetCache,
    transport: &'a dyn EngineTransport,
    /// Bytes in the cache, measured once and then counted up.
    used_bytes: std::cell::Cell<Option<u64>>,
    #[cfg(test)]
    test_origin: Option<String>,
}

impl<'a> AssetDownloader<'a> {
    pub fn new(cache: &'a AssetCache, transport: &'a dyn EngineTransport) -> Self {
        Self {
            cache,
            transport,
            used_bytes: std::cell::Cell::new(None),
            #[cfg(test)]
            test_origin: None,
        }
    }

    /// Tests only: also accept addresses on this local test server.
    #[cfg(test)]
    pub(crate) fn with_test_origin(mut self, origin: &str) -> Self {
        self.test_origin = Some(origin.to_string());
        self
    }

    pub fn cache(&self) -> &AssetCache {
        self.cache
    }

    /// The address to request: the checked, parsed form, never the text as
    /// the provider wrote it.
    fn check_address(&self, provider: Provider, url: &str) -> Result<String, DownloadError> {
        #[cfg(test)]
        if let Some(origin) = &self.test_origin
            && url.starts_with(&format!("{origin}/"))
        {
            return Ok(url.to_string());
        }
        approved_https_url(url, approved_hosts(provider))
            .map(|parsed| parsed.as_str().to_string())
            .map_err(DownloadError::NotAllowed)
    }

    fn used_bytes(&self) -> u64 {
        match self.used_bytes.get() {
            Some(used) => used,
            None => {
                let used = self.cache.total_bytes();
                self.used_bytes.set(Some(used));
                used
            }
        }
    }

    /// Downloads one asset into the cache, resuming a partial file. Returns
    /// the finished file. Makes no request when the asset is already cached.
    pub fn download(
        &self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
        cancel: Option<&AtomicBool>,
    ) -> Result<PathBuf, DownloadError> {
        if let Some(path) = self.cache.cached(key, provider, reference) {
            return Ok(path);
        }
        let address = self.check_address(provider, &reference.url)?;
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(DownloadError::Cancelled);
        }
        self.cache.check_root().map_err(DownloadError::Storage)?;
        if self.used_bytes() >= self.cache.max_total_bytes {
            return Err(DownloadError::CacheFull {
                limit: self.cache.max_total_bytes,
            });
        }
        let part = self.cache.part_path(key, provider, reference);
        let validator_path = part.with_extension("part-validator");
        let storage = |error: std::io::Error| DownloadError::Storage(error.kind().to_string());
        if let Some(parent) = part.parent() {
            fs::create_dir_all(parent).map_err(storage)?;
        }
        let limit = max_bytes(reference.kind);
        let mut kept = match fs::symlink_metadata(&part) {
            Ok(metadata) if metadata.file_type().is_file() => metadata.len(),
            Ok(_) => {
                return Err(DownloadError::Storage(
                    "the partial download is not a regular file".to_string(),
                ));
            }
            Err(_) => 0,
        };
        // The kept bytes are only continued when it is known which version
        // of the file they came from.
        let validator = (kept > 0)
            .then(|| read_small_file(&validator_path))
            .flatten()
            .and_then(|text| resume_validator(None, Some(&text)));
        if validator.is_none() {
            kept = 0;
        }
        let reply = self
            .transport
            .get(&HttpRequest {
                url: &address,
                bearer: None,
                range_start: (kept > 0).then_some(kept),
                if_range: validator.as_deref(),
            })
            .map_err(DownloadError::Transient)?;
        let mut written = match reply.status {
            200 => 0,
            206 if kept > 0 && reply.content_range_start == Some(kept) => kept,
            206 => {
                // Not the bytes that were asked for: never joined on.
                let _ = fs::remove_file(&validator_path);
                fs::remove_file(&part)
                    .or_else(ignore_missing)
                    .map_err(storage)?;
                return Err(DownloadError::Transient(
                    "the provider sent a different part of the file; the download will restart"
                        .to_string(),
                ));
            }
            404 | 410 => return Err(DownloadError::NotFound),
            416 => {
                // The kept bytes no longer match what the provider has.
                let _ = fs::remove_file(&validator_path);
                fs::remove_file(&part)
                    .or_else(ignore_missing)
                    .map_err(storage)?;
                return Err(DownloadError::Transient(
                    "the partial download was out of date and will restart".to_string(),
                ));
            }
            429 => {
                return Err(DownloadError::RateLimited {
                    retry_after_seconds: reply.retry_after_seconds,
                });
            }
            300..=399 => {
                return Err(DownloadError::NotAllowed(
                    "the provider redirected the download".to_string(),
                ));
            }
            500..=599 => {
                return Err(DownloadError::Transient(format!(
                    "the provider answered HTTP {}",
                    reply.status
                )));
            }
            status => return Err(DownloadError::Refused { status }),
        };
        if written == 0 {
            // A new copy: remember which version it is, or that it cannot
            // be resumed.
            match &reply.validator {
                Some(validator) => write_small_file(&validator_path, validator).map_err(storage)?,
                None => fs::remove_file(&validator_path)
                    .or_else(ignore_missing)
                    .map_err(storage)?,
            }
        }
        let mut options = fs::OpenOptions::new();
        options
            .create(true)
            .write(true)
            .append(written > 0)
            .truncate(written == 0);
        no_follow(&mut options);
        let mut file = options.open(&part).map_err(storage)?;
        let mut body = reply.body;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(DownloadError::Cancelled);
            }
            let read = match body.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(_) => {
                    let _ = file.flush();
                    return Err(DownloadError::Interrupted {
                        bytes_kept: written,
                    });
                }
            };
            written += read as u64;
            if written > limit {
                drop(file);
                let _ = fs::remove_file(&validator_path);
                fs::remove_file(&part).map_err(storage)?;
                return Err(DownloadError::TooLarge { limit });
            }
            file.write_all(&buffer[..read]).map_err(storage)?;
        }
        file.sync_all().map_err(storage)?;
        drop(file);

        let _ = fs::remove_file(&validator_path);
        // A picture that only says there is none is the provider's "not found".
        if super::beside_games::says_no_picture(&part) {
            fs::remove_file(&part).map_err(storage)?;
            return Err(DownloadError::NotFound);
        }
        let mut head = [0u8; 16];
        let mut read_options = fs::OpenOptions::new();
        read_options.read(true);
        no_follow(&mut read_options);
        let head_len = read_options
            .open(&part)
            .and_then(|mut file| file.read(&mut head))
            .map_err(storage)?;
        let Some(extension) = accepted_extension(reference.kind, &head[..head_len]) else {
            fs::remove_file(&part).map_err(storage)?;
            return Err(DownloadError::WrongKind);
        };
        let destination = part.with_extension(extension);
        // Link, never rename: an existing destination is left exactly as it is.
        match fs::hard_link(&part, &destination) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(storage(error)),
        }
        fs::remove_file(&part).map_err(storage)?;
        self.used_bytes.set(Some(self.used_bytes() + written));
        // The index is a shortcut and never decides whether a download
        // worked: a failure to record it is not a failed download.
        let _ = self.cache.record_download(
            key,
            reference.kind,
            reference.region.as_deref(),
            provider,
            &destination,
        );
        Ok(destination)
    }
}

/// Opens only the file itself, never something a link points to.
fn no_follow(options: &mut fs::OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(not(unix))]
    let _ = options;
}

fn ignore_missing(error: std::io::Error) -> std::io::Result<()> {
    if error.kind() == std::io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}

/// A short text file beside a partial download (its resume validator).
fn read_small_file(path: &Path) -> Option<String> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    no_follow(&mut options);
    let mut text = String::new();
    options
        .open(path)
        .ok()?
        .take(512)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

fn write_small_file(path: &Path, text: &str) -> std::io::Result<()> {
    // Replace, never write through: an existing entry (a link included) is
    // removed first and the new file must be created by this call.
    fs::remove_file(path).or_else(ignore_missing)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    no_follow(&mut options);
    options.open(path)?.write_all(text.as_bytes())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDownload {
    pub key: GameKey,
    pub provider: Provider,
    pub reference: AssetReference,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub not_before_unix_seconds: u64,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedDownload {
    pub key: GameKey,
    pub provider: Provider,
    pub reference: AssetReference,
    pub reason: String,
    pub at_unix_seconds: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadQueueState {
    #[serde(default)]
    pub pending: Vec<PendingDownload>,
    #[serde(default)]
    pub failed: Vec<FailedDownload>,
}

impl DownloadQueueState {
    fn same(
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) -> impl Fn(&GameKey, Provider, &AssetReference) -> bool {
        let (key, reference) = (key.clone(), reference.clone());
        move |other_key, other_provider, other_reference| {
            *other_key == key && other_provider == provider && *other_reference == reference
        }
    }

    pub fn is_pending(
        &self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) -> bool {
        let same = Self::same(key, provider, reference);
        self.pending
            .iter()
            .any(|item| same(&item.key, item.provider, &item.reference))
    }

    /// Waiting, and not to be tried before a time still to come.
    pub fn is_held_back(
        &self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
        now_unix_seconds: u64,
    ) -> bool {
        let same = Self::same(key, provider, reference);
        self.pending.iter().any(|item| {
            item.not_before_unix_seconds > now_unix_seconds
                && same(&item.key, item.provider, &item.reference)
        })
    }

    /// The picture is here, or never will be: it waits no longer.
    pub fn no_longer_pending(
        &mut self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) {
        let same = Self::same(key, provider, reference);
        self.pending
            .retain(|item| !same(&item.key, item.provider, &item.reference));
    }

    pub fn has_failed(
        &self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) -> bool {
        let same = Self::same(key, provider, reference);
        self.failed
            .iter()
            .any(|item| same(&item.key, item.provider, &item.reference))
    }

    /// Adds a download unless it is already waiting or known to be
    /// impossible. Returns whether it was added.
    pub fn enqueue(
        &mut self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
    ) -> bool {
        if self.is_pending(key, provider, reference) || self.has_failed(key, provider, reference) {
            return false;
        }
        self.pending.push(PendingDownload {
            key: key.clone(),
            provider,
            reference: reference.clone(),
            attempts: 0,
            not_before_unix_seconds: 0,
            last_error: None,
        });
        true
    }

    /// [`Self::enqueue`], not to be tried before `not_before_unix_seconds`
    /// (the provider asked for a pause).
    pub fn enqueue_not_before(
        &mut self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
        not_before_unix_seconds: u64,
    ) -> bool {
        let added = self.enqueue(key, provider, reference);
        // One that waited already waits for the new time.
        let same = Self::same(key, provider, reference);
        for pending in &mut self.pending {
            if same(&pending.key, pending.provider, &pending.reference) {
                pending.not_before_unix_seconds = not_before_unix_seconds;
            }
        }
        added
    }

    pub fn remember_failure(
        &mut self,
        key: &GameKey,
        provider: Provider,
        reference: &AssetReference,
        reason: String,
        now_unix_seconds: u64,
    ) {
        if self.has_failed(key, provider, reference) {
            return;
        }
        if self.failed.len() >= MAX_REMEMBERED_FAILURES {
            self.failed.remove(0);
        }
        self.failed.push(FailedDownload {
            key: key.clone(),
            provider,
            reference: reference.clone(),
            reason,
            at_unix_seconds: now_unix_seconds,
        });
    }

    /// Forgets one game's failures from before `time`: a picture that was not
    /// there then may have come since.
    pub fn forget_failures_before(&mut self, key: &GameKey, time: u64) {
        self.failed
            .retain(|item| item.key != *key || item.at_unix_seconds > time);
    }

    /// Forgets remembered failures for one game so they can be tried again.
    pub fn forget_failures(&mut self, key: &GameKey) -> usize {
        let before = self.failed.len();
        self.failed.retain(|item| item.key != *key);
        before - self.failed.len()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueRunReport {
    pub completed: usize,
    pub failed: usize,
    /// Kept for a later run (temporary failure, rate limit, not yet due).
    pub deferred: usize,
    pub cancelled: bool,
}

#[derive(Debug, Clone)]
pub struct DownloadQueue {
    path: PathBuf,
}

impl DownloadQueue {
    pub fn new(engine_root: &Path) -> Self {
        Self {
            path: engine_root.join(QUEUE_FILE_NAME),
        }
    }

    pub fn load(&self) -> Result<DownloadQueueState, String> {
        Ok(super::read_json(&self.path, MAX_QUEUE_BYTES)?.unwrap_or_default())
    }

    pub fn save(&self, state: &DownloadQueueState) -> Result<(), String> {
        super::write_json(&self.path, state)
    }

    /// Works through the waiting downloads that are due, at most `limit` of
    /// them. The queue file is saved after every item, so stopping at any
    /// point loses nothing.
    pub fn run(
        &self,
        downloader: &AssetDownloader<'_>,
        now_unix_seconds: u64,
        limit: usize,
        cancel: Option<&AtomicBool>,
    ) -> Result<QueueRunReport, String> {
        let mut state = self.load()?;
        let mut report = QueueRunReport::default();
        let mut index = 0;
        let mut attempted = 0;
        while index < state.pending.len() && attempted < limit {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                report.cancelled = true;
                break;
            }
            if state.pending[index].not_before_unix_seconds > now_unix_seconds {
                index += 1;
                continue;
            }
            attempted += 1;
            let item = state.pending[index].clone();
            match downloader.download(&item.key, item.provider, &item.reference, cancel) {
                Ok(_) => {
                    state.pending.remove(index);
                    report.completed += 1;
                }
                Err(DownloadError::Cancelled) => {
                    report.cancelled = true;
                    break;
                }
                Err(DownloadError::CacheFull { .. }) => {
                    // Nothing later in the queue can be stored either.
                    state.pending[index].last_error = Some("the artwork cache is full".to_string());
                    break;
                }
                Err(error) if error.is_permanent() => {
                    state.pending.remove(index);
                    state.remember_failure(
                        &item.key,
                        item.provider,
                        &item.reference,
                        error.detail(),
                        now_unix_seconds,
                    );
                    report.failed += 1;
                }
                Err(DownloadError::RateLimited {
                    retry_after_seconds,
                }) => {
                    let until = now_unix_seconds
                        + retry_after_seconds.unwrap_or(DEFAULT_RATE_LIMIT_PAUSE_SECONDS);
                    for pending in &mut state.pending {
                        if pending.provider == item.provider {
                            pending.not_before_unix_seconds =
                                pending.not_before_unix_seconds.max(until);
                        }
                    }
                    state.pending[index].last_error =
                        Some("the provider asked EmuWiz to slow down".to_string());
                    index += 1;
                }
                Err(error) => {
                    let pending = &mut state.pending[index];
                    // A dropped connection that kept bytes is progress, not
                    // a failed attempt.
                    if !matches!(error, DownloadError::Interrupted { bytes_kept } if bytes_kept > 0)
                    {
                        pending.attempts += 1;
                    }
                    pending.last_error = Some(error.detail());
                    if pending.attempts >= MAX_ATTEMPTS {
                        state.pending.remove(index);
                        state.remember_failure(
                            &item.key,
                            item.provider,
                            &item.reference,
                            format!("gave up after {MAX_ATTEMPTS} attempts: {}", error.detail()),
                            now_unix_seconds,
                        );
                        report.failed += 1;
                    } else {
                        pending.not_before_unix_seconds =
                            now_unix_seconds + 60 * 4u64.pow(pending.attempts);
                        index += 1;
                    }
                }
            }
            self.save(&state)?;
        }
        report.deferred = state.pending.len();
        self.save(&state)?;
        Ok(report)
    }
}

#[cfg(test)]
pub(crate) fn test_png(extra: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.extend(std::iter::repeat_n(7u8, extra));
    bytes
}

#[cfg(test)]
mod tests {
    use super::super::http::UreqEngineTransport;
    use super::super::http::test_server::{Response, TestServer};
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    fn key() -> GameKey {
        GameKey::from_path(Path::new("/games/a.sfc"))
    }

    fn reference(origin: &str, path: &str, kind: AssetKind) -> AssetReference {
        AssetReference {
            kind,
            url: format!("{origin}{path}"),
            region: None,
        }
    }

    #[test]
    fn a_download_is_cached_and_never_requested_twice() {
        let server = TestServer::start(|_| Response::ok(test_png(100)));
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let asset = reference(&server.origin, "/cover.png", AssetKind::CoverFront);
        let path = downloader
            .download(&key(), Provider::LibretroThumbnails, &asset, None)
            .unwrap();
        assert_eq!(path.extension().unwrap(), "png");
        assert_eq!(fs::read(&path).unwrap(), test_png(100));
        assert!(path.starts_with(root.path().join("assets/libretro-thumbnails")));
        let again = downloader
            .download(&key(), Provider::LibretroThumbnails, &asset, None)
            .unwrap();
        assert_eq!(again, path);
        assert_eq!(server.paths().len(), 1);
        assert_eq!(
            cache.cached(&key(), Provider::LibretroThumbnails, &asset),
            Some(path)
        );
    }

    #[test]
    fn a_dropped_download_resumes_from_the_bytes_already_kept() {
        let body = test_png(5000);
        let served = body.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let server = TestServer::start(move |request| {
            let call = counter.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                let mut response = Response::ok(served.clone());
                response
                    .headers
                    .push(("ETag".to_string(), "\"v1\"".to_string()));
                response.cut_after = Some(1000);
                return response;
            }
            assert_eq!(request.header("if-range"), Some("\"v1\""));
            let start: usize = request
                .header("range")
                .and_then(|range| range.strip_prefix("bytes="))
                .and_then(|range| range.strip_suffix('-'))
                .and_then(|start| start.parse().ok())
                .expect("the second request must ask for a range");
            let mut response = Response::ok(served[start..].to_vec());
            response.status = 206;
            response.headers.push((
                "Content-Range".to_string(),
                format!("bytes {start}-{}/{}", served.len() - 1, served.len()),
            ));
            response
        });
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let asset = reference(&server.origin, "/cover.png", AssetKind::CoverFront);
        let first = downloader.download(&key(), Provider::TheGamesDb, &asset, None);
        let Err(DownloadError::Interrupted { bytes_kept }) = first else {
            panic!("expected an interrupted download, got {first:?}");
        };
        assert!(bytes_kept > 0 && bytes_kept <= 1000, "{bytes_kept}");
        assert!(cache.cached(&key(), Provider::TheGamesDb, &asset).is_none());
        let path = downloader
            .download(&key(), Provider::TheGamesDb, &asset, None)
            .unwrap();
        assert_eq!(fs::read(path).unwrap(), body);
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[1].header("range"),
            Some(format!("bytes={bytes_kept}-").as_str())
        );
    }

    /// A picture the provider replaced between two attempts: an old head
    /// must never be joined to a new tail.
    fn changed_file_server(
        old: Vec<u8>,
        new: Vec<u8>,
        honest: bool,
    ) -> (TestServer, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let server = TestServer::start(move |request| {
            let call = counter.fetch_add(1, Ordering::SeqCst);
            if call == 0 {
                let mut response = Response::ok(old.clone());
                response
                    .headers
                    .push(("ETag".to_string(), "\"old\"".to_string()));
                response.cut_after = Some(1000);
                return response;
            }
            if !honest && call == 1 {
                // A careless server: answers the range from the NEW file,
                // from the wrong place, ignoring If-Range.
                let mut response = Response::ok(new[10..].to_vec());
                response.status = 206;
                response.headers.push((
                    "Content-Range".to_string(),
                    format!("bytes 10-{}/{}", new.len() - 1, new.len()),
                ));
                return response;
            }
            // If-Range names the old version, so the whole new file is sent.
            if call == 1 {
                assert_eq!(request.header("if-range"), Some("\"old\""));
            }
            let mut response = Response::ok(new.clone());
            response
                .headers
                .push(("ETag".to_string(), "\"new\"".to_string()));
            response
        });
        (server, calls)
    }

    #[test]
    fn a_file_that_changed_on_the_provider_is_downloaded_again_from_the_start() {
        let old = test_png(5000);
        let mut new = test_png(4000);
        new.extend_from_slice(b"new picture");
        for honest in [true, false] {
            let (server, calls) = changed_file_server(old.clone(), new.clone(), honest);
            let root = tempfile::tempdir().unwrap();
            let cache = AssetCache::new(root.path());
            let transport = UreqEngineTransport::new();
            let downloader =
                AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
            let asset = reference(&server.origin, "/cover.png", AssetKind::CoverFront);
            assert!(matches!(
                downloader.download(&key(), Provider::TheGamesDb, &asset, None),
                Err(DownloadError::Interrupted { .. })
            ));
            let mut result = downloader.download(&key(), Provider::TheGamesDb, &asset, None);
            if !honest {
                // The mismatched part is thrown away, never published.
                assert!(
                    matches!(result, Err(DownloadError::Transient(_))),
                    "{result:?}"
                );
                assert!(cache.cached(&key(), Provider::TheGamesDb, &asset).is_none());
                result = downloader.download(&key(), Provider::TheGamesDb, &asset, None);
                assert_eq!(calls.load(Ordering::SeqCst), 3);
                let requests = server.requests.lock().unwrap();
                assert_eq!(requests[2].header("range"), None, "restart from zero");
            }
            assert_eq!(fs::read(result.unwrap()).unwrap(), new, "honest={honest}");
        }
    }

    #[test]
    fn a_partial_file_without_a_validator_is_not_resumed() {
        let body = test_png(3000);
        let served = body.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let server = TestServer::start(move |_| {
            let mut response = Response::ok(served.clone());
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                response.cut_after = Some(500);
            }
            response
        });
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let asset = reference(&server.origin, "/cover.png", AssetKind::CoverFront);
        assert!(
            downloader
                .download(&key(), Provider::TheGamesDb, &asset, None)
                .is_err()
        );
        let path = downloader
            .download(&key(), Provider::TheGamesDb, &asset, None)
            .unwrap();
        assert_eq!(fs::read(path).unwrap(), body);
        let requests = server.requests.lock().unwrap();
        assert_eq!(requests[1].header("range"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_cache_folder_or_partial_file_is_refused_and_a_full_cache_stops_downloads() {
        let server = TestServer::start(|_| Response::ok(test_png(100)));
        let transport = UreqEngineTransport::new();
        let asset = reference(&server.origin, "/cover.png", AssetKind::CoverFront);

        // The cache folder is a link to somewhere else.
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.path().join(ASSETS_DIRECTORY_NAME))
            .unwrap();
        let cache = AssetCache::new(root.path());
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        assert!(matches!(
            downloader.download(&key(), Provider::TheGamesDb, &asset, None),
            Err(DownloadError::Storage(_))
        ));
        assert_eq!(fs::read_dir(elsewhere.path()).unwrap().count(), 0);
        assert!(server.paths().is_empty(), "nothing is requested");

        // The partial file is a link to a file outside the cache.
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let part = cache.part_path(&key(), Provider::TheGamesDb, &asset);
        fs::create_dir_all(part.parent().unwrap()).unwrap();
        let victim = elsewhere.path().join("victim");
        fs::write(&victim, b"keep me").unwrap();
        std::os::unix::fs::symlink(&victim, &part).unwrap();
        assert!(matches!(
            downloader.download(&key(), Provider::TheGamesDb, &asset, None),
            Err(DownloadError::Storage(_))
        ));
        assert_eq!(fs::read(&victim).unwrap(), b"keep me");

        // A cache at its ceiling starts no download and keeps the queue.
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path()).with_max_total_bytes(150);
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let second = reference(&server.origin, "/second.png", AssetKind::CoverFront);
        let third = reference(&server.origin, "/third.png", AssetKind::CoverFront);
        downloader
            .download(&key(), Provider::TheGamesDb, &asset, None)
            .unwrap();
        downloader
            .download(&key(), Provider::TheGamesDb, &second, None)
            .unwrap();
        assert_eq!(cache.total_bytes(), 216);
        let before = server.paths().len();
        assert!(matches!(
            downloader.download(&key(), Provider::TheGamesDb, &third, None),
            Err(DownloadError::CacheFull { limit: 150 })
        ));
        assert_eq!(server.paths().len(), before);
        let queue = DownloadQueue::new(root.path());
        let mut state = DownloadQueueState::default();
        state.enqueue(&key(), Provider::TheGamesDb, &third);
        queue.save(&state).unwrap();
        let report = queue.run(&downloader, 10, 10, None).unwrap();
        assert_eq!(
            (report.completed, report.failed, report.deferred),
            (0, 0, 1)
        );
    }

    #[test]
    fn a_server_that_ignores_the_range_restarts_the_file_cleanly() {
        let body = test_png(3000);
        let served = body.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let server = TestServer::start(move |_| {
            let mut response = Response::ok(served.clone());
            if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                response.cut_after = Some(500);
            }
            response
        });
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let asset = reference(&server.origin, "/cover.png", AssetKind::CoverFront);
        assert!(
            downloader
                .download(&key(), Provider::TheGamesDb, &asset, None)
                .is_err()
        );
        let path = downloader
            .download(&key(), Provider::TheGamesDb, &asset, None)
            .unwrap();
        assert_eq!(fs::read(path).unwrap(), body);
    }

    #[test]
    fn wrong_content_missing_files_and_oversized_files_are_permanent_failures() {
        let server = TestServer::start(|request| match request.path.as_str() {
            "/html" => Response::ok(b"<html>not an image</html>".to_vec()),
            "/big" => Response::ok(test_png(MAX_IMAGE_BYTES as usize + 10)),
            "/moved" => Response::status(302),
            // What the tests have as a picture that says there is none.
            "/says-none" => Response::ok(b"none".to_vec()),
            _ => Response::status(404),
        });
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        for (path, expected) in [
            ("/says-none", DownloadError::NotFound),
            ("/html", DownloadError::WrongKind),
            ("/missing", DownloadError::NotFound),
            (
                "/big",
                DownloadError::TooLarge {
                    limit: MAX_IMAGE_BYTES,
                },
            ),
        ] {
            let asset = reference(&server.origin, path, AssetKind::CoverFront);
            let error = downloader
                .download(&key(), Provider::TheGamesDb, &asset, None)
                .unwrap_err();
            assert_eq!(error, expected, "{path}");
            assert!(error.is_permanent());
            assert!(cache.cached(&key(), Provider::TheGamesDb, &asset).is_none());
            assert!(
                !cache
                    .part_path(&key(), Provider::TheGamesDb, &asset)
                    .exists()
            );
        }
        let moved = reference(&server.origin, "/moved", AssetKind::CoverFront);
        assert!(matches!(
            downloader.download(&key(), Provider::TheGamesDb, &moved, None),
            Err(DownloadError::NotAllowed(_))
        ));
    }

    #[test]
    fn an_address_off_the_approved_hosts_is_refused_without_a_request() {
        struct Never;
        impl EngineTransport for Never {
            fn get(&self, _: &HttpRequest<'_>) -> Result<super::super::http::HttpReply, String> {
                panic!("no request may be made");
            }
        }
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let downloader = AssetDownloader::new(&cache, &Never);
        for (provider, url) in [
            (Provider::TheGamesDb, "https://example.org/a.png"),
            (Provider::TheGamesDb, "http://cdn.thegamesdb.net/a.png"),
            (
                Provider::TheGamesDb,
                "https://thumbnails.libretro.com/a.png",
            ),
            (Provider::Romm, "https://cdn.thegamesdb.net/a.png"),
            (Provider::SteamGridDb, "https://10.0.0.1/a.png"),
        ] {
            let asset = AssetReference {
                kind: AssetKind::CoverFront,
                url: url.to_string(),
                region: None,
            };
            assert!(
                matches!(
                    downloader.download(&key(), provider, &asset, None),
                    Err(DownloadError::NotAllowed(_))
                ),
                "{url}"
            );
        }
    }

    #[test]
    fn content_is_recognised_by_its_bytes_for_each_kind() {
        assert_eq!(
            accepted_extension(AssetKind::CoverFront, &test_png(4)),
            Some("png")
        );
        assert_eq!(
            accepted_extension(AssetKind::Logo, b"\xff\xd8\xff\xe0rest"),
            Some("jpg")
        );
        assert_eq!(
            accepted_extension(AssetKind::Screenshot, b"RIFF\x00\x00\x00\x00WEBPVP8 "),
            Some("webp")
        );
        assert_eq!(
            accepted_extension(AssetKind::Video, b"\x00\x00\x00\x20ftypisom"),
            Some("mp4")
        );
        assert_eq!(
            accepted_extension(AssetKind::Manual, b"%PDF-1.7"),
            Some("pdf")
        );
        assert_eq!(accepted_extension(AssetKind::CoverFront, b"%PDF-1.7"), None);
        assert_eq!(accepted_extension(AssetKind::Video, &test_png(4)), None);
        assert_eq!(accepted_extension(AssetKind::CoverFront, b"<svg"), None);
    }

    #[test]
    fn the_queue_finishes_what_it_can_remembers_what_it_cannot_and_survives_a_restart() {
        let fail_once = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&fail_once);
        let server = TestServer::start(move |request| match request.path.as_str() {
            "/good.png" => Response::ok(test_png(10)),
            "/flaky.png" => {
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    Response::status(503)
                } else {
                    Response::ok(test_png(20))
                }
            }
            _ => Response::status(404),
        });
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let queue = DownloadQueue::new(root.path());
        let good = reference(&server.origin, "/good.png", AssetKind::CoverFront);
        let flaky = reference(&server.origin, "/flaky.png", AssetKind::Screenshot);
        let gone = reference(&server.origin, "/gone.png", AssetKind::Logo);
        let mut state = queue.load().unwrap();
        for asset in [&good, &flaky, &gone] {
            assert!(state.enqueue(&key(), Provider::TheGamesDb, asset));
        }
        assert!(
            !state.enqueue(&key(), Provider::TheGamesDb, &good),
            "no duplicates"
        );
        queue.save(&state).unwrap();

        let report = queue.run(&downloader, 1_000, 10, None).unwrap();
        assert_eq!(
            (report.completed, report.failed, report.deferred),
            (1, 1, 1)
        );

        // A new queue object reads the saved file: this is the restart.
        let queue = DownloadQueue::new(root.path());
        let state = queue.load().unwrap();
        assert_eq!(state.pending.len(), 1);
        assert_eq!(state.pending[0].attempts, 1);
        assert!(state.has_failed(&key(), Provider::TheGamesDb, &gone));
        // Not due yet: nothing is requested.
        let before = server.paths().len();
        let report = queue.run(&downloader, 1_001, 10, None).unwrap();
        assert_eq!((report.completed, report.deferred), (0, 1));
        assert_eq!(server.paths().len(), before);
        // Due: it completes.
        let report = queue.run(&downloader, 1_000 + 3_600, 10, None).unwrap();
        assert_eq!(
            (report.completed, report.failed, report.deferred),
            (1, 0, 0)
        );
        assert!(cache.cached(&key(), Provider::TheGamesDb, &flaky).is_some());

        // A known-impossible download is not queued again until forgotten.
        let mut state = queue.load().unwrap();
        assert!(!state.enqueue(&key(), Provider::TheGamesDb, &gone));
        assert_eq!(state.forget_failures(&key()), 1);
        assert!(state.enqueue(&key(), Provider::TheGamesDb, &gone));
    }

    #[test]
    fn a_rate_limit_pauses_every_waiting_download_of_that_provider() {
        let server = TestServer::start(|_| {
            let mut response = Response::status(429);
            response
                .headers
                .push(("Retry-After".to_string(), "120".to_string()));
            response
        });
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let queue = DownloadQueue::new(root.path());
        let mut state = DownloadQueueState::default();
        for path in ["/a.png", "/b.png", "/c.png"] {
            state.enqueue(
                &key(),
                Provider::SteamGridDb,
                &reference(&server.origin, path, AssetKind::CoverFront),
            );
        }
        queue.save(&state).unwrap();
        let report = queue.run(&downloader, 500, 10, None).unwrap();
        assert_eq!(
            (report.completed, report.failed, report.deferred),
            (0, 0, 3)
        );
        assert_eq!(
            server.paths().len(),
            1,
            "one request, then the provider is left alone"
        );
        let state = queue.load().unwrap();
        assert!(
            state
                .pending
                .iter()
                .all(|item| item.not_before_unix_seconds == 620)
        );
        assert!(state.pending.iter().all(|item| item.attempts == 0));
    }

    #[test]
    fn cancelling_stops_before_any_request() {
        let server = TestServer::start(|_| Response::ok(test_png(10)));
        let root = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(root.path());
        let transport = UreqEngineTransport::new();
        let downloader = AssetDownloader::new(&cache, &transport).with_test_origin(&server.origin);
        let cancel = AtomicBool::new(true);
        let asset = reference(&server.origin, "/a.png", AssetKind::CoverFront);
        assert_eq!(
            downloader.download(&key(), Provider::TheGamesDb, &asset, Some(&cancel)),
            Err(DownloadError::Cancelled)
        );
        assert!(server.paths().is_empty());
    }
}
