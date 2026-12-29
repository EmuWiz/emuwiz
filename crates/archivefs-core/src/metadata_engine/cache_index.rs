//! The one artwork cache's index: what is stored for each game and picture
//! kind, in which region, from which provider, by content.
//!
//! This extends [`AssetCache`] and adds no second cache:
//!
//! - **Deduplicated**: a downloaded picture is hashed (SHA-256) when it is
//!   finished; if the same bytes are already stored under another name the
//!   new file becomes a hard link to the stored one, so the same picture
//!   from two providers or for two games takes the space once.
//! - **By reference**: [`AssetCache::adopt_local`] records a picture that is
//!   already on disk (an ES-DE media folder, RetroArch thumbnails, RomM's
//!   cache) with its hash and size, without copying it. If the file goes
//!   away the entry is skipped and the next provider is used; nothing here
//!   ever deletes or changes a file it did not download.
//! - **Choosable**: [`AssetCache::get`] picks the best entry for a game and
//!   kind: a picture the user chose ([`Provider::Manual`]) first, then the
//!   preferred regions in order, then the provider order.
//! - **Configurable place**: [`load_cache_settings`] / [`save_cache_settings`]
//!   hold the folder and the size ceiling; [`AssetCache::from_settings`]
//!   uses them.
//!
//! The index is an append-only file of JSON lines (`index.jsonl`) in the
//! cache folder; a later line for the same game, kind, region and provider
//! replaces an earlier one. It is advisory: a missing or damaged index loses
//! nothing but the shortcut, never a picture.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::assets::{AssetCache, DEFAULT_MAX_CACHE_BYTES, accepted_extension, max_bytes};
use super::evidence::GameKey;
use crate::metadata_aggregation::{AssetKind, Provider};

pub const INDEX_FILE_NAME: &str = "index.jsonl";
pub const CACHE_SETTINGS_FILE_NAME: &str = "artwork-cache.json";
const INDEX_LOCK_FILE_NAME: &str = "index.lock";
const MAX_INDEX_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SETTINGS_BYTES: u64 = 16 * 1024;

/// Where the cache lives and how large it may grow. `None` means the
/// default (`<engine root>/assets`, 20 GiB).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtworkCacheSettings {
    #[serde(default)]
    pub root: Option<PathBuf>,
    #[serde(default)]
    pub max_bytes: Option<u64>,
}

pub fn load_cache_settings(engine_root: &Path) -> Result<ArtworkCacheSettings, String> {
    Ok(super::read_json(
        &engine_root.join(CACHE_SETTINGS_FILE_NAME),
        MAX_SETTINGS_BYTES,
    )?
    .unwrap_or_default())
}

pub fn save_cache_settings(
    engine_root: &Path,
    settings: &ArtworkCacheSettings,
) -> Result<(), String> {
    if let Some(root) = &settings.root
        && !root.is_absolute()
    {
        return Err("the artwork cache folder must be a full path".to_string());
    }
    super::write_json(&engine_root.join(CACHE_SETTINGS_FILE_NAME), settings)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetSource {
    /// Downloaded into the cache folder.
    Downloaded,
    /// A file somewhere else, used where it is.
    LocalReference,
}

/// One stored picture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheEntry {
    pub key: GameKey,
    pub kind: AssetKind,
    /// Lower-case regional tag, or `None` when the picture is not regional.
    #[serde(default)]
    pub region: Option<String>,
    pub provider: Provider,
    pub path: PathBuf,
    pub sha256: String,
    pub bytes: u64,
    pub origin: AssetSource,
    /// A later line that takes the entry out of the index (the file itself
    /// is only ever removed by [`AssetCache::remove`], and only when the
    /// cache downloaded it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// A local picture to record by reference.
#[derive(Debug, Clone)]
pub struct LocalArtwork {
    pub key: GameKey,
    pub kind: AssetKind,
    pub region: Option<String>,
    /// `Local`, `EsDe`, `Romm`, or `Manual` for a picture the user chose.
    pub provider: Provider,
    pub path: PathBuf,
}

#[derive(Debug, Default)]
pub(super) struct IndexMemo {
    /// Length of the index file this memory was read from.
    length: u64,
    by_game: BTreeMap<(GameKey, AssetKind), Vec<CacheEntry>>,
    by_hash: HashMap<String, PathBuf>,
}

impl IndexMemo {
    fn insert(&mut self, entry: CacheEntry) {
        let slot = self
            .by_game
            .entry((entry.key.clone(), entry.kind))
            .or_default();
        slot.retain(|old| !(old.region == entry.region && old.provider == entry.provider));
        if entry.removed {
            return;
        }
        if entry.origin == AssetSource::Downloaded {
            self.by_hash
                .insert(entry.sha256.clone(), entry.path.clone());
        }
        slot.push(entry);
    }
}

fn normalise_region(region: Option<&str>) -> Option<String> {
    region
        .map(|tag| tag.trim().to_ascii_lowercase())
        .filter(|tag| !tag.is_empty())
}

fn is_regular_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
}

