//! "Add compatible catalogues automatically": the AUTODAT worker may register
//! a catalogue list on the person's behalf, but only when all of this holds:
//!
//! * the provider's terms allow an automatic download: the libretro-database
//!   lists of the TOSEC, No-Intro and Redump folders (CC-BY-SA, fixed host:
//!   the libretro mirror only, with the owner's approval of 2026-12-28).
//!   redump.org itself is never fetched by EmuWiz. The Redump lists have
//!   their own switch ([`AutoState::redump_enabled`]) and a bounded pace
//!   ([`REDUMP_PER_RUN`], [`REDUMP_PAUSE_MILLIS`]);
//! * the list is for a system the person owns, and the file formats it lists
//!   overlap the formats the person's files of that system actually are (a
//!   list of `.dim` disks is never added for a library of `.hdm` disks);
//! * the person has not turned the setting off, has not undone the list
//!   before, and it is not registered already.
//!
//! Every addition is journalled with what it is, where it came from, its
//! formats and entry count, and can be undone: the undo unregisters the list
//! and never deletes a verification result or a downloaded file. A list that
//! turned out not to overlap is remembered (with the formats it was judged
//! against) so it is not downloaded again until the owned formats change.

use crate::dat::catalogue_recognition::{CatalogueRecognition, recognise_catalogue};
use crate::dat::custom_sources::{CustomDatLifecycle, CustomDatSourceRegistry};
use crate::dat::libretro_source::{self as libretro, LibretroFolder, LibretroSystem};
use crate::dat::sources::{
    DatSourceConfigEntry, DatSourceEntry, DatSourceKind, DatSourceRegistry, DatSourcesConfig,
    DatSourcesSaveError, ListChange, TakenOut, load_dat_sources_config_with_revision,
    save_dat_sources_config_if_unchanged,
};
use crate::dat::tosec_release_pack::suggest::catalogue_coverage;
use crate::identity_source::managed_snapshot::ManagedSourceTransport;
use crate::identity_source::net_policy::HostResolver;
use crate::zip_open::{NameReader, ZipNames};
use crate::{ArchiveFsError, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const STATE_FILE: &str = "auto_catalogues.json";

/// Zips opened (directory only) per system to learn which formats they hold.
const ZIP_SAMPLE: usize = 12;

pub fn default_state_path() -> Result<PathBuf> {
    Ok(crate::app_dirs::config_dir()?.join(STATE_FILE))
}

fn on() -> bool {
    true
}

/// At most this many Redump lists are downloaded in one run (one start of the
/// program); the next start takes the next ones.
pub const REDUMP_PER_RUN: usize = 3;

/// The pause between two Redump downloads of one run: one list at a time,
/// never a burst against the mirror. Ordinary tests run without it.
const REDUMP_PAUSE_MILLIS: u64 = 5_000;

static PAUSE_MILLIS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(if cfg!(test) { 0 } else { REDUMP_PAUSE_MILLIS });

fn redump_pause() -> std::time::Duration {
    std::time::Duration::from_millis(PAUSE_MILLIS.load(std::sync::atomic::Ordering::Relaxed))
}

/// Disc images and disc containers. A Redump list names the tracks of a disc
/// (bin/cue, iso); a CHD, a CSO, a GDI set and the rest hold the same tracks,
/// so for a Redump list a library of any of these overlaps the whole family.
const DISC_FORMATS: &[&str] = &[
    "bin", "cue", "iso", "img", "ccd", "sub", "mds", "mdf", "nrg", "gdi", "cdi", "chd", "cso",
    "ciso", "pbp", "rvz", "wia", "wbfs", "gcm", "gcz", "nkit", "ecm",
];

/// The formats the person's files count as for a Redump list: when they hold
/// any disc format, all of them.
fn disc_view(owned: &BTreeSet<String>) -> BTreeSet<String> {
    if owned.iter().any(|f| DISC_FORMATS.contains(&f.as_str())) {
        owned
            .iter()
            .cloned()
            .chain(DISC_FORMATS.iter().map(|f| f.to_string()))
            .collect()
    } else {
        owned.clone()
    }
}

/// One list registered automatically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoAdded {
    /// The list's address below the fixed host, e.g. `.../tosec/Sharp - X68000.dat`.
    pub list_key: String,
    pub label: String,
    pub provider: String,
    pub source_id: String,
    /// The downloaded catalogue file that was added to the catalogue list.
    pub dat_path: PathBuf,
    pub formats: Vec<String>,
    pub entries: usize,
    pub added_unix: u64,
    /// Set by an Undo; an undone list is never added again by itself.
    #[serde(default)]
    pub undone: bool,
    /// Whether it was seen in the saved catalogue list. `Some(false)` is a
    /// download that never got there; `None` was written by a build that did
    /// not record it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listed: Option<bool>,
}

