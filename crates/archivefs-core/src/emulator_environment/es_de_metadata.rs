//! Read-only ES-DE `gamelist.xml` metadata/media ingestion.
//!
//! This is intentionally an indexable provider snapshot, not an identity
//! resolver: DAT/hash evidence remains authoritative and provider conflicts
//! are retained as provenance.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

const MAX_GAMELIST_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_SYSTEM_DIRECTORIES: usize = 256;
const AMBIGUOUS_INDEX: usize = usize::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EsDeProviderStatus {
    Missing,
    Found,
    Unreadable,
    Invalid,
    Ready,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsDeMediaRefs {
    pub cover: Option<PathBuf>,
    pub thumbnail: Option<PathBuf>,
    pub marquee: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
    pub video: Option<PathBuf>,
    /// Found only by ES-DE's `downloaded_media` naming convention: the
    /// gamelist has no tags for these.
    pub title_screen: Option<PathBuf>,
    pub back_cover: Option<PathBuf>,
    pub fanart: Option<PathBuf>,
    /// Raw XML values are retained so a downloaded-media projection never
    /// loses the provider's original provenance.
    pub raw_cover: Option<String>,
    pub raw_thumbnail: Option<String>,
    pub raw_marquee: Option<String>,
    pub raw_screenshot: Option<String>,
    pub raw_video: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsDeGameEntry {
    pub path: PathBuf,
    /// Canonical ROM-root binding when discovery was given an explicit
    /// EmuWiz ROM root. The raw path remains the provider's original
    /// gamelist-relative path.
    pub canonical_path: Option<PathBuf>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub rating: Option<String>,
    pub release_date: Option<String>,
    pub developer: Option<String>,
    pub publisher: Option<String>,
    pub genre: Option<String>,
    pub players: Option<String>,
    pub media: EsDeMediaRefs,
    pub system: String,
    pub canonical_platform: Option<String>,
    pub provenance: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsDeProviderSnapshot {
    pub status: EsDeProviderStatus,
    pub gamelist_path: PathBuf,
    pub entries: Vec<EsDeGameEntry>,
    pub warnings: Vec<String>,
}

/// One cached, indexed view of an ES-DE snapshot.  Building this index is the
/// only place where provider XML and referenced media paths are read; lookups
/// are map operations and never walk the filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsDeProviderIndex {
    pub generation: u64,
    pub entries: Vec<EsDeGameEntry>,
    pub by_platform_path: BTreeMap<String, usize>,
    pub media: BTreeMap<PathBuf, EsDeMediaAvailability>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsDeProviderCollection {
    pub root: PathBuf,
    pub generation: u64,
    pub indexes: Vec<EsDeProviderIndex>,
    pub warnings: Vec<String>,
}

/// Discover the documented `gamelists/<system>/gamelist.xml` shape with one
/// bounded directory listing.  This is refresh-time work; callers retain the
/// returned collection and never parse XML during selected-game lookup.
pub fn discover_provider_snapshot(root: &Path, generation: u64) -> EsDeProviderCollection {
    discover_provider_snapshot_with_rom_root(root, generation, None)
}

pub fn discover_provider_snapshot_with_rom_root(
    root: &Path,
    generation: u64,
    canonical_rom_root: Option<&Path>,
) -> EsDeProviderCollection {
    let mut result = EsDeProviderCollection {
        root: root.to_path_buf(),
        generation,
        indexes: Vec::new(),
        warnings: Vec::new(),
    };
    let gamelists = root.join("gamelists");
    let Ok(entries) = fs::read_dir(&gamelists) else {
        result.warnings.push(format!(
            "ES-DE gamelists directory unavailable: {}",
            gamelists.display()
        ));
        return result;
    };
    let mut systems = entries.filter_map(Result::ok).collect::<Vec<_>>();
    systems.sort_by_key(|entry| entry.file_name());
    for directory in systems.into_iter().take(MAX_SYSTEM_DIRECTORIES) {
        let Ok(file_type) = directory.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let system = directory.file_name().to_string_lossy().into_owned();
        let path = directory.path().join("gamelist.xml");
        let Ok(xml) = read_bounded_gamelist(&path) else {
            result
                .warnings
                .push(format!("could not read {}", path.display()));
            continue;
        };
        result.indexes.push(parse_and_index_gamelist_with_roots(
            &path,
            &xml,
            &system,
            generation,
            &root.join("downloaded_media"),
            canonical_rom_root,
        ));
    }
    result
}

/// Which of `games` each `gamelists/<system>/gamelist.xml` under `es_de_root`
/// lists, read only, with the same bounded reads as discovery. A gamelist
/// path (`./file.zip`) is relative to `<ROM root>/<system>/`; each of
/// `rom_roots` is tried as it is written and as it resolves. The result maps
/// each listed game to the gamelists that name it.
pub fn gamelists_listing(
    es_de_root: &Path,
    rom_roots: &[PathBuf],
    games: &std::collections::BTreeSet<PathBuf>,
) -> BTreeMap<PathBuf, Vec<PathBuf>> {
    let mut listed: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    if games.is_empty() {
        return listed;
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    for root in rom_roots {
        for candidate in [Some(root.clone()), fs::canonicalize(root).ok()]
            .into_iter()
            .flatten()
        {
            if !roots.contains(&candidate) {
                roots.push(candidate);
            }
        }
    }
    let Ok(entries) = fs::read_dir(es_de_root.join("gamelists")) else {
        return listed;
    };
    let mut systems = entries.filter_map(Result::ok).collect::<Vec<_>>();
    systems.sort_by_key(|entry| entry.file_name());
    for directory in systems.into_iter().take(MAX_SYSTEM_DIRECTORIES) {
        if !directory.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let system = directory.file_name().to_string_lossy().into_owned();
        let path = directory.path().join("gamelist.xml");
        let Ok(xml) = read_bounded_gamelist(&path) else {
            continue;
        };
        // An empty root leaves `<system>/<file>` to join to each ROM root.
        let snapshot = parse_gamelist_with_media_root(
            &path,
            &xml,
            &system,
            |_| None,
            None,
            Some(Path::new("")),
        );
        let mut named = std::collections::BTreeSet::new();
        for relative in snapshot
            .entries
            .iter()
            .filter_map(|e| e.canonical_path.as_ref())
        {
            for root in &roots {
                let game = root.join(relative);
                if let Some(game) = games.get(&game) {
                    named.insert(game.clone());
                }
            }
        }
        for game in named {
            listed.entry(game).or_default().push(path.clone());
        }
    }
    listed
}

impl EsDeProviderCollection {
    pub fn lookup_path(&self, platform: &str, source: &Path) -> Option<EsDeResolvedEntry> {
        self.indexes
            .iter()
            .find_map(|index| index.lookup_path(platform, source))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EsDeMediaAvailability {
    pub exists: bool,
    pub readable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EsDeResolvedEntry {
    pub entry: EsDeGameEntry,
    pub media: EsDeMediaAvailabilitySet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EsDeMediaAvailabilitySet {
    pub cover: Option<EsDeMediaAvailability>,
    pub screenshot: Option<EsDeMediaAvailability>,
    pub video: Option<EsDeMediaAvailability>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EsDeMediaCoverage {
    pub entries: usize,
    pub cover_references: usize,
    pub covers_present: usize,
    pub screenshot_references: usize,
    pub screenshots_present: usize,
    pub video_references: usize,
    pub videos_present: usize,
}

/// Stable key used for exact provider matching.  Platform is part of the key
/// so two systems containing identically named files cannot collide.
pub fn provider_path_key(platform: &str, path: &Path) -> String {
    format!("{platform}\0{}", normalize_provider_path(path).display())
}

const MAX_SETTINGS_BYTES: u64 = 256 * 1024;

/// ES-DE's own `ROMDirectory` setting (`settings/es_settings.xml`). ES-DE
/// gamelist paths (`./file.zip`) are relative to `<ROMDirectory>/<system>/`, so
/// this is the root that makes them comparable with catalogue paths. Bounded
/// read; only a plain absolute path with no `..` component is accepted, and the
/// directory is never listed or created. An empty or missing value is `None`.
pub fn configured_rom_directory(es_de_root: &Path) -> Option<PathBuf> {
    let path = es_de_root.join("settings").join("es_settings.xml");
    let metadata = fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_SETTINGS_BYTES {
        return None;
    }
    let mut text = String::new();
    fs::File::open(&path)
        .ok()?
        .take(MAX_SETTINGS_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    parse_rom_directory_setting(&text)
}

fn parse_rom_directory_setting(text: &str) -> Option<PathBuf> {
    parse_directory_setting(text, "ROMDirectory")
}

/// ES-DE's own `MediaDirectory` setting (where `downloaded_media` lives when
/// the person moved it), read like [`configured_rom_directory`]. `None` when
/// empty or missing: then it is `<ES-DE>/downloaded_media`.
pub fn configured_media_directory(es_de_root: &Path) -> Option<PathBuf> {
    let path = es_de_root.join("settings").join("es_settings.xml");
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_SETTINGS_BYTES {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    parse_directory_setting(&text, "MediaDirectory")
}

fn parse_directory_setting(text: &str, name: &str) -> Option<PathBuf> {
    let start = text.find(&format!("name=\"{name}\""))?;
    let rest = &text[start..];
    let end = rest.find("/>").or_else(|| rest.find('>'))?;
    let element = &rest[..end];
    let value_at = element.find("value=\"")? + "value=\"".len();
    let value = &element[value_at..];
    let value = &value[..value.find('"')?];
    let value = value
        .replace("&amp;", "&")
        .replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    let value = value.trim();
    let candidate = Path::new(value);
    if value.is_empty()
        || value.contains('\0')
        || !candidate.is_absolute()
        || candidate
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return None;
    }
    Some(candidate.to_path_buf())
}

/// Build the one lookup index and cache existence/readability of every
/// referenced media item.  This intentionally performs no recursive scan.
pub fn index_snapshot(snapshot: &EsDeProviderSnapshot, generation: u64) -> EsDeProviderIndex {
    let mut index = EsDeProviderIndex {
        generation,
        entries: snapshot.entries.clone(),
        by_platform_path: BTreeMap::new(),
        media: BTreeMap::new(),
    };
    for (position, entry) in index.entries.iter().enumerate() {
        if let Some(platform) = entry.canonical_platform.as_deref() {
            index
                .by_platform_path
                .entry(provider_path_key(
                    platform,
                    entry.canonical_path.as_deref().unwrap_or(&entry.path),
                ))
                .and_modify(|existing| {
                    if *existing != AMBIGUOUS_INDEX
                        && snapshot
                            .entries
                            .get(*existing)
                            .is_some_and(|prior| !same_entry(prior, entry))
                    {
                        *existing = AMBIGUOUS_INDEX;
                    }
                })
                .or_insert(position);
        }
        for path in [
            entry.media.cover.as_ref(),
            entry.media.screenshot.as_ref(),
            entry.media.video.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            index
                .media
                .entry(normalize_provider_path(path))
                .or_insert_with(|| {
                    let exists = fs::symlink_metadata(path)
                        .map(|m| m.is_file())
                        .unwrap_or(false);
                    let readable = exists && fs::File::open(path).is_ok();
                    EsDeMediaAvailability { exists, readable }
                });
        }
    }
    index
}

impl EsDeProviderIndex {
    pub fn coverage(&self) -> EsDeMediaCoverage {
        let mut coverage = EsDeMediaCoverage {
            entries: self.entries.len(),
            ..Default::default()
        };
        for entry in &self.entries {
            for (reference, refs, present) in [
                (
                    entry.media.cover.as_ref(),
                    &mut coverage.cover_references,
                    &mut coverage.covers_present,
                ),
                (
                    entry.media.screenshot.as_ref(),
                    &mut coverage.screenshot_references,
                    &mut coverage.screenshots_present,
                ),
                (
                    entry.media.video.as_ref(),
                    &mut coverage.video_references,
                    &mut coverage.videos_present,
                ),
            ] {
                if let Some(path) = reference {
                    *refs += 1;
                    if self
                        .media
                        .get(&normalize_provider_path(path))
                        .is_some_and(|state| state.exists && state.readable)
                    {
                        *present += 1;
                    }
                }
            }
        }
        coverage
    }

    pub fn lookup_path(&self, platform: &str, source: &Path) -> Option<EsDeResolvedEntry> {
        let position = *self
            .by_platform_path
            .get(&provider_path_key(platform, source))?;
        if position == AMBIGUOUS_INDEX {
            return None;
        }
        let entry = self.entries.get(position)?.clone();
        let media = EsDeMediaAvailabilitySet {
            cover: entry
                .media
                .cover
                .as_ref()
                .and_then(|p| self.media.get(&normalize_provider_path(p)).copied()),
            screenshot: entry
                .media
                .screenshot
                .as_ref()
                .and_then(|p| self.media.get(&normalize_provider_path(p)).copied()),
            video: entry
                .media
                .video
                .as_ref()
                .and_then(|p| self.media.get(&normalize_provider_path(p)).copied()),
        };
        Some(EsDeResolvedEntry { entry, media })
    }
}

fn normalize_provider_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve an ES-DE system name through the existing reviewed mapping.  No
/// reverse mapping table is maintained here.
pub fn canonical_platform_for_system(system: &str) -> Option<&'static str> {
    crate::launch::es_de_export::ES_DE_SYSTEM_MAP
        .iter()
        .find(|mapping| mapping.es_de_system.eq_ignore_ascii_case(system))
        .map(|mapping| mapping.platform_id)
        .or_else(|| {
            crate::launch::es_de_export::ES_DE_SYSTEM_MAP
                .iter()
                .find(|mapping| mapping.es_de_fullname.eq_ignore_ascii_case(system))
                .map(|mapping| mapping.platform_id)
        })
        // ES-DE has both `genesis` and `megadrive` folders for the same
        // Mega Drive hardware; the reviewed forward mapping intentionally
        // chooses `megadrive`, so this reverse synonym reuses that row.
        .or_else(|| {
            system
                .eq_ignore_ascii_case("genesis")
                .then_some("MegaDrive")
        })
}

/// Parse one explicitly supplied gamelist using the reviewed mapping, then
/// build its indexed provider view.  Callers can combine several snapshots
/// without changing the parser or introducing directory recursion.
pub fn parse_and_index_gamelist(
    gamelist_path: &Path,
    xml: &[u8],
    system: &str,
    generation: u64,
) -> EsDeProviderIndex {
    let snapshot = parse_gamelist(gamelist_path, xml, system, |name| {
        canonical_platform_for_system(name).map(str::to_string)
    });
    index_snapshot(&snapshot, generation)
}

/// Parse and index a gamelist using the ES-DE downloaded-media root. This is
/// the production refresh path; media is resolved deterministically here and
/// existence/readability is cached by `index_snapshot`, never during lookup.
pub fn parse_and_index_gamelist_with_media_root(
    gamelist_path: &Path,
    xml: &[u8],
    system: &str,
    generation: u64,
    media_root: &Path,
) -> EsDeProviderIndex {
    parse_and_index_gamelist_with_roots(gamelist_path, xml, system, generation, media_root, None)
}

pub fn parse_and_index_gamelist_with_roots(
    gamelist_path: &Path,
    xml: &[u8],
    system: &str,
    generation: u64,
    media_root: &Path,
    canonical_rom_root: Option<&Path>,
) -> EsDeProviderIndex {
    let mut snapshot = parse_gamelist_with_media_root(
        gamelist_path,
        xml,
        system,
        |name| canonical_platform_for_system(name).map(str::to_string),
        Some(media_root),
        canonical_rom_root,
    );
    apply_downloaded_media_convention(&mut snapshot, media_root, system);
    index_snapshot(&snapshot, generation)
}

const MEDIA_EXTENSIONS: [&str; 4] = ["png", "jpg", "jpeg", "webp"];

/// ES-DE stores scraped media as
/// `downloaded_media/<system>/<type>/<ROM file stem>.<ext>` whether or not the
/// gamelist mentions it (a gamelist without `<image>` tags still has covers on
/// disk). For an entry that has no tag-derived cover/screenshot, look for that
/// conventional file. The name comes from the entry's own ROM path, not from a
/// title, so this is ES-DE's own file-to-media mapping, and only regular files
/// that exist are used. Tag-derived references always win. Bounded: a few
/// direct `stat` calls per entry, no directory listing.
fn apply_downloaded_media_convention(
    snapshot: &mut EsDeProviderSnapshot,
    media_root: &Path,
    system: &str,
) {
    if system.is_empty()
        || Path::new(system)
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return;
    }
    for entry in &mut snapshot.entries {
        let Some(stem) = entry.path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if stem.is_empty() || stem.contains('/') || stem.contains('\\') {
            continue;
        }
        let find = |categories: &[&str]| -> Option<PathBuf> {
            for category in categories {
                for extension in MEDIA_EXTENSIONS {
                    let path = media_root
                        .join(system)
                        .join(category)
                        .join(format!("{stem}.{extension}"));
                    if fs::symlink_metadata(&path)
                        .map(|metadata| metadata.is_file())
                        .unwrap_or(false)
                    {
                        return Some(path);
                    }
                }
            }
            None
        };
        let mut applied = Vec::new();
        if entry.media.cover.is_none()
            && let Some(path) = find(&["covers", "miximages"])
        {
            entry.media.cover = Some(path);
            applied.push("cover");
        }
        if entry.media.screenshot.is_none()
            && let Some(path) = find(&["screenshots", "titlescreens"])
        {
            entry.media.screenshot = Some(path);
            applied.push("screenshot");
        }
        // The other picture kinds ES-DE keeps, each under its own folder.
        if entry.media.marquee.is_none()
            && let Some(path) = find(&["marquees"])
        {
            entry.media.marquee = Some(path);
            applied.push("marquee");
        }
        if entry.media.title_screen.is_none()
            && let Some(path) = find(&["titlescreens"])
        {
            entry.media.title_screen = Some(path);
            applied.push("title screen");
        }
        if entry.media.back_cover.is_none()
            && let Some(path) = find(&["backcovers"])
        {
            entry.media.back_cover = Some(path);
            applied.push("back cover");
        }
        if entry.media.fanart.is_none()
            && let Some(path) = find(&["fanart"])
        {
            entry.media.fanart = Some(path);
            applied.push("fanart");
        }
        if !applied.is_empty() {
            entry.provenance.push_str(&format!(
                "; {} from ES-DE downloaded_media naming convention",
                applied.join("+")
            ));
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawGameList {
    #[serde(rename = "game", default)]
    games: Vec<RawGame>,
}

#[derive(Debug, Deserialize)]
struct RawGame {
    path: String,
    name: Option<String>,
    desc: Option<String>,
    rating: Option<String>,
    releasedate: Option<String>,
    developer: Option<String>,
    publisher: Option<String>,
    genre: Option<String>,
    players: Option<String>,
    image: Option<String>,
    thumbnail: Option<String>,
    marquee: Option<String>,
    video: Option<String>,
    screenshot: Option<String>,
}

/// Parses one bounded ES-DE gamelist. `system_map` is supplied by the caller
/// from the existing reviewed platform mapping; no second mapping table is
/// created here.
pub fn parse_gamelist(
    gamelist_path: &Path,
    xml: &[u8],
    system: &str,
    system_map: impl Fn(&str) -> Option<String>,
) -> EsDeProviderSnapshot {
    parse_gamelist_with_media_root(gamelist_path, xml, system, system_map, None, None)
}

fn parse_gamelist_with_media_root(
    gamelist_path: &Path,
    xml: &[u8],
    system: &str,
    system_map: impl Fn(&str) -> Option<String>,
    media_root: Option<&Path>,
    canonical_rom_root: Option<&Path>,
) -> EsDeProviderSnapshot {
    let mut snapshot = EsDeProviderSnapshot {
        status: EsDeProviderStatus::Found,
        gamelist_path: gamelist_path.to_path_buf(),
        entries: Vec::new(),
        warnings: Vec::new(),
    };
    if xml.len() > MAX_GAMELIST_BYTES {
        snapshot.status = EsDeProviderStatus::Invalid;
        snapshot
            .warnings
            .push("gamelist exceeds the bounded size limit".into());
        return snapshot;
    }
    let parsed: RawGameList = match quick_xml::de::from_reader(xml) {
        Ok(value) => value,
        Err(error) => {
            snapshot.status = EsDeProviderStatus::Invalid;
            snapshot
                .warnings
                .push(format!("gamelist XML is invalid: {error}"));
            return snapshot;
        }
    };
    let base = gamelist_path.parent().unwrap_or_else(|| Path::new("."));
    for (index, game) in parsed.games.into_iter().enumerate() {
        let Some(path) = safe_reference(base, &game.path) else {
            snapshot
                .warnings
                .push(format!("entry {index} has an unsafe or invalid game path"));
            continue;
        };
        let media = EsDeMediaRefs {
            cover: resolve_media_ref(
                base,
                media_root,
                system,
                game.image.as_deref(),
                MediaKind::Image,
            ),
            thumbnail: resolve_media_ref(
                base,
                media_root,
                system,
                game.thumbnail.as_deref(),
                MediaKind::Thumbnail,
            ),
            marquee: resolve_media_ref(
                base,
                media_root,
                system,
                game.marquee.as_deref(),
                MediaKind::Marquee,
            ),
            screenshot: resolve_media_ref(
                base,
                media_root,
                system,
                game.screenshot.as_deref(),
                MediaKind::Screenshot,
            ),
            video: resolve_media_ref(
                base,
                media_root,
                system,
                game.video.as_deref(),
                MediaKind::Video,
            ),
            title_screen: None,
            back_cover: None,
            fanart: None,
            raw_cover: game.image,
            raw_thumbnail: game.thumbnail,
            raw_marquee: game.marquee,
            raw_screenshot: game.screenshot,
            raw_video: game.video,
        };
        snapshot.entries.push(EsDeGameEntry {
            path,
            canonical_path: canonical_rom_root
                .and_then(|root| canonical_game_path(root, system, &game.path)),
            name: game.name.filter(|value| !value.trim().is_empty()),
            description: game.desc,
            rating: game.rating,
            release_date: game.releasedate,
            developer: game.developer,
            publisher: game.publisher,
            genre: game.genre,
            players: game.players,
            media,
            system: system.to_string(),
            canonical_platform: system_map(system),
            provenance: format!("ES-DE gamelist {} entry {index}", gamelist_path.display()),
        });
    }
    snapshot.status = EsDeProviderStatus::Ready;
    snapshot
}

pub(crate) fn canonical_game_path(root: &Path, system: &str, raw: &str) -> Option<PathBuf> {
    let value = raw.trim();
    let path = Path::new(value);
    if value.is_empty()
        || value.contains('\0')
        || path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return None;
    }
    let system_path = Path::new(system);
    if system.is_empty()
        || system_path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    Some(root.join(system_path).join(path))
}

fn same_entry(left: &EsDeGameEntry, right: &EsDeGameEntry) -> bool {
    left.path == right.path
        && left.canonical_path == right.canonical_path
        && left.name == right.name
        && left.description == right.description
        && left.rating == right.rating
        && left.release_date == right.release_date
        && left.developer == right.developer
        && left.publisher == right.publisher
        && left.genre == right.genre
        && left.players == right.players
        && left.media == right.media
        && left.system == right.system
        && left.canonical_platform == right.canonical_platform
}

pub(crate) fn read_bounded_gamelist(path: &Path) -> Result<Vec<u8>, String> {
    read_bounded_list(path, MAX_GAMELIST_BYTES)
}

pub(crate) fn read_bounded_list(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if metadata.file_type().is_symlink() {
        return Err("gamelist symlink refused".into());
    }
    if !metadata.file_type().is_file() {
        return Err("gamelist is not a regular file".into());
    }
    if metadata.len() > limit as u64 {
        return Err("gamelist exceeds the bounded size limit".into());
    }
    let file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::with_capacity(metadata.len().min(limit as u64) as usize);
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > limit {
        return Err("gamelist grew beyond the bounded size limit".into());
    }
    Ok(bytes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MediaKind {
    Image,
    Thumbnail,
    Marquee,
    Screenshot,
    Video,
}

fn resolve_media_ref(
    gamelist_base: &Path,
    media_root: Option<&Path>,
    system: &str,
    raw: Option<&str>,
    kind: MediaKind,
) -> Option<PathBuf> {
    let raw = raw?;
    let safe = safe_reference(gamelist_base, raw)?;
    let Some(media_root) = media_root else {
        return Some(safe);
    };
    resolve_downloaded_media_ref(media_root, system, raw, kind)
}

fn resolve_downloaded_media_ref(
    media_root: &Path,
    system: &str,
    raw: &str,
    kind: MediaKind,
) -> Option<PathBuf> {
    let raw_path = Path::new(raw.trim());
    let mut components = raw_path.components();
    if matches!(components.next(), Some(Component::CurDir)) {
        // ES-DE's stored references conventionally begin with `./`.
    } else {
        return None;
    }
    let directory = components.next()?.as_os_str().to_str()?;
    let file = components.next()?.as_os_str().to_str()?;
    if directory != "images" && directory != "videos" {
        return None;
    }
    if components.next().is_some() {
        return None;
    }
    let (category, suffix) = match kind {
        MediaKind::Image => ("miximages", "-image"),
        MediaKind::Thumbnail => ("covers", "-thumb"),
        MediaKind::Marquee => ("marquees", "-marquee"),
        MediaKind::Screenshot => ("screenshots", "-image"),
        MediaKind::Video => ("videos", "-video"),
    };
    if (kind == MediaKind::Video) != (directory == "videos") {
        return None;
    }
    let path = Path::new(file);
    let extension = path.extension()?.to_str()?;
    let stem = path.file_stem()?.to_str()?;
    let basename = stem.strip_suffix(suffix)?;
    if basename.is_empty() || basename.contains('/') || basename.contains('\\') {
        return None;
    }
    Some(
        media_root
            .join(system)
            .join(category)
            .join(format!("{basename}.{extension}")),
    )
}

fn safe_reference(base: &Path, raw: &str) -> Option<PathBuf> {
    let value = raw.trim();
    if value.is_empty() || value.contains('\0') {
        return None;
    }
    let path = Path::new(value);
    if path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return None;
    }
    Some(base.join(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_media_fields_and_preserves_platform_provenance() {
        let xml = br#"<gameList><game><path>./../roms/game.zip</path><name>Bad</name></game><game><path>game.rom</path><name>Good</name><image>media/cover.png</image><screenshot>media/shot.png</screenshot><video>media/demo.mp4</video></game></gameList>"#;
        let snapshot = parse_gamelist(
            Path::new("/esde/gamelists/nes/gamelist.xml"),
            xml,
            "nes",
            |system| (system == "nes").then(|| "NES".into()),
        );
        assert_eq!(snapshot.status, EsDeProviderStatus::Ready);
        assert_eq!(snapshot.entries.len(), 1);
        let entry = &snapshot.entries[0];
        assert_eq!(entry.canonical_platform.as_deref(), Some("NES"));
        assert!(entry.media.cover.is_some());
        assert!(entry.media.screenshot.is_some());
        assert!(entry.media.video.is_some());
        assert!(entry.provenance.contains("entry 1"));
        assert!(
            snapshot
                .warnings
                .iter()
                .any(|warning| warning.contains("unsafe"))
        );
    }

    #[test]
    fn malformed_and_oversized_lists_fail_closed() {
        let malformed = parse_gamelist(Path::new("list.xml"), b"<gameList>", "nes", |_| None);
        assert_eq!(malformed.status, EsDeProviderStatus::Invalid);
        let oversized = parse_gamelist(
            Path::new("list.xml"),
            &vec![b'x'; MAX_GAMELIST_BYTES + 1],
            "nes",
            |_| None,
        );
        assert_eq!(oversized.status, EsDeProviderStatus::Invalid);
    }

    #[test]
    fn indexed_lookup_is_exact_and_uses_cached_media_state() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("gamelist.xml");
        let cover = dir.path().join("cover.png");
        std::fs::write(&cover, b"png").unwrap();
        let xml = br#"<gameList><game><path>./game.rom</path><name>Example</name><image>./cover.png</image></game></gameList>"#;
        let index = parse_and_index_gamelist(&list, xml, "nes", 7);
        let hit = index
            .lookup_path("NES", &dir.path().join("./game.rom"))
            .unwrap();
        assert_eq!(hit.entry.name.as_deref(), Some("Example"));
        assert_eq!(
            hit.media.cover,
            Some(EsDeMediaAvailability {
                exists: true,
                readable: true
            })
        );
        assert!(
            index
                .lookup_path("SNES", &dir.path().join("game.rom"))
                .is_none()
        );
    }

    #[test]
    fn reverse_mapping_reuses_reviewed_es_de_rows() {
        assert_eq!(canonical_platform_for_system("genesis"), Some("MegaDrive"));
        assert_eq!(
            canonical_platform_for_system("Nintendo GameCube"),
            Some("GameCube")
        );
        assert_eq!(canonical_platform_for_system("not-a-system"), None);
    }

    #[test]
    fn provider_discovery_is_bounded_and_refresh_generation_is_retained() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("gamelists/nes")).unwrap();
        std::fs::write(
            dir.path().join("gamelists/nes/gamelist.xml"),
            b"<gameList/>",
        )
        .unwrap();
        let snapshot = discover_provider_snapshot(dir.path(), 42);
        assert_eq!(snapshot.generation, 42);
        assert_eq!(snapshot.indexes.len(), 1);
        assert_eq!(snapshot.indexes[0].generation, 42);
    }

    #[test]
    fn production_media_root_resolves_exact_cover_screenshot_and_video_paths() {
        let dir = tempfile::tempdir().unwrap();
        let media_root = dir.path().join("downloaded_media");
        for (category, name) in [
            ("miximages", "Example.png"),
            ("screenshots", "Example.png"),
            ("videos", "Example.mp4"),
        ] {
            let path = media_root.join("nes").join(category);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join(name), b"media").unwrap();
        }
        let list = dir.path().join("gamelists/nes/gamelist.xml");
        let xml = br#"<gameList><game><path>./game.rom</path><image>./images/Example-image.png</image><screenshot>./images/Example-image.png</screenshot><video>./videos/Example-video.mp4</video></game></gameList>"#;
        let index = parse_and_index_gamelist_with_media_root(&list, xml, "nes", 9, &media_root);
        let hit = index
            .lookup_path("NES", &dir.path().join("gamelists/nes/game.rom"))
            .unwrap();
        assert_eq!(
            hit.entry.media.raw_cover.as_deref(),
            Some("./images/Example-image.png")
        );
        assert_eq!(
            hit.entry.media.cover,
            Some(media_root.join("nes/miximages/Example.png"))
        );
        assert_eq!(
            hit.entry.media.screenshot,
            Some(media_root.join("nes/screenshots/Example.png"))
        );
        assert_eq!(
            hit.entry.media.video,
            Some(media_root.join("nes/videos/Example.mp4"))
        );
        assert!(hit.media.cover.unwrap().exists);
        assert!(hit.media.screenshot.unwrap().exists);
        assert!(hit.media.video.unwrap().exists);
        assert_eq!(index.generation, 9);
    }

    #[test]
    fn downloaded_media_resolution_is_exact_case_sensitive_and_missing_stays_unresolved() {
        let dir = tempfile::tempdir().unwrap();
        let media_root = dir.path().join("downloaded_media");
        let cover_dir = media_root.join("nes/miximages");
        std::fs::create_dir_all(&cover_dir).unwrap();
        std::fs::write(cover_dir.join("Exact.png"), b"media").unwrap();
        let list = dir.path().join("gamelists/nes/gamelist.xml");
        let xml = br#"<gameList><game><path>./exact.rom</path><image>./images/Exact-image.png</image><video>./videos/Missing-video.mp4</video></game><game><path>./case.rom</path><image>./images/exact-image.png</image></game><game><path>./escape.rom</path><image>./images/../Exact-image.png</image></game></gameList>"#;
        let index = parse_and_index_gamelist_with_media_root(&list, xml, "nes", 12, &media_root);
        let exact = index
            .lookup_path("NES", &dir.path().join("gamelists/nes/exact.rom"))
            .unwrap();
        assert!(exact.media.cover.unwrap().exists);
        assert!(!exact.media.video.unwrap().exists);
        let case = index
            .lookup_path("NES", &dir.path().join("gamelists/nes/case.rom"))
            .unwrap();
        assert!(!case.media.cover.unwrap().exists);
        let escaped = index
            .lookup_path("NES", &dir.path().join("gamelists/nes/escape.rom"))
            .unwrap();
        assert!(escaped.entry.media.cover.is_none());
    }

    #[test]
    fn lookup_uses_cached_generation_without_filesystem_rescan() {
        let dir = tempfile::tempdir().unwrap();
        let media_root = dir.path().join("downloaded_media");
        let media = media_root.join("nes/miximages");
        std::fs::create_dir_all(&media).unwrap();
        std::fs::write(media.join("Example.png"), b"media").unwrap();
        let list = dir.path().join("gamelists/nes/gamelist.xml");
        let xml = br#"<gameList><game><path>./game.rom</path><image>./images/Example-image.png</image></game></gameList>"#;
        let index = parse_and_index_gamelist_with_media_root(&list, xml, "nes", 33, &media_root);
        std::fs::remove_file(media.join("Example.png")).unwrap();
        let hit = index
            .lookup_path("NES", &dir.path().join("gamelists/nes/game.rom"))
            .unwrap();
        assert!(hit.media.cover.unwrap().exists);
        assert_eq!(index.generation, 33);
    }

    #[test]
    fn discovered_gamelist_reads_are_bounded_at_the_exact_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gamelist.xml");
        std::fs::write(&path, b"<gameList/>").unwrap();
        assert_eq!(read_bounded_gamelist(&path).unwrap(), b"<gameList/>");
        std::fs::write(&path, vec![b'x'; MAX_GAMELIST_BYTES]).unwrap();
        assert_eq!(
            read_bounded_gamelist(&path).unwrap().len(),
            MAX_GAMELIST_BYTES
        );
        std::fs::write(&path, vec![b'x'; MAX_GAMELIST_BYTES + 1]).unwrap();
        assert!(read_bounded_gamelist(&path).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn discovered_symlinked_gamelist_is_refused_without_following_target() {
        let dir = tempfile::tempdir().unwrap();
        let system = dir.path().join("gamelists/nes");
        std::fs::create_dir_all(&system).unwrap();
        let target = dir.path().join("target.xml");
        std::fs::write(
            &target,
            b"<gameList><game><path>./game.rom</path></game></gameList>",
        )
        .unwrap();
        std::os::unix::fs::symlink(&target, system.join("gamelist.xml")).unwrap();
        let snapshot = discover_provider_snapshot(dir.path(), 1);
        assert!(snapshot.indexes.is_empty());
        assert!(
            snapshot
                .warnings
                .iter()
                .any(|warning| warning.contains("could not read"))
        );
    }

    #[test]
    fn canonical_rom_root_binds_different_installation_roots_by_platform_and_relative_path() {
        let dir = tempfile::tempdir().unwrap();
        let canonical_root = dir.path().join("emuwiz-roms");
        let list = dir.path().join("esde/gamelists/nes/gamelist.xml");
        let xml = br#"<gameList><game><path>./Lemmings.zip</path><name>Lemmings</name></game></gameList>"#;
        let index = parse_and_index_gamelist_with_roots(
            &list,
            xml,
            "nes",
            2,
            &dir.path().join("esde/downloaded_media"),
            Some(&canonical_root),
        );
        let hit = index.lookup_path("NES", &canonical_root.join("nes/Lemmings.zip"));
        assert_eq!(hit.unwrap().entry.name.as_deref(), Some("Lemmings"));
        assert!(
            index
                .lookup_path("NES", &dir.path().join("other-root/Lemmings.zip"))
                .is_none()
        );
    }

    #[test]
    fn external_listing_reads_which_gamelists_name_each_game_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let roms = dir.path().join("roms");
        std::fs::create_dir_all(roms.join("snes")).unwrap();
        let linked_roms = dir.path().join("ROMs");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&roms, &linked_roms).unwrap();
        let esde = dir.path().join("ES-DE");
        let snes = esde.join("gamelists/snes/gamelist.xml");
        std::fs::create_dir_all(snes.parent().unwrap()).unwrap();
        let xml = r#"<gameList><game><path>./Game (USA).zip</path><name>Game</name></game><game><path>../escape.zip</path></game></gameList>"#;
        std::fs::write(&snes, xml).unwrap();
        let nes = esde.join("gamelists/nes/gamelist.xml");
        std::fs::create_dir_all(nes.parent().unwrap()).unwrap();
        std::fs::write(
            &nes,
            "<gameList><game><path>./Game (USA).zip</path></game></gameList>",
        )
        .unwrap();
        let game = roms.join("snes/Game (USA).zip");
        let games = std::collections::BTreeSet::from([
            game.clone(),
            roms.join("escape.zip"),
            roms.join("snes/Unlisted.zip"),
        ]);

        // ES-DE's ROM folder is a link to the library: still matched.
        let listed = gamelists_listing(&esde, &[linked_roms], &games);

        assert_eq!(listed, BTreeMap::from([(game, vec![snes.clone()])]));
        assert_eq!(std::fs::read_to_string(&snes).unwrap(), xml);
        assert!(
            gamelists_listing(&esde, std::slice::from_ref(&roms), &Default::default()).is_empty()
        );
        assert!(gamelists_listing(&dir.path().join("absent"), &[roms], &games).is_empty());
    }

    #[test]
    fn identical_duplicates_deduplicate_but_conflicting_duplicates_become_ambiguous() {
        let list = Path::new("/esde/gamelists/nes/gamelist.xml");
        let identical = br#"<gameList><game><path>./game.rom</path><name>Same</name></game><game><path>./game.rom</path><name>Same</name></game></gameList>"#;
        let index = parse_and_index_gamelist(list, identical, "nes", 1);
        assert!(
            index
                .lookup_path("NES", &list.parent().unwrap().join("game.rom"))
                .is_some()
        );
        let conflicting = br#"<gameList><game><path>./game.rom</path><name>One</name></game><game><path>./game.rom</path><name>Two</name></game></gameList>"#;
        let index = parse_and_index_gamelist(list, conflicting, "nes", 1);
        assert!(
            index
                .lookup_path("NES", &list.parent().unwrap().join("game.rom"))
                .is_none()
        );
    }

    #[test]
    fn malformed_system_does_not_discard_a_valid_system_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("gamelists/nes")).unwrap();
        std::fs::create_dir_all(dir.path().join("gamelists/snes")).unwrap();
        std::fs::write(
            dir.path().join("gamelists/nes/gamelist.xml"),
            b"<gameList><game><path>./good.rom</path></game></gameList>",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("gamelists/snes/gamelist.xml"),
            b"<gameList>",
        )
        .unwrap();
        let snapshot = discover_provider_snapshot(dir.path(), 4);
        assert_eq!(snapshot.indexes.len(), 2);
        assert_eq!(snapshot.indexes[0].entries.len(), 1);
        assert_eq!(snapshot.indexes[1].entries.len(), 0);
    }

    #[test]
    fn downloaded_media_projection_covers_all_supported_local_roles() {
        let dir = tempfile::tempdir().unwrap();
        let media_root = dir.path().join("downloaded_media");
        for (category, name) in [
            ("miximages", "Game.png"),
            ("covers", "Game.png"),
            ("marquees", "Game.png"),
            ("screenshots", "Game.png"),
            ("videos", "Game.mp4"),
        ] {
            let path = media_root.join("nes").join(category);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join(name), b"media").unwrap();
        }
        let list = dir.path().join("gamelists/nes/gamelist.xml");
        let xml = br#"<gameList><game><path>./Game.zip</path><image>./images/Game-image.png</image><thumbnail>./images/Game-thumb.png</thumbnail><marquee>./images/Game-marquee.png</marquee><screenshot>./images/Game-image.png</screenshot><video>./videos/Game-video.mp4</video></game></gameList>"#;
        let index = parse_and_index_gamelist_with_media_root(&list, xml, "nes", 5, &media_root);
        let entry = &index.entries[0];
        assert_eq!(
            entry.media.cover,
            Some(media_root.join("nes/miximages/Game.png"))
        );
        assert_eq!(
            entry.media.thumbnail,
            Some(media_root.join("nes/covers/Game.png"))
        );
        assert_eq!(
            entry.media.marquee,
            Some(media_root.join("nes/marquees/Game.png"))
        );
        assert_eq!(
            entry.media.screenshot,
            Some(media_root.join("nes/screenshots/Game.png"))
        );
        assert_eq!(
            entry.media.video,
            Some(media_root.join("nes/videos/Game.mp4"))
        );
        for path in [
            entry.media.cover.as_ref(),
            entry.media.thumbnail.as_ref(),
            entry.media.marquee.as_ref(),
            entry.media.screenshot.as_ref(),
            entry.media.video.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            assert!(path.starts_with(&media_root));
        }
    }

    #[test]
    fn rom_directory_setting_is_read_from_es_settings_text() {
        let xml = "<?xml version=\"1.0\"?>\n<string name=\"MediaDirectory\" value=\"\" />\n<string name=\"ROMDirectory\" value=\"/mnt/usb &amp; games\" />\n";
        assert_eq!(
            parse_rom_directory_setting(xml),
            Some(PathBuf::from("/mnt/usb & games"))
        );
    }

    #[test]
    fn rom_directory_setting_refuses_empty_relative_and_parent_paths() {
        for value in ["", "relative/dir", "/a/../b"] {
            let xml = format!("<string name=\"ROMDirectory\" value=\"{value}\" />");
            assert_eq!(parse_rom_directory_setting(&xml), None, "{value:?}");
        }
        assert_eq!(
            parse_rom_directory_setting("<string name=\"Other\" value=\"/x\" />"),
            None
        );
    }

    #[test]
    fn rom_directory_is_read_only_from_a_bounded_regular_file() {
        let directory = tempfile::tempdir().unwrap();
        assert_eq!(configured_rom_directory(directory.path()), None);
        fs::create_dir_all(directory.path().join("settings")).unwrap();
        fs::write(
            directory.path().join("settings/es_settings.xml"),
            "<string name=\"ROMDirectory\" value=\"/roms\" />",
        )
        .unwrap();
        assert_eq!(
            configured_rom_directory(directory.path()),
            Some(PathBuf::from("/roms"))
        );
    }

    #[test]
    fn conventional_media_is_found_for_entries_without_tags() {
        let directory = tempfile::tempdir().unwrap();
        let media = directory.path().join("downloaded_media");
        fs::create_dir_all(media.join("apple2/covers")).unwrap();
        fs::create_dir_all(media.join("apple2/screenshots")).unwrap();
        fs::write(media.join("apple2/covers/Adventure (USA).png"), b"png").unwrap();
        fs::write(media.join("apple2/screenshots/Adventure (USA).jpg"), b"jpg").unwrap();
        let xml = b"<gameList><game><path>./Adventure (USA).dsk</path><name>Adventure</name></game><game><path>./Other (USA).dsk</path></game></gameList>";
        let index = parse_and_index_gamelist_with_roots(
            Path::new("/es/gamelists/apple2/gamelist.xml"),
            xml,
            "apple2",
            1,
            &media,
            Some(Path::new("/roms")),
        );
        let found = index
            .lookup_path("Apple II", Path::new("/roms/apple2/Adventure (USA).dsk"))
            .expect("exact platform + path match");
        assert_eq!(
            found.entry.media.cover,
            Some(media.join("apple2/covers/Adventure (USA).png"))
        );
        assert_eq!(found.media.cover.map(|m| m.exists), Some(true));
        assert_eq!(
            found.entry.media.screenshot,
            Some(media.join("apple2/screenshots/Adventure (USA).jpg"))
        );
        assert!(found.entry.provenance.contains("naming convention"));
        // No file on disk, no invented media; a similar title never matches.
        let other = index
            .lookup_path("Apple II", Path::new("/roms/apple2/Other (USA).dsk"))
            .unwrap();
        assert_eq!(other.entry.media.cover, None);
        assert!(
            index
                .lookup_path("Apple II", Path::new("/roms/apple2/Adventure (Europe).dsk"))
                .is_none()
        );
    }

    #[test]
    fn marquees_title_screens_back_covers_and_fanart_on_disk_are_found_too() {
        let directory = tempfile::tempdir().unwrap();
        let media = directory.path().join("downloaded_media");
        for (folder, extension) in [
            ("marquees", "png"),
            ("titlescreens", "png"),
            ("backcovers", "jpg"),
            ("fanart", "jpg"),
        ] {
            fs::create_dir_all(media.join("apple2").join(folder)).unwrap();
            fs::write(
                media
                    .join("apple2")
                    .join(folder)
                    .join(format!("Adventure (USA).{extension}")),
                b"x",
            )
            .unwrap();
        }
        // A link in the media folder is not a picture of this game.
        let elsewhere = tempfile::tempdir().unwrap();
        fs::write(elsewhere.path().join("x.png"), b"x").unwrap();
        fs::create_dir_all(media.join("apple2/marquees")).unwrap();
        std::os::unix::fs::symlink(
            elsewhere.path().join("x.png"),
            media.join("apple2/marquees/Other (USA).png"),
        )
        .unwrap();
        let xml = b"<gameList><game><path>./Adventure (USA).dsk</path></game><game><path>./Other (USA).dsk</path></game></gameList>";
        let index = parse_and_index_gamelist_with_roots(
            Path::new("/es/gamelists/apple2/gamelist.xml"),
            xml,
            "apple2",
            1,
            &media,
            Some(Path::new("/roms")),
        );
        let found = index
            .lookup_path("Apple II", Path::new("/roms/apple2/Adventure (USA).dsk"))
            .unwrap();
        let refs = &found.entry.media;
        assert_eq!(
            refs.marquee,
            Some(media.join("apple2/marquees/Adventure (USA).png"))
        );
        assert_eq!(
            refs.title_screen,
            Some(media.join("apple2/titlescreens/Adventure (USA).png"))
        );
        assert_eq!(
            refs.back_cover,
            Some(media.join("apple2/backcovers/Adventure (USA).jpg"))
        );
        assert_eq!(
            refs.fanart,
            Some(media.join("apple2/fanart/Adventure (USA).jpg"))
        );
        let other = index
            .lookup_path("Apple II", Path::new("/roms/apple2/Other (USA).dsk"))
            .unwrap();
        assert_eq!(other.entry.media.marquee, None);
    }

    #[test]
    fn gamelist_tags_win_over_the_naming_convention() {
        let directory = tempfile::tempdir().unwrap();
        let media = directory.path().join("downloaded_media");
        fs::create_dir_all(media.join("snes/covers")).unwrap();
        fs::create_dir_all(media.join("snes/miximages")).unwrap();
        fs::write(media.join("snes/covers/Game.png"), b"convention").unwrap();
        fs::write(media.join("snes/miximages/Game.png"), b"tagged").unwrap();
        let xml = b"<gameList><game><path>./Game.sfc</path><image>./images/Game-image.png</image></game></gameList>";
        let index = parse_and_index_gamelist_with_roots(
            Path::new("/es/gamelists/snes/gamelist.xml"),
            xml,
            "snes",
            1,
            &media,
            Some(Path::new("/roms")),
        );
        let found = index
            .lookup_path("SNES", Path::new("/roms/snes/Game.sfc"))
            .unwrap();
        assert_eq!(
            found.entry.media.cover,
            Some(media.join("snes/miximages/Game.png"))
        );
        assert!(!found.entry.provenance.contains("naming convention"));
    }
}