/// SHA-256 and size of a file, read without following a link.
fn hash_file(path: &Path) -> Result<(String, u64), String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(path)
        .map_err(|_| "the picture could not be read".to_string())?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|_| "the picture could not be read".to_string())?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
        total += read as u64;
    }
    let hex = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((hex, total))
}

fn first_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let mut file =
        std::fs::File::open(path).map_err(|_| "the picture could not be read".to_string())?;
    let mut head = vec![0u8; 16];
    let read = file
        .read(&mut head)
        .map_err(|_| "the picture could not be read".to_string())?;
    head.truncate(read);
    Ok(head)
}

impl AssetCache {
    /// The cache as the user configured it (folder and ceiling), or the
    /// default when nothing is set.
    pub fn from_settings(engine_root: &Path) -> Result<Self, String> {
        let settings = load_cache_settings(engine_root)?;
        let mut cache = match &settings.root {
            Some(root) if root.is_absolute() => Self::at_root(root.clone()),
            Some(_) => return Err("the artwork cache folder must be a full path".to_string()),
            None => Self::new(engine_root),
        };
        cache = cache.with_max_total_bytes(settings.max_bytes.unwrap_or(DEFAULT_MAX_CACHE_BYTES));
        Ok(cache)
    }

    fn index_path(&self) -> PathBuf {
        self.root().join(INDEX_FILE_NAME)
    }

    /// Brings the in-memory index up to date with the file when another
    /// process (or an earlier run) changed it.
    fn refresh_memo(&self, memo: &mut IndexMemo) -> Result<(), String> {
        let path = self.index_path();
        let length = match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_file() => metadata.len(),
            Ok(_) => return Err("the artwork index is a link or not a file".to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(_) => return Err("the artwork index could not be checked".to_string()),
        };
        if length == memo.length {
            return Ok(());
        }
        let mut text = String::new();
        let mut file = std::fs::File::open(&path)
            .map_err(|_| "the artwork index could not be read".to_string())?;
        (&mut file)
            .take(MAX_INDEX_BYTES)
            .read_to_string(&mut text)
            .map_err(|_| "the artwork index could not be read".to_string())?;
        *memo = IndexMemo {
            length,
            ..IndexMemo::default()
        };
        // A damaged line is skipped: the index only holds shortcuts.
        for line in text.lines() {
            if let Ok(entry) = serde_json::from_str::<CacheEntry>(line) {
                memo.insert(entry);
            }
        }
        Ok(())
    }

    fn with_memo<R>(&self, work: impl FnOnce(&mut IndexMemo) -> R) -> Result<R, String> {
        let shared: Arc<Mutex<IndexMemo>> = Arc::clone(&self.memo);
        let mut memo = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.refresh_memo(&mut memo)?;
        Ok(work(&mut memo))
    }