/// A list judged not to fit the person's files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Declined {
    pub list_key: String,
    /// The formats the person's files had when it was judged.
    pub owned_formats: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoState {
    /// The visible opt-out. On by default.
    #[serde(default = "on")]
    pub enabled: bool,
    /// The switch for the Redump lists (libretro mirror) alone. On by default;
    /// off keeps them out of the automatic run (a button press still works).
    #[serde(default = "on")]
    pub redump_enabled: bool,
    #[serde(default)]
    pub added: Vec<AutoAdded>,
    #[serde(default)]
    pub declined: Vec<Declined>,
    /// Catalogue-pack ZIPs in Downloads already acted on (size + modified
    /// time key), so the same download is never imported twice by itself.
    #[serde(default)]
    pub packs_seen: Vec<String>,
    /// Those of them whose import this or a later version saw through, or
    /// showed as not imported yet: never brought up again.
    #[serde(default)]
    pub packs_settled: Vec<String>,
    /// Pack catalogues registered but left off because the library holds no
    /// game of their system yet. They switch on by themselves once it does.
    #[serde(default)]
    pub inactive_pack_ids: Vec<String>,
}

impl Default for AutoState {
    fn default() -> Self {
        Self {
            enabled: true,
            redump_enabled: true,
            added: Vec::new(),
            declined: Vec::new(),
            packs_seen: Vec::new(),
            packs_settled: Vec::new(),
            inactive_pack_ids: Vec::new(),
        }
    }
}

impl AutoState {
    /// A missing file is the default state; an unreadable one is an error, so
    /// it is never overwritten by a run that could not read it.
    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| {
                ArchiveFsError::Config(format!("could not read {}: {e}", path.display()))
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ArchiveFsError::io(path.to_path_buf(), e)),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| ArchiveFsError::Config(format!("could not write the state: {e}")))?;
        crate::atomic_write_text(path, &text)
    }

    /// Changes the saved state under an exclusive lock: reads the file as it is
    /// now, lets `change` edit it and writes it back, so two writers (the
    /// settings card, the catalogue workers, an AUTODAT run) never overwrite
    /// each other's fields. Waits a short, bounded time for the lock.
    pub fn update<R>(path: &Path, change: impl FnOnce(&mut Self) -> R) -> Result<R> {
        let mut lock_name = path.as_os_str().to_os_string();
        lock_name.push(".lock");
        let lock_path = std::path::PathBuf::from(lock_name);
        if let Some(parent) = lock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| ArchiveFsError::io(parent.to_path_buf(), e))?;
        }
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| ArchiveFsError::io(lock_path.clone(), e))?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(ArchiveFsError::Config(
                        "the automatic catalogue settings are busy; try again".into(),
                    ));
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(ArchiveFsError::io(lock_path.clone(), e));
                }
            }
        }
        let mut state = Self::load(path)?;
        let result = change(&mut state);
        state.save(path)?;
        Ok(result)
    }

    /// The journal's undo: the list is unregistered by the caller; here it is
    /// only recorded, so it is never added again by itself.
    pub fn mark_undone(&mut self, list_key: &str) -> bool {
        let mut found = false;
        for added in self.added.iter_mut().filter(|a| a.list_key == list_key) {
            found |= !added.undone;
            added.undone = true;
        }
        found
    }
}