    /// Appends entries under the index lock, then takes them into memory.
    fn append(&self, entries: Vec<CacheEntry>) -> Result<(), String> {
        if entries.is_empty() {
            return Ok(());
        }
        std::fs::create_dir_all(self.root())
            .map_err(|_| "the artwork cache folder could not be created".to_string())?;
        let _lock = super::EngineLock::wait(&self.root().join(INDEX_LOCK_FILE_NAME))?;
        let shared = Arc::clone(&self.memo);
        let mut memo = shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.refresh_memo(&mut memo)?;
        let mut text = String::new();
        for entry in &entries {
            text.push_str(
                &serde_json::to_string(entry)
                    .map_err(|_| "the artwork index entry could not be written".to_string())?,
            );
            text.push('\n');
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = options
            .open(self.index_path())
            .map_err(|_| "the artwork index could not be opened".to_string())?;
        file.write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|_| "the artwork index could not be written".to_string())?;
        memo.length = file
            .metadata()
            .map(|metadata| metadata.len())
            .unwrap_or(memo.length);
        for entry in entries {
            memo.insert(entry);
        }
        Ok(())
    }

    /// Records a picture that is already on disk and uses it where it is.
    /// Refuses a link, a file that is not a picture of `kind`, or one over
    /// the size limit. Nothing is copied, changed or deleted.
    pub fn adopt_local(&self, artwork: LocalArtwork) -> Result<CacheEntry, String> {
        let (adopted, mut refused) = self.adopt_local_batch(vec![artwork]);
        adopted
            .into_iter()
            .next()
            .ok_or_else(|| refused.pop().map(|(_, why)| why).unwrap_or_default())
    }

    /// Many at once with one write to the index. Returns what was recorded
    /// and, for each refused file, why (the reason never contains a key).
    pub fn adopt_local_batch(
        &self,
        artworks: Vec<LocalArtwork>,
    ) -> (Vec<CacheEntry>, Vec<(PathBuf, String)>) {
        let mut adopted = Vec::new();
        let mut refused = Vec::new();
        for artwork in artworks {
            match self.check_local(&artwork) {
                Ok(entry) => adopted.push(entry),
                Err(why) => refused.push((artwork.path, why)),
            }
        }
        if let Err(why) = self.append(adopted.clone()) {
            refused.extend(adopted.drain(..).map(|entry| (entry.path, why.clone())));
        }
        (adopted, refused)
    }

    fn check_local(&self, artwork: &LocalArtwork) -> Result<CacheEntry, String> {
        if !artwork.path.is_absolute() {
            return Err("the picture's path must be a full path".to_string());
        }
        let metadata = std::fs::symlink_metadata(&artwork.path)
            .map_err(|_| "the picture does not exist".to_string())?;
        if !metadata.file_type().is_file() {
            return Err("the picture is a link or not a file".to_string());
        }
        if metadata.len() == 0 || metadata.len() > max_bytes(artwork.kind) {
            return Err("the picture is empty or larger than allowed".to_string());
        }
        let head = first_bytes(&artwork.path)?;
        if accepted_extension(artwork.kind, &head).is_none() {
            return Err("the file is not a picture of the expected kind".to_string());
        }
        let (sha256, bytes) = hash_file(&artwork.path)?;
        Ok(CacheEntry {
            key: artwork.key.clone(),
            kind: artwork.kind,
            region: normalise_region(artwork.region.as_deref()),
            provider: artwork.provider,
            path: artwork.path.clone(),
            sha256,
            bytes,
            origin: AssetSource::LocalReference,
            removed: false,
        })
    }

    /// Records a finished download. If the same bytes are already stored
    /// elsewhere in the cache, `path` becomes a hard link to that file, so
    /// the picture is kept once. Links are made only between files the cache
    /// itself downloaded, inside the cache folder; a picture adopted by
    /// reference is never linked to or from. A link needs one filesystem: if
    /// the two files are on different ones (or the link cannot be made), the
    /// new file simply stays as its own copy.
    pub fn record_download(
        &self,
        key: &GameKey,
        kind: AssetKind,
        region: Option<&str>,
        provider: Provider,
        path: &Path,
    ) -> Result<CacheEntry, String> {
        if !is_regular_file(path) {
            return Err("the downloaded picture is not a regular file".to_string());
        }
        if !path.starts_with(self.root()) {
            // Links are only ever made between the cache's own files.
            return Err("the picture is not inside the artwork cache".to_string());
        }
        let (sha256, bytes) = hash_file(path)?;
        let stored = self.with_memo(|memo| memo.by_hash.get(&sha256).cloned())?;
        if let Some(stored) = stored
            && stored != path
            && stored.starts_with(self.root())
            && is_regular_file(&stored)
            && hash_file(&stored).is_ok_and(|(other, _)| other == sha256)
        {
            // Replace by a link to the stored copy; if that fails the file
            // stays exactly as it was.
            let temporary = path.with_extension("dedupe");
            let _ = std::fs::remove_file(&temporary);
            if std::fs::hard_link(&stored, &temporary).is_ok()
                && std::fs::rename(&temporary, path).is_err()
            {
                let _ = std::fs::remove_file(&temporary);
            }
        }
        let entry = CacheEntry {
            key: key.clone(),
            kind,
            region: normalise_region(region),
            provider,
            path: path.to_path_buf(),
            sha256,
            bytes,
            origin: AssetSource::Downloaded,
            removed: false,
        };
        self.append(vec![entry.clone()])?;
        Ok(entry)
    }

    /// How many games have a stored picture of each kind from each provider
    /// (entries recorded; a file that has since gone is not checked here).
    pub fn coverage(&self) -> BTreeMap<(Provider, AssetKind), u32> {
        let mut counts = BTreeMap::new();
        let _ = self.with_memo(|memo| {
            for entries in memo.by_game.values() {
                for entry in entries {
                    if !entry.removed {
                        *counts.entry((entry.provider, entry.kind)).or_insert(0) += 1;
                    }
                }
            }
        });
        counts
    }

    /// Removes an entry from the cache. A file the cache downloaded (inside
    /// the cache folder) is deleted; a picture adopted by reference is only
    /// forgotten, and its file is never touched.
    pub fn remove(&self, entry: &CacheEntry) -> Result<(), String> {
        if entry.origin == AssetSource::Downloaded
            && entry.path.starts_with(self.root())
            && is_regular_file(&entry.path)
        {
            std::fs::remove_file(&entry.path)
                .map_err(|_| "the picture could not be removed".to_string())?;
        }
        let mut tombstone = entry.clone();
        tombstone.removed = true;
        self.append(vec![tombstone])
    }

    /// The best stored picture for a game and kind that is still on disk:
    /// a picture the user chose first, then the preferred regions in order
    /// (a picture without a region comes after the preferred ones and
    /// before other regions), then `provider_order`.
    pub fn get(
        &self,
        key: &GameKey,
        kind: AssetKind,
        preferred_regions: &[String],
        provider_order: &[Provider],
    ) -> Option<CacheEntry> {
        let candidates = self
            .with_memo(|memo| memo.by_game.get(&(key.clone(), kind)).cloned())
            .ok()??;
        let region_rank = |region: &Option<String>| match region {
            Some(tag) => preferred_regions
                .iter()
                .position(|wanted| wanted.eq_ignore_ascii_case(tag))
                .unwrap_or(preferred_regions.len() + 1),
            None => preferred_regions.len(),
        };
        candidates
            .into_iter()
            .filter(|entry| is_regular_file(&entry.path))
            .min_by_key(|entry| {
                (
                    entry.provider != Provider::Manual,
                    region_rank(&entry.region),
                    provider_order
                        .iter()
                        .position(|provider| *provider == entry.provider)
                        .unwrap_or(usize::MAX),
                )
            })
    }