fn list_key(system: &LibretroSystem) -> String {
    format!("{}{}", system.folder.path_prefix(), system.file)
}

/// The platform a list is the game catalogue of, when its provider's terms
/// allow an automatic download (the libretro mirror's three folders).
fn auto_platform(system: &LibretroSystem) -> Option<&'static str> {
    match recognise_catalogue(Some(system.label()), None) {
        CatalogueRecognition::Games { platform } => Some(platform),
        _ => None,
    }
}

/// The lists of the owned systems that may be considered at all (nothing is
/// fetched to decide this).
pub fn eligible_lists(owned_platforms: &BTreeSet<String>) -> Vec<(LibretroSystem, &'static str)> {
    libretro::systems()
        .iter()
        .filter_map(|system| auto_platform(system).map(|platform| (*system, platform)))
        .filter(|(_, platform)| owned_platforms.contains(*platform))
        .collect()
}

/// The time all the ZIPs sampled for one question together may take.
pub const FORMATS_TIME: std::time::Duration = std::time::Duration::from_secs(30);

/// The file formats of the person's present files of `platform`: their own
/// extensions, and for a zip the formats of its members (a bounded sample of
/// zips, directory only; no member is read). `zips` limits what that may cost.
/// Empty when it is not known: no zip of the sample answered, so what the
/// loose files are says too little.
pub fn owned_formats(db: &crate::Database, platform: &str, zips: &NameReader) -> BTreeSet<String> {
    let files = db.library_files_of_platform(platform).unwrap_or_default();
    formats_of(&files, |path| zips.names(path))
}

fn formats_of(
    files: &[(String, PathBuf)],
    mut names_in: impl FnMut(&Path) -> ZipNames,
) -> BTreeSet<String> {
    let extension = |name: &str| {
        Path::new(name)
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
    };
    let mut formats = BTreeSet::new();
    let mut zips = Vec::new();
    for (name, path) in files {
        match extension(name) {
            Some(ext) if ext == "zip" => zips.push(path),
            Some(ext) => {
                formats.insert(ext);
            }
            None => {}
        }
    }
    let step = zips.len().div_ceil(ZIP_SAMPLE).max(1);
    let (mut answered, mut unanswered) = (false, false);
    for path in zips.into_iter().step_by(step).take(ZIP_SAMPLE) {
        match names_in(path) {
            ZipNames::Listed(names) => {
                answered = true;
                formats.extend(names.iter().filter_map(|name| extension(name)));
            }
            ZipNames::NoDirectory => {}
            ZipNames::NotAnswered => unanswered = true,
        }
    }
    if unanswered && !answered {
        return BTreeSet::new();
    }
    formats
}

/// What one run did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RunReport {
    pub added: Vec<AutoAdded>,
    /// (label, why) for lists looked at and left out.
    pub declined: Vec<(String, String)>,
    pub problems: Vec<String>,
    /// Asked-for lists that were downloaded before, but whose file is gone.
    pub gone: Vec<String>,
    /// Earlier additions that are not in the catalogue list (see [`unlisted`]).
    pub unlisted: Unlisted,
    /// Lists the person added from the libretro card that never reached the
    /// catalogue list (see [`adopt_activated`]); the person asked for them,
    /// so the automatic setting does not decide.
    pub adopted: Vec<AutoAdded>,
}

/// Lists recorded as added whose file is there, but not in the catalogue list.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Unlisted {
    /// Known never to have reached the list: to be put there now.
    pub lost: Vec<AutoAdded>,
    /// Recorded before that was kept: lost, or taken out by the person. Only
    /// the person can say.
    pub unsure: Vec<AutoAdded>,
}

/// Compares the journal with the saved catalogue list at `list_path`, and
/// notes the lists that are there, or were taken out by the person, as having
/// reached it. A list that did is never returned again.
pub fn unlisted(state_path: &Path, list_path: &Path) -> Result<Unlisted> {
    let state = AutoState::load(state_path)?;
    let mut found = Unlisted::default();
    let open = |added: &&AutoAdded| !added.undone && added.listed != Some(true);
    if !state.added.iter().any(|added| open(&added)) {
        return Ok(found);
    }
    let config = crate::dat::sources::load_dat_sources_config_from(list_path)?;
    let mut reached = Vec::new();
    for added in state.added.iter().filter(open) {
        if list_knows(&config, &added.dat_path) {
            reached.push(added.list_key.clone());
        } else if !added.dat_path.is_file() {
            continue;
        } else if added.listed == Some(false) {
            found.lost.push(added.clone());
        } else {
            found.unsure.push(added.clone());
        }
    }
    mark_listed(state_path, &reached)?;
    Ok(found)
}

/// `%XX` escapes of a URL path undone; `None` when the result is not text.
fn unescape(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = path.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Lists the person added from the libretro card (downloaded and activated,
/// registered in the custom registry) that never reached the catalogue list:
/// the card hands them over only while the DATs page is open, so one that
/// finished while it was closed was lost, and a downloaded list that is not in
/// the catalogue list is never used by any check. Each such list is journalled
/// as an addition that did not reach the list (`listed: Some(false)`), so the
/// ordinary entry route ([`enter_in_list`]) puts it there, and Undo works as for
/// any other. Nothing is downloaded, and a list the person took out, undid, or
/// that is in the list already is left alone.
pub fn adopt_activated(
    state_path: &Path,
    registry_path: &Path,
    custom_root: &Path,
    list_path: &Path,
    now_unix: u64,
) -> Result<Vec<AutoAdded>> {
    let registry = CustomDatSourceRegistry::load(registry_path)?;
    if registry.sources().is_empty() {
        return Ok(Vec::new());
    }
    let config = crate::dat::sources::load_dat_sources_config_from(list_path)?;
    let known: BTreeSet<String> = AutoState::load(state_path)?
        .added
        .into_iter()
        .map(|added| added.list_key)
        .collect();
    let mut found = Vec::new();
    for source in registry.sources() {
        let crate::identity_source::managed_snapshot::ManagedSourceReference::RemoteUrl(url) =
            &source.reference
        else {
            continue;
        };
        if libretro::provenance(source).is_none() {
            continue;
        }
        let Some((folder, file)) = url::Url::parse(url).ok().and_then(|url| {
            let path = unescape(url.path())?;
            let (folder, file) = LibretroFolder::of_path(&path)?;
            Some((folder, file.to_string()))
        }) else {
            continue;
        };
        let key = format!("{}{}", folder.path_prefix(), file);
        if known.contains(&key) {
            continue;
        }
        let Ok(Some(dat_path)) = CustomDatLifecycle::new(source, custom_root)
            .and_then(|lifecycle| lifecycle.active_dat_path())
        else {
            continue;
        };
        if list_knows(&config, &dat_path) {
            continue;
        }
        found.push(AutoAdded {
            list_key: key,
            label: file.strip_suffix(".dat").unwrap_or(&file).to_string(),
            provider: folder.provider().to_string(),
            source_id: source.id.clone(),
            dat_path,
            formats: Vec::new(),
            entries: 0,
            added_unix: now_unix,
            undone: false,
            listed: Some(false),
        });
    }
    if found.is_empty() {
        return Ok(found);
    }
    AutoState::update(state_path, |fresh| {
        found.retain(|added| fresh.added.iter().all(|a| a.list_key != added.list_key));
        fresh.added.extend(found.iter().cloned());
    })?;
    Ok(found)
}

/// Whether the catalogue at `path`, or another revision of the same list
/// (they lie in one folder), is in the catalogue list or was taken out of it.
fn list_knows(config: &DatSourcesConfig, path: &Path) -> bool {
    let mut removed = config.removed_sources.iter().flatten();
    list_holds(config, path)
        || removed.any(|removed| same_list(Path::new(&removed.entry.path), path))
}

fn list_holds(config: &DatSourcesConfig, path: &Path) -> bool {
    let mut sources = config.sources.iter().flatten();
    sources.any(|entry| same_list(Path::new(&entry.path), path))
}

fn same_list(one: &Path, other: &Path) -> bool {
    one == other || one.parent() == other.parent()
}

/// Who wants a list in the catalogue list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wish {
    /// EmuWiz by itself, while the setting is on.
    Nobody,
    /// The person, asked about a list that is not there.
    Answered,
    /// The person, who pressed a button to get it. That also brings back one
    /// they took out before.
    Button,
}

/// What became of a list that was to join the catalogue list.
#[derive(Debug, Clone, PartialEq)]
pub enum Entered {
    /// In the list; an open page is to be told.
    Added(ListChange),
    /// The person's own doing meanwhile, or another window's: nothing to add.
    Settled(&'static str),
    /// It will not work the next time either.
    Refused(String),
    /// Nothing changed; it can be tried again.
    Failed(String),
}

/// Puts a downloaded list in the saved catalogue list at `list_path`, unless
/// the journal or the list says by now that it is there, was undone or was
/// taken out. Both are read here, not when the run began, and the journal
/// stays locked until the outcome is recorded: an Undo or another window comes
/// before or after, never between.
///
/// Waits for locks and reads the file: for a worker, not the window's thread.
pub fn enter_in_list(
    state_path: &Path,
    list_path: &Path,
    added: &AutoAdded,
    wish: Wish,
) -> Entered {
    // The store names a file after its contents.
    if let Ok(false) = added.dat_path.try_exists() {
        return Entered::Refused("the downloaded file is gone".into());
    }
    match crate::identity_source::managed_snapshot::sha256_file(&added.dat_path) {
        Ok(hash)
            if added
                .dat_path
                .file_name()
                .is_some_and(|n| n == hash.as_str()) => {}
        Ok(_) => {
            return Entered::Refused("the downloaded file is not as EmuWiz saved it".into());
        }
        Err(error) => return Entered::Failed(error.to_string()),
    }
    let mut way_back = None;
    let outcome = AutoState::update(state_path, |fresh| {
        let enabled = fresh.enabled;
        let Some(record) = fresh
            .added
            .iter_mut()
            .find(|record| record.list_key == added.list_key)
        else {
            return Entered::Refused("its download was not recorded".into());
        };
        if record.undone {
            return Entered::Settled("you left it out");
        }
        if record.listed == Some(true) && wish != Wish::Button {
            return Entered::Settled("it reached your list before");
        }
        if wish == Wish::Nobody && !enabled {
            return Entered::Refused("adding catalogues automatically was switched off".into());
        }
        match add_to_list(list_path, added, wish) {
            Ok(before) => {
                record.listed = Some(true);
                let entered = match &before {
                    Some((_, change)) => Entered::Added(change.clone()),
                    None => Entered::Settled("it is in your list, or you took it out"),
                };
                way_back = before;
                entered
            }
            Err(error) => Entered::Failed(error),
        }
    });
    outcome.unwrap_or_else(|error| {
        // In the list without a record, it would return after the person
        // takes it out.
        if let Some((before, change)) = way_back {
            let _ = save_dat_sources_config_if_unchanged(list_path, &change.after, &before);
        }
        Entered::Failed(error.to_string())
    })
}

/// Adds the list to the saved catalogue list and returns that list as it was,
/// with the change made; `None` when the list knows it already. A save by
/// someone else in between is read again, never overwritten.
fn add_to_list(
    list_path: &Path,
    added: &AutoAdded,
    wish: Wish,
) -> std::result::Result<Option<(DatSourcesConfig, ListChange)>, String> {
    let mut tries = 5;
    loop {
        let (before, revision) =
            load_dat_sources_config_with_revision(list_path).map_err(|e| e.to_string())?;
        let known = if wish == Wish::Button {
            list_holds
        } else {
            list_knows
        };
        if known(&before, &added.dat_path) {
            return Ok(None);
        }
        let (mut registry, _) = DatSourceRegistry::from_config(&before);
        // The copy the person added themselves stays, unless it is older.
        if super::catalogue_import::has_it_as_new(&registry, &added.dat_path) {
            return Ok(None);
        }
        let entry = DatSourceEntry {
            origin: Some(format!("{}, from libretro-database", added.provider)),
            ..DatSourceEntry::new(
                registry.suggest_id(&added.dat_path),
                added.label.clone(),
                added.dat_path.clone(),
                DatSourceKind::File,
            )
        };
        registry.add(entry.clone()).map_err(|e| e.to_string())?;
        // Added to the file's own entries, so one this build cannot read stays.
        let mut next = before.clone();
        next.sources
            .get_or_insert_default()
            .push(DatSourceConfigEntry::from_entry(&entry));
        match save_dat_sources_config_if_unchanged(list_path, &revision, &next) {
            Ok(after) => {
                let change = ListChange {
                    before: revision,
                    after,
                    added: vec![entry],
                    taken_out: None,
                    recognised: Vec::new(),
                };
                return Ok(Some((before, change)));
            }
            Err(DatSourcesSaveError::ChangedElsewhere) if tries > 1 => tries -= 1,
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// Takes the list off the saved catalogue list, with its way back, and returns
/// the change; `None` when it is not in it.
fn take_out_of_list(
    list_path: &Path,
    added: &AutoAdded,
) -> std::result::Result<Option<ListChange>, String> {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mut tries = 5;
    loop {
        let (mut next, before) =
            load_dat_sources_config_with_revision(list_path).map_err(|e| e.to_string())?;
        let (mut registry, _) = DatSourceRegistry::from_config(&next);
        let ids: Vec<String> = registry
            .entries()
            .iter()
            .filter(|entry| same_list(&entry.path, &added.dat_path))
            .map(|entry| entry.id.clone())
            .collect();
        if ids.is_empty() {
            return Ok(None);
        }
        let out = TakenOut {
            ids,
            batch: since.as_nanos().to_string(),
            unix_seconds: since.as_secs(),
            folder: added.dat_path.parent().unwrap_or(list_path).to_path_buf(),
        };
        registry.remove_recorded(&out.ids, &out.batch, out.unix_seconds, &out.folder);
        // Taken off the file's own entries, so one this build cannot read stays.
        if let Some(sources) = &mut next.sources {
            sources.retain(|entry| !same_list(Path::new(&entry.path), &added.dat_path));
        }
        next.removed_sources = registry.to_config().removed_sources;
        match save_dat_sources_config_if_unchanged(list_path, &before, &next) {
            Ok(after) => {
                return Ok(Some(ListChange {
                    before,
                    after,
                    added: Vec::new(),
                    taken_out: Some(out),
                    recognised: Vec::new(),
                }));
            }
            Err(DatSourcesSaveError::ChangedElsewhere) if tries > 1 => tries -= 1,
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// Records that these lists are in the saved catalogue list.
fn mark_listed(state_path: &Path, list_keys: &[String]) -> Result<()> {
    if list_keys.is_empty() {
        return Ok(());
    }
    AutoState::update(state_path, |fresh| {
        for added in &mut fresh.added {
            if list_keys.contains(&added.list_key) {
                added.listed = Some(true);
            }
        }
    })
}

/// Looks at each eligible list once: downloads it (bounded, fixed host), reads
/// which formats it lists, and registers and activates it only when they
/// overlap `owned_formats(platform)`. The caller puts each returned list in
/// the catalogue list ([`enter_in_list`]) and shows it in Activity. No verification result is touched.
#[allow(clippy::too_many_arguments)]
pub fn run(
    state_path: &Path,
    registry_path: &Path,
    root: &Path,
    owned_platforms: &BTreeSet<String>,
    owned_formats_of: &dyn Fn(&str) -> BTreeSet<String>,
    resolver: &impl HostResolver,
    transport: &dyn ManagedSourceTransport,
    now_unix: u64,
) -> RunReport {
    run_lists(
        state_path,
        registry_path,
        root,
        owned_platforms,
        owned_formats_of,
        resolver,
        transport,
        now_unix,
        false,
    )
}

/// [`run`] for one system, because the person pressed a button for it. The
/// automatic setting and an earlier Undo don't stand in the way of that; every
/// other rule (allowed provider, format overlap, journal) still holds. A list
/// added before is returned again, so the caller can put it back in use.
#[allow(clippy::too_many_arguments)]
pub fn run_asked_for(
    state_path: &Path,
    registry_path: &Path,
    root: &Path,
    platform: &str,
    owned_formats_of: &dyn Fn(&str) -> BTreeSet<String>,
    resolver: &impl HostResolver,
    transport: &dyn ManagedSourceTransport,
    now_unix: u64,
) -> RunReport {
    run_lists(
        state_path,
        registry_path,
        root,
        &BTreeSet::from([platform.to_string()]),
        owned_formats_of,
        resolver,
        transport,
        now_unix,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_lists(
    state_path: &Path,
    registry_path: &Path,
    root: &Path,
    owned_platforms: &BTreeSet<String>,
    owned_formats_of: &dyn Fn(&str) -> BTreeSet<String>,
    resolver: &impl HostResolver,
    transport: &dyn ManagedSourceTransport,
    now_unix: u64,
    asked: bool,
) -> RunReport {
    let mut report = RunReport::default();
    let mut state = match AutoState::load(state_path) {
        Ok(state) => state,
        Err(error) => {
            report.problems.push(error.to_string());
            return report;
        }
    };
    if !state.enabled && !asked {
        return report;
    }
    let mut registry = match CustomDatSourceRegistry::load(registry_path) {
        Ok(registry) => registry,
        Err(error) => {
            report.problems.push(error.to_string());
            return report;
        }
    };
    let mut formats_cache: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    let mut redump_tried = 0usize;
    for (system, platform) in eligible_lists(owned_platforms) {
        let is_redump = system.folder == LibretroFolder::Redump;
        let key = list_key(&system);
        if asked {
            state.added.retain(|a| a.list_key != key || !a.undone);
        }
        if let Some(before) = state.added.iter().find(|a| a.list_key == key) {
            if asked && before.dat_path.is_file() {
                report.added.push(before.clone());
            } else if asked {
                report.gone.push(system.label().to_string());
            }
            continue;
        }
        // Switched off meanwhile: nothing more is fetched.
        if !asked && !AutoState::load(state_path).is_ok_and(|now| now.enabled) {
            break;
        }
        if is_redump && !asked && !AutoState::load(state_path).is_ok_and(|now| now.redump_enabled) {
            continue;
        }
        let Ok(source) = libretro::source_for(&system) else {
            continue;
        };
        if registry.get(&source.id).is_some() {
            continue;
        }
        let owned = formats_cache
            .entry(platform)
            .or_insert_with(|| {
                let owned = owned_formats_of(platform);
                if super::dim_contents::is_x68000(Some(platform)) {
                    super::dim_contents::with_dim(owned)
                } else {
                    owned
                }
            })
            .clone();
        if owned.is_empty() {
            if asked {
                report.problems.push(format!(
                    "{}: which kinds of {platform} files you have could not be read just now",
                    system.label()
                ));
            }
            continue;
        }
        let fingerprint: Vec<String> = owned.iter().cloned().collect();
        let owned = if is_redump { disc_view(&owned) } else { owned };
        if !asked
            && state
                .declined
                .iter()
                .any(|d| d.list_key == key && d.owned_formats == fingerprint)
        {
            continue;
        }
        if is_redump && !asked {
            // One list at a time, a pause between lists, a few per start.
            if redump_tried >= REDUMP_PER_RUN {
                continue;
            }
            if redump_tried > 0 {
                std::thread::sleep(redump_pause());
            }
            redump_tried += 1;
        }
        let candidate = match libretro::download_with(&source, root, resolver, transport) {
            Ok(candidate) => candidate,
            Err(error) => {
                report
                    .problems
                    .push(format!("{}: not downloaded ({error})", system.label()));
                continue;
            }
        };
        let Some(coverage) = catalogue_coverage(&candidate.candidate.object_path) else {
            report
                .problems
                .push(format!("{}: could not be read", system.label()));
            continue;
        };
        let listed: BTreeSet<String> = coverage.files_by_format.keys().cloned().collect();
        if listed.is_disjoint(&owned) {
            report.declined.push((
                system.label().to_string(),
                format!(
                    "it lists {}, and your {platform} files are {}",
                    format_list(&listed),
                    format_list(&owned)
                ),
            ));
            state.declined.retain(|d| d.list_key != key);
            state.declined.push(Declined {
                list_key: key,
                owned_formats: fingerprint,
            });
            continue;
        }
        let before = registry.clone();
        let _ = registry.add(source.clone());
        if let Err(error) = registry.save_if_current(registry_path, &before) {
            report
                .problems
                .push(format!("{}: not registered ({error})", system.label()));
            registry = before;
            continue;
        }
        let activated = CustomDatLifecycle::new(&source, root).and_then(|lifecycle| {
            lifecycle.activate(&candidate)?;
            lifecycle.active_dat_path()
        });
        let Ok(Some(dat_path)) = activated else {
            report
                .problems
                .push(format!("{}: saved but not activated", system.label()));
            continue;
        };
        let added = AutoAdded {
            list_key: key,
            label: system.label().to_string(),
            provider: system.folder.provider().to_string(),
            source_id: source.id.clone(),
            dat_path,
            formats: listed.into_iter().collect(),
            entries: coverage.entries,
            added_unix: now_unix,
            undone: false,
            listed: Some(false),
        };
        // Recorded at once: a crash during the next download must not lose it.
        if let Err(error) = AutoState::update(state_path, |fresh| {
            if asked {
                // Asked for after an Undo: that Undo is over.
                fresh
                    .added
                    .retain(|a| a.list_key != added.list_key || !a.undone);
            }
            if !fresh.added.iter().any(|a| a.list_key == added.list_key) {
                fresh.added.push(added.clone());
            }
        }) {
            report
                .problems
                .push(format!("the journal was not saved: {error}"));
        }
        report.added.push(added);
    }
    if !report.declined.is_empty()
        && let Err(error) = AutoState::update(state_path, |fresh| {
            // Only the fields this run owns; the opt-out and the pack notes
            // another writer saved meanwhile stay as they are.
            fresh.declined = state.declined.clone();
        })
    {
        report
            .problems
            .push(format!("the journal was not saved: {error}"));
    }
    report
}

fn format_list(formats: &BTreeSet<String>) -> String {
    formats
        .iter()
        .map(|f| format!(".{f}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What an [`undo`] did. The change to the catalogue list counts also when the
/// answer could not be recorded after it.
pub struct Undone {
    pub result: Result<AutoAdded>,
    /// For an open page; `None` when the list was not in the catalogue list.
    pub change: Option<ListChange>,
}

/// Undoes one automatic addition: takes it off the saved catalogue list at
/// `list_path`, unregisters it and records that it is never to be added again
/// by itself. The downloaded file and every saved verification result stay.
/// `Ok` only when all of it is done; after an error it can be tried again.
///
/// The journal stays locked meanwhile, as in [`enter_in_list`]. Waits for
/// locks: for a worker, not the window's thread.
pub fn undo(state_path: &Path, registry_path: &Path, list_path: &Path, list_key: &str) -> Undone {
    let mut change = None;
    let result = AutoState::update(state_path, |fresh| {
        let added = fresh
            .added
            .iter()
            .find(|a| a.list_key == list_key && !a.undone)
            .cloned()
            .ok_or_else(|| {
                ArchiveFsError::Config("that list was not added automatically".into())
            })?;
        let mut registry = CustomDatSourceRegistry::load(registry_path)?;
        let before = registry.clone();
        if registry.remove(&added.source_id) {
            registry.save_if_current(registry_path, &before)?;
        }
        change = take_out_of_list(list_path, &added).map_err(ArchiveFsError::Config)?;
        fresh.mark_undone(list_key);
        Ok(added)
    })
    .and_then(|added| added);
    Undone { result, change }
}

#[cfg(test)]
mod netproof;
#[cfg(test)]
mod tests;