    /// Every stored entry for a game and kind (for a chooser), best first.
    pub fn entries(
        &self,
        key: &GameKey,
        kind: AssetKind,
        preferred_regions: &[String],
        provider_order: &[Provider],
    ) -> Vec<CacheEntry> {
        let mut found = self
            .with_memo(|memo| memo.by_game.get(&(key.clone(), kind)).cloned())
            .ok()
            .flatten()
            .unwrap_or_default();
        found.retain(|entry| is_regular_file(&entry.path));
        let region_rank = |region: &Option<String>| match region {
            Some(tag) => preferred_regions
                .iter()
                .position(|wanted| wanted.eq_ignore_ascii_case(tag))
                .unwrap_or(preferred_regions.len() + 1),
            None => preferred_regions.len(),
        };
        found.sort_by_key(|entry| {
            (
                entry.provider != Provider::Manual,
                region_rank(&entry.region),
                provider_order
                    .iter()
                    .position(|provider| *provider == entry.provider)
                    .unwrap_or(usize::MAX),
            )
        });
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(extra: u8) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&[extra; 64]);
        bytes
    }

    fn key(name: &str) -> GameKey {
        GameKey::from_path(Path::new(&format!("/games/{name}.sfc")))
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn local(game: &str, kind: AssetKind, provider: Provider, path: PathBuf) -> LocalArtwork {
        LocalArtwork {
            key: key(game),
            kind,
            region: None,
            provider,
            path,
        }
    }

    #[test]
    fn a_local_picture_is_used_where_it_is_and_never_copied_or_changed() {
        let engine = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let picture = elsewhere.path().join("media/covers/Game.png");
        write(&picture, &png(1));
        let cache = AssetCache::new(engine.path());
        let entry = cache
            .adopt_local(local(
                "a",
                AssetKind::CoverFront,
                Provider::EsDe,
                picture.clone(),
            ))
            .unwrap();
        assert_eq!(entry.path, picture);
        assert_eq!(entry.origin, AssetSource::LocalReference);
        assert_eq!(entry.sha256.len(), 64);
        let copied: Vec<_> = std::fs::read_dir(cache.root())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .filter(|name| name != INDEX_FILE_NAME && name != "index.lock")
            .collect();
        assert!(
            copied.is_empty(),
            "nothing was copied into the cache: {copied:?}"
        );
        let found = cache
            .get(&key("a"), AssetKind::CoverFront, &[], &[Provider::EsDe])
            .unwrap();
        assert_eq!(found.path, picture);
        assert_eq!(
            std::fs::read(&picture).unwrap(),
            png(1),
            "the file is untouched"
        );
    }

    #[test]
    fn a_picture_that_goes_away_is_skipped_and_the_next_provider_is_used() {
        let engine = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let first = elsewhere.path().join("a.png");
        let second = elsewhere.path().join("b.png");
        write(&first, &png(1));
        write(&second, &png(2));
        let cache = AssetCache::new(engine.path());
        cache
            .adopt_local(local(
                "a",
                AssetKind::CoverFront,
                Provider::EsDe,
                first.clone(),
            ))
            .unwrap();
        cache
            .adopt_local(local(
                "a",
                AssetKind::CoverFront,
                Provider::Local,
                second.clone(),
            ))
            .unwrap();
        let order = [Provider::EsDe, Provider::Local];
        assert_eq!(
            cache
                .get(&key("a"), AssetKind::CoverFront, &[], &order)
                .unwrap()
                .path,
            first
        );
        std::fs::remove_file(&first).unwrap();
        assert_eq!(
            cache
                .get(&key("a"), AssetKind::CoverFront, &[], &order)
                .unwrap()
                .path,
            second
        );
        assert!(
            cache
                .get(&key("zzz"), AssetKind::CoverFront, &[], &order)
                .is_none()
        );
    }

    #[test]
    fn a_choice_the_user_made_wins_then_the_preferred_region_then_the_provider_order() {
        let engine = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(engine.path());
        let mut add = |name: &str, provider: Provider, region: Option<&str>, byte: u8| {
            let path = elsewhere.path().join(name);
            write(&path, &png(byte));
            let mut artwork = local("a", AssetKind::CoverFront, provider, path.clone());
            artwork.region = region.map(str::to_string);
            cache.adopt_local(artwork).unwrap();
            path
        };
        let japan = add("jp.png", Provider::ScreenScraper, Some("jp"), 1);
        let europe = add("eu.png", Provider::Local, Some("EU"), 2);
        let plain = add("none.png", Provider::EsDe, None, 3);
        let regions = vec!["eu".to_string(), "us".to_string()];
        let order = [Provider::ScreenScraper, Provider::Local, Provider::EsDe];
        let best = |cache: &AssetCache| {
            cache
                .get(&key("a"), AssetKind::CoverFront, &regions, &order)
                .unwrap()
                .path
        };
        assert_eq!(best(&cache), europe, "the preferred region first");
        std::fs::remove_file(&europe).unwrap();
        assert_eq!(
            best(&cache),
            plain,
            "no region beats a region not asked for"
        );
        std::fs::remove_file(&plain).unwrap();
        assert_eq!(best(&cache), japan);
        let chosen = elsewhere.path().join("mine.png");
        write(&chosen, &png(9));
        cache
            .adopt_local(local(
                "a",
                AssetKind::CoverFront,
                Provider::Manual,
                chosen.clone(),
            ))
            .unwrap();
        assert_eq!(best(&cache), chosen, "the user's choice always wins");
        assert_eq!(
            cache
                .entries(&key("a"), AssetKind::CoverFront, &regions, &order)
                .len(),
            2
        );
    }

    #[test]
    fn a_link_a_wrong_kind_a_relative_path_and_an_empty_file_are_refused() {
        let engine = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(engine.path());
        let real = elsewhere.path().join("real.png");
        write(&real, &png(1));
        let link = elsewhere.path().join("link.png");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let text = elsewhere.path().join("note.png");
        write(&text, b"this is not a picture");
        let empty = elsewhere.path().join("empty.png");
        write(&empty, b"");
        let (adopted, refused) = cache.adopt_local_batch(vec![
            local("a", AssetKind::CoverFront, Provider::Local, link),
            local("a", AssetKind::CoverFront, Provider::Local, text),
            local("a", AssetKind::CoverFront, Provider::Local, empty),
            local(
                "a",
                AssetKind::CoverFront,
                Provider::Local,
                PathBuf::from("relative.png"),
            ),
            local("a", AssetKind::CoverFront, Provider::Local, real),
        ]);
        assert_eq!(adopted.len(), 1);
        assert_eq!(refused.len(), 4);
    }

    #[test]
    fn the_same_picture_downloaded_twice_is_stored_once_and_both_paths_work() {
        use std::os::unix::fs::MetadataExt;
        let engine = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(engine.path());
        let first = cache.root().join("steamgriddb/aa/one.png");
        let second = cache.root().join("thegamesdb/bb/two.png");
        write(&first, &png(5));
        write(&second, &png(5));
        let one = cache
            .record_download(
                &key("a"),
                AssetKind::CoverFront,
                Some("us"),
                Provider::SteamGridDb,
                &first,
            )
            .unwrap();
        let two = cache
            .record_download(
                &key("b"),
                AssetKind::CoverFront,
                None,
                Provider::TheGamesDb,
                &second,
            )
            .unwrap();
        assert_eq!(one.sha256, two.sha256);
        let (first_meta, second_meta) = (
            std::fs::metadata(&first).unwrap(),
            std::fs::metadata(&second).unwrap(),
        );
        assert_eq!(first_meta.ino(), second_meta.ino(), "one file on disk");
        assert_eq!(std::fs::read(&second).unwrap(), png(5));
        // A different picture is its own file.
        let third = cache.root().join("steamgriddb/cc/three.png");
        write(&third, &png(6));
        cache
            .record_download(
                &key("c"),
                AssetKind::CoverFront,
                None,
                Provider::SteamGridDb,
                &third,
            )
            .unwrap();
        assert_ne!(std::fs::metadata(&third).unwrap().ino(), first_meta.ino());
    }

    #[test]
    fn the_index_survives_a_restart_and_a_damaged_line_costs_only_that_line() {
        let engine = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let picture = elsewhere.path().join("a.png");
        write(&picture, &png(1));
        {
            let cache = AssetCache::new(engine.path());
            cache
                .adopt_local(local(
                    "a",
                    AssetKind::Logo,
                    Provider::Local,
                    picture.clone(),
                ))
                .unwrap();
        }
        let index = engine.path().join("assets").join(INDEX_FILE_NAME);
        let mut text = std::fs::read_to_string(&index).unwrap();
        text.push_str("{ this line is damaged\n");
        std::fs::write(&index, text).unwrap();
        let restarted = AssetCache::new(engine.path());
        assert_eq!(
            restarted
                .get(&key("a"), AssetKind::Logo, &[], &[Provider::Local])
                .unwrap()
                .path,
            picture
        );
    }

    #[test]
    fn links_are_only_made_between_the_caches_own_files_and_an_adopted_original_is_never_touched() {
        use std::os::unix::fs::MetadataExt;
        let engine = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(engine.path());
        // A front-end picture adopted by reference.
        let original = outside.path().join("media/covers/Game.png");
        write(&original, &png(7));
        cache
            .adopt_local(local(
                "a",
                AssetKind::CoverFront,
                Provider::EsDe,
                original.clone(),
            ))
            .unwrap();
        // The same bytes downloaded into the cache: its own file, no link.
        let downloaded = cache.root().join("steamgriddb/aa/one.png");
        write(&downloaded, &png(7));
        cache
            .record_download(
                &key("b"),
                AssetKind::CoverFront,
                None,
                Provider::SteamGridDb,
                &downloaded,
            )
            .unwrap();
        assert_ne!(
            std::fs::metadata(&original).unwrap().ino(),
            std::fs::metadata(&downloaded).unwrap().ino()
        );
        assert_eq!(std::fs::metadata(&original).unwrap().nlink(), 1);
        // A picture outside the cache is refused, never linked.
        let stray = outside.path().join("stray.png");
        write(&stray, &png(7));
        assert!(
            cache
                .record_download(
                    &key("c"),
                    AssetKind::CoverFront,
                    None,
                    Provider::SteamGridDb,
                    &stray
                )
                .is_err()
        );
        assert_eq!(std::fs::metadata(&stray).unwrap().nlink(), 1);
    }

    #[test]
    fn removing_entries_deletes_only_what_the_cache_downloaded() {
        let engine = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let cache = AssetCache::new(engine.path());
        let original = outside.path().join("Game.png");
        write(&original, &png(1));
        let adopted = cache
            .adopt_local(local(
                "a",
                AssetKind::Logo,
                Provider::Local,
                original.clone(),
            ))
            .unwrap();
        cache.remove(&adopted).unwrap();
        assert_eq!(
            std::fs::read(&original).unwrap(),
            png(1),
            "the original is untouched"
        );
        assert!(
            cache
                .get(&key("a"), AssetKind::Logo, &[], &[Provider::Local])
                .is_none()
        );
        // A download is deleted; an identical linked copy stays readable.
        let first = cache.root().join("p/aa/one.png");
        let second = cache.root().join("q/bb/two.png");
        write(&first, &png(2));
        write(&second, &png(2));
        let one = cache
            .record_download(
                &key("b"),
                AssetKind::CoverFront,
                None,
                Provider::SteamGridDb,
                &first,
            )
            .unwrap();
        cache
            .record_download(
                &key("c"),
                AssetKind::CoverFront,
                None,
                Provider::TheGamesDb,
                &second,
            )
            .unwrap();
        cache.remove(&one).unwrap();
        assert!(!first.exists());
        assert_eq!(std::fs::read(&second).unwrap(), png(2));
        assert!(
            cache
                .get(&key("b"), AssetKind::CoverFront, &[], &[])
                .is_none()
        );
        // The removal survives a restart.
        let restarted = AssetCache::new(engine.path());
        assert!(
            restarted
                .get(&key("b"), AssetKind::CoverFront, &[], &[])
                .is_none()
        );
        assert!(
            restarted
                .get(&key("c"), AssetKind::CoverFront, &[], &[])
                .is_some()
        );
    }

    #[test]
    fn the_cache_place_and_ceiling_come_from_the_settings() {
        let engine = tempfile::tempdir().unwrap();
        let default = AssetCache::from_settings(engine.path()).unwrap();
        assert_eq!(default.root(), engine.path().join("assets"));
        let elsewhere = tempfile::tempdir().unwrap();
        let settings = ArtworkCacheSettings {
            root: Some(elsewhere.path().join("artwork")),
            max_bytes: Some(1234),
        };
        save_cache_settings(engine.path(), &settings).unwrap();
        assert_eq!(load_cache_settings(engine.path()).unwrap(), settings);
        let configured = AssetCache::from_settings(engine.path()).unwrap();
        assert_eq!(configured.root(), elsewhere.path().join("artwork"));
        let relative = ArtworkCacheSettings {
            root: Some(PathBuf::from("relative")),
            max_bytes: None,
        };
        assert!(save_cache_settings(engine.path(), &relative).is_err());
    }
}
