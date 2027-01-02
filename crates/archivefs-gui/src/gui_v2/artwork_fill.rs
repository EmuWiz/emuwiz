//! Covers for verified games that have none, however long they have been
//! verified. Local pictures come first: this starts only once every picture
//! folder on hand has been looked through, and asks the allowed providers for
//! what is still missing. It works slowly in the background, gives way to a
//! person, remembers where it got to, and a cover shows as soon as it is there.

use super::App;
use super::get_artwork::{Catalogues, Refusals, back_off_seconds, evidence_with, finished};
use super::library::{Game, Library};
use super::media_sources::{Kind, MediaIndex, RommList, Source};
use archivefs_core::PersistedArchive;
use archivefs_core::metadata_aggregation::{
    AggregationInput, ArtworkCandidate, AssetKind, MetadataField, Provider,
};
use archivefs_core::metadata_engine::{
    EngineLock,
    assets::AssetCache,
    catch_up::CatchUpSettings,
    engine::{KnownFacts, ProviderStep, ScrapeReport, ScrapeRequest},
    evidence::GameKey,
    limiter::{Priority, RequestLimiter},
    now_unix,
    policy::{ProviderPolicy, load_policy},
    room_left,
    runner::{RunSettings, engine_root, with_engine},
    store::{GameRecord, MetadataStore, RecordState, add_candidates},
};
use eframe::egui;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Games asked about before the engine is built again.
const GROUP: usize = 20;
/// Games in a row nobody could answer for before it waits.
const NOBODY: usize = 5;
/// Free space below which no picture is fetched.
const KEEP_FREE: u64 = 20 * 1024 * 1024 * 1024;
/// A game somebody did not answer for is asked about again after this.
const PARTLY_AGAIN: u64 = 24 * 3600;
/// Raised when EmuWiz itself can find more with the same providers: every game
/// is then asked about once more.
const SEARCH_VERSION: u32 = 1;
/// Between two looks for games that have come to need a cover.
pub(super) const LOOK_AGAIN: u64 = 3600;
/// While it waits for a limit or a provider.
const LIMIT_LOOK: u64 = 900;
/// While it is switched off or paused.
const LOOK_AT_SWITCH: u64 = 60;
/// Covers found are shown in batches, this far apart.
const SHOW_EVERY: Duration = Duration::from_secs(60);

const PASSED: &str = "artwork-fill-passed.txt";
const WAITING: &str = "artwork-fill.json";
const ADDED: &str = "artwork-fill-added.jsonl";
const FROM_ROMM: &str = "artwork-fill-romm.txt";
/// There while the person lets the automatic work go on without RomM's list.
const WITHOUT_ROMM: &str = "artwork-fill-without-romm";
/// Between two looks for a running game.
const GAME_LOOK: Duration = Duration::from_secs(10);
/// A provider's pause up to this long is waited for with the game in hand:
/// it is mostly our own limit of requests a minute.
const SHORT_PAUSE: u64 = 120;
/// Times one game is waited for.
const WAITS: usize = 3;

static LINE: Mutex<String> = Mutex::new(String::new());

fn say(line: String) {
    *LINE.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = line;
}

/// What the search for missing covers is doing, for the panel.
pub(super) fn line() -> String {
    LINE.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// A game to ask about, by its file's content: a copy, a move or a new name does not
/// make it another game.
struct Wanted {
    archive: PersistedArchive,
    key: String,
}

/// The key of a game's file, or of its place while its content is not known.
pub(super) fn key_of(game: &Game) -> String {
    game.dat_exact_hashes
        .as_ref()
        .and_then(|hashes| hashes.sha1.as_deref())
        .and_then(GameKey::from_sha1)
        .unwrap_or_else(|| GameKey::from_path(&game.archive.absolute_path))
        .as_str()
        .to_string()
}

fn mark(path: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    hash_of(path.as_os_str().as_bytes())
}

/// The system decides what is asked for, so another one is another question.
fn mark_game(game: &Wanted) -> u64 {
    let platform = game.archive.platform.as_deref().unwrap_or_default();
    hash_of(format!("{}|{platform}", game.key).as_bytes())
}

/// The same in every version of EmuWiz (FNV-1a).
fn hash_of(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[derive(Default, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
struct Head {
    asked_with: Vec<Provider>,
    version: u32,
}

#[derive(Default, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
struct Put {
    failures: u32,
    not_before: u64,
}

/// Which games were asked about already and when, with which providers. A
/// game is not asked about again before the time the person set, unless they
/// allow other providers or the search itself changes.
struct Kept {
    log: std::fs::File,
    waiting: PathBuf,
    /// With the time it was asked.
    passed: HashMap<u64, u64>,
    /// Not answered for in full, with the day it was asked.
    again: HashMap<u64, u64>,
    put: Put,
}

impl Kept {
    fn open(root: &Path, asked_with: &[Provider]) -> Result<Self, String> {
        let file = root.join(PASSED);
        let waiting = root.join(WAITING);
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut lines = text.lines();
        let head: Option<Head> = lines.next().and_then(|l| serde_json::from_str(l).ok());
        let wanted = Head {
            asked_with: asked_with.to_vec(),
            version: SEARCH_VERSION,
        };
        let holds = head.is_some_and(|head| head == wanted);
        let (mut passed, mut again) = (HashMap::new(), HashMap::new());
        let mut put = Put::default();
        if holds {
            for line in lines {
                let (partly, line) = match line.strip_prefix('~') {
                    Some(line) => (true, line),
                    None => (false, line),
                };
                let Some((hash, at)) = line.split_once(' ') else {
                    continue;
                };
                let (Ok(hash), Ok(at)) = (u64::from_str_radix(hash, 16), at.parse()) else {
                    continue;
                };
                if partly {
                    again.insert(hash, at);
                } else {
                    passed.insert(hash, at);
                }
            }
            put = std::fs::read(&waiting)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
        } else {
            let head = serde_json::to_string(&wanted).map_err(|error| error.to_string())?;
            std::fs::create_dir_all(root)
                .and_then(|()| std::fs::write(&file, format!("{head}\n")))
                .and_then(|()| std::fs::write(&waiting, "{\"failures\":0,\"not_before\":0}"))
                .map_err(|error| error.to_string())?;
        }
        let log = std::fs::OpenOptions::new()
            .append(true)
            .open(&file)
            .map_err(|error| error.to_string())?;
        Ok(Self {
            log,
            waiting,
            passed,
            again,
            put,
        })
    }

    /// `interval` seconds after a game was asked about without a cover it is
    /// due again. The days after that are shared out among the games, so that
    /// they do not all come back at once.
    fn is_due(&self, game: &Wanted, now: u64, interval: u64) -> bool {
        let hash = mark_game(game);
        let interval = interval.max(86_400);
        let later = interval + hash % (interval / 3);
        self.passed
            .get(&hash)
            .is_none_or(|at| now >= at.saturating_add(later))
            && self
                .again
                .get(&hash)
                .is_none_or(|at| now >= at.saturating_add(PARTLY_AGAIN))
    }

    /// Games never asked about come before those somebody did not answer for.
    fn in_order(&self, mut games: Vec<Wanted>) -> Vec<Wanted> {
        games.sort_by_key(|game| self.again.contains_key(&mark_game(game)));
        games
    }

    fn note(&mut self, game: &Wanted, done: bool, now: u64) -> Result<(), String> {
        let hash = mark_game(game);
        let new = if done {
            self.passed.insert(hash, now) != Some(now)
        } else {
            self.again.insert(hash, now) != Some(now)
        };
        if new {
            let sign = if done { "" } else { "~" };
            writeln!(self.log, "{sign}{hash:016x} {now}").map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn save(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec(&self.put).map_err(|error| error.to_string())?;
        let next = self.waiting.with_extension("json.new");
        std::fs::write(&next, bytes)
            .and_then(|()| std::fs::rename(&next, &self.waiting))
            .map_err(|error| error.to_string())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Answer {
    /// Every provider that could be asked was asked.
    Finished,
    /// Some answered; the game is asked about again another time.
    Partly,
    /// Nobody could be reached.
    Nobody,
    /// A provider refused, or asked for fewer requests: all stops.
    Refused,
    /// Not verified now: nothing was asked, and nothing is remembered.
    Skipped,
}

fn answer_of(report: &ScrapeReport) -> Answer {
    if finished(report) {
        return Answer::Finished;
    }
    // Libretro's and RomM's lookups make no request, so only a picture that
    // came says that somebody could be reached.
    let answered = report.steps.iter().any(|(provider, step)| {
        !matches!(provider, Provider::LibretroThumbnails | Provider::Romm)
            && matches!(
                step,
                ProviderStep::Used {
                    new_lookup: true,
                    ..
                } | ProviderStep::Suggested { .. }
                    | ProviderStep::NotFound
            )
    });
    if answered || report.downloaded > 0 {
        Answer::Partly
    } else {
        Answer::Nobody
    }
}

#[derive(PartialEq, Debug)]
enum Ended {
    Done,
    /// Switched off or paused by the person.
    Stopped,
    /// Waits until this time (Unix seconds).
    NotBefore(u64),
}

/// How a group went: games worked through, or stopped by the person.
enum Went {
    On(usize),
    Stopped,
    /// Nothing more until this time (the daily limit).
    Until(u64),
}

type Tell<'a> = dyn FnMut(&Wanted, Answer) -> bool + 'a;
type Ask<'a> = dyn FnMut(&[Wanted], &mut Tell<'_>) -> Result<Went, String> + 'a;

/// Works through `games`. `ask` is given the games still to do, a group at a
/// time, tells each answer, and ends the group when told `false`.
fn pass(
    kept: &mut Kept,
    games: Vec<Wanted>,
    now: &dyn Fn() -> u64,
    ask: &mut Ask<'_>,
) -> Result<Ended, String> {
    let games = kept.in_order(games);
    let (mut at, mut nobody) = (0, 0);
    while at < games.len() {
        let group = &games[at..games.len().min(at + GROUP)];
        let mut give_up = false;
        let mut failed = None;
        let went = ask(group, &mut |game, answer| {
            if answer == Answer::Skipped {
                return true;
            }
            nobody = if answer == Answer::Nobody {
                nobody + 1
            } else {
                0
            };
            if let Err(error) = kept.note(game, answer == Answer::Finished, now()) {
                failed = Some(error);
            }
            give_up = answer == Answer::Refused || nobody >= NOBODY;
            !give_up && failed.is_none()
        })?;
        if let Some(error) = failed {
            return Err(error);
        }
        if give_up {
            kept.put.failures = kept.put.failures.saturating_add(1);
            kept.put.not_before = now() + back_off_seconds(kept.put.failures);
            kept.save()?;
            return Ok(Ended::NotBefore(kept.put.not_before));
        }
        match went {
            Went::On(count) => at += count,
            Went::Stopped => return Ok(Ended::Stopped),
            Went::Until(at) => return Ok(Ended::NotBefore(at)),
        }
    }
    if kept.put != Put::default() {
        kept.put = Put::default();
        kept.save()?;
    }
    Ok(Ended::Done)
}

/// What holds for every automatic look at a game's artwork, for the search for
/// missing covers and for the catch-up alike. Which providers may be asked,
/// and how often, is decided where the engine is started.
pub(super) struct Rules {
    pub settings: CatchUpSettings,
    romm: Romm,
    /// Games whose own picture folders could not be looked through.
    away: HashSet<i64>,
    /// A picture folder the person set up is not available.
    folder_away: bool,
    removed: HashSet<String>,
}

impl Rules {
    pub(super) fn now(root: &Path, library: &Library, index: &MediaIndex) -> Result<Self, String> {
        // Both automatic ways can start at the same moment.
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let settings = CatchUpSettings::load(root);
        let without = root.join(WITHOUT_ROMM);
        if index.romm_list == RommList::Read && without.exists() {
            // It is back: the next time it cannot be read is a new question.
            std::fs::remove_file(&without).map_err(|error| error.to_string())?;
        }
        let romm = Romm::now(root, index.romm_list, without.exists(), || {
            covered_by_romm(library, index)
        })?;
        Ok(Self {
            settings,
            romm,
            away: index
                .late
                .get()
                .map(|late| late.not_looked.clone())
                .unwrap_or_default(),
            folder_away: index.folder_away,
            removed: removed_keys(&read_added(root)),
        })
    }

    /// Every picture on hand for this game has been looked through, so that a
    /// provider is not asked for what is here already.
    pub(super) fn looked_here(&self, game: &PersistedArchive) -> bool {
        !self.folder_away && !self.away.contains(&game.id) && !self.romm.holds(&game.absolute_path)
    }

    /// The person removed an automatic cover of this game or of a copy.
    pub(super) fn cover_removed(&self, window: &str, engine: &str) -> bool {
        self.removed.contains(window) || self.removed.contains(engine)
    }
}

/// Verified games with no cover from any source that are due.
fn wanted(
    library: &Library,
    index: &MediaIndex,
    kept: &Kept,
    rules: &Rules,
    interval: u64,
) -> Vec<Wanted> {
    library
        .games
        .iter()
        .filter(|game| {
            game.dat_exact_hashes.is_some()
                && index.source(game.archive.id, Kind::Cover).is_none()
                && rules.looked_here(&game.archive)
        })
        .map(|game| Wanted {
            archive: game.archive.clone(),
            key: key_of(game),
        })
        .filter(|game| {
            !rules.removed.contains(&game.key) && kept.is_due(game, now_unix(), interval)
        })
        .collect()
}

/// The games that may have a cover in RomM's saved list while it cannot be
/// read.
#[derive(Debug, PartialEq)]
enum Romm {
    HoldsNone,
    /// The games that had their cover from it when it was last read.
    Holds(HashSet<u64>),
}

impl Romm {
    /// `covered` is asked only while the list can be read, and remembered for
    /// the day it cannot.
    fn now(
        root: &Path,
        list: RommList,
        go_on_without: bool,
        covered: impl FnOnce() -> Vec<u64>,
    ) -> Result<Self, String> {
        let file = root.join(FROM_ROMM);
        let known = std::fs::read_to_string(&file).ok();
        if list == RommList::Read {
            let mut covered = covered();
            covered.sort_unstable();
            let text: String = covered
                .iter()
                .map(|hash| format!("{hash:016x}\n"))
                .collect();
            if known.as_deref() != Some(text.as_str()) {
                let next = file.with_extension("txt.new");
                std::fs::create_dir_all(root)
                    .and_then(|()| std::fs::write(&next, text))
                    .and_then(|()| std::fs::rename(&next, &file))
                    .map_err(|error| error.to_string())?;
            }
            return Ok(Self::HoldsNone);
        }
        if go_on_without {
            return Ok(Self::HoldsNone);
        }
        Ok(match known {
            Some(known) => Self::Holds(
                known
                    .lines()
                    .filter_map(|line| u64::from_str_radix(line, 16).ok())
                    .collect(),
            ),
            // Never read: no game is known to have a cover there, and the
            // others do not wait on a guess.
            None => Self::HoldsNone,
        })
    }

    fn holds(&self, game: &Path) -> bool {
        match self {
            Self::HoldsNone => false,
            Self::Holds(games) => games.contains(&mark(game)),
        }
    }
}

/// Games whose cover comes from RomM's saved list.
fn covered_by_romm(library: &Library, index: &MediaIndex) -> Vec<u64> {
    library
        .games
        .iter()
        .filter(|game| {
            matches!(
                index.source(game.archive.id, Kind::Cover),
                Some(Source::Remote { .. })
            )
        })
        .map(|game| mark(&game.archive.absolute_path))
        .collect()
}

/// Verified games without a cover: all of them, and those held for RomM.
fn without_cover(library: &Library, index: &MediaIndex, romm: &Romm) -> (usize, usize) {
    library
        .games
        .iter()
        .filter(|game| {
            game.dat_exact_hashes.is_some() && index.source(game.archive.id, Kind::Cover).is_none()
        })
        .fold((0, 0), |(all, held), game| {
            let waits = romm.holds(&game.archive.absolute_path);
            (all + 1, held + usize::from(waits))
        })
}

/// What was added for one game, so that it can be taken away again. Written
/// down as one line for each change.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Entry {
    game: PathBuf,
    key: String,
    /// The cover's file in the picture store; none when only the providers'
    /// answers were stored.
    cover: Option<PathBuf>,
    from: Option<Provider>,
    /// Providers whose answers were stored first by this search.
    answers: Vec<Provider>,
    /// The window's own keys ([`key_of`]) of the games this is for. A game in
    /// an archive is known there by the archive, and to the engine by itself.
    #[serde(default)]
    windows: BTreeSet<String>,
    at: u64,
    #[serde(default)]
    undone: bool,
}

/// By the engine's key: identical copies share one record and one cover.
type Added = BTreeMap<String, Entry>;

fn read_added(root: &Path) -> Added {
    std::fs::read_to_string(root.join(ADDED))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
        .fold(Added::new(), |mut added, mut entry| {
            // A cover that came at a later look adds to the first one.
            if !entry.undone
                && let Some(first) = added.get(&entry.key)
                && !first.undone
            {
                for provider in &first.answers {
                    if !entry.answers.contains(provider) {
                        entry.answers.push(*provider);
                    }
                }
                entry.windows.extend(first.windows.iter().cloned());
                entry.cover = entry.cover.or_else(|| first.cover.clone());
                entry.from = entry.from.or(first.from);
            }
            added.insert(entry.key.clone(), entry);
            added
        })
}

/// Every key of the games whose automatic cover the person removed.
fn removed_keys(added: &Added) -> HashSet<String> {
    added
        .values()
        .filter(|entry| entry.undone)
        .flat_map(|entry| entry.windows.iter().chain([&entry.key]).cloned())
        .collect()
}

fn write_added(root: &Path, entry: &Entry) -> Result<(), String> {
    let line = serde_json::to_string(entry).map_err(|error| error.to_string())?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join(ADDED))
        .and_then(|mut file| writeln!(file, "{line}"))
        .map_err(|error| error.to_string())
}

/// The covers stored for a game, the one in use first.
fn covers_of(
    record: &GameRecord,
    assets: &AssetCache,
    policy: &ProviderPolicy,
) -> impl Iterator<Item = ArtworkCandidate> + use<> {
    let mut held = AggregationInput::default();
    add_candidates(record, assets, policy, &mut held);
    held.artwork
        .into_iter()
        .filter(|picture| picture.kind == AssetKind::CoverFront)
}

/// What was stored for a game before automatic work came to it.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Before {
    /// The person chose its cover.
    chosen: bool,
    /// Providers that had answered already; not the automatic work's to take
    /// back.
    answers: Vec<Provider>,
    covers: Vec<PathBuf>,
}

impl Before {
    /// Under its place and under its content: a renamed game or a copy is
    /// known only by the second.
    pub(super) fn of(
        store: &MetadataStore,
        assets: &AssetCache,
        policy: &ProviderPolicy,
        key: &GameKey,
        place: &Path,
    ) -> Result<Self, String> {
        let mut before = Self::default();
        for record in store
            .find(None, place)?
            .into_iter()
            .chain([store.load(key)?])
        {
            before.chosen |= record.manual_assets.contains_key(&AssetKind::CoverFront);
            before.answers.extend(record.providers.keys());
            before
                .covers
                .extend(covers_of(&record, assets, policy).map(|cover| cover.path));
        }
        Ok(before)
    }
}

/// Writes down what an automatic look added to a game, with its source, so
/// that it can be taken away again. `window` is the window's key of the game.
pub(super) fn record_added(
    root: &Path,
    store: &MetadataStore,
    policy: &ProviderPolicy,
    before: &Before,
    key: &GameKey,
    place: &Path,
    window: &str,
) -> Result<(), String> {
    let record = store.load(key)?;
    let new = covers_of(&record, &AssetCache::new(root), policy).find(|cover| {
        cover.provenance.provider != Provider::Manual && !before.covers.contains(&cover.path)
    });
    let answers: Vec<Provider> = record
        .providers
        .keys()
        .filter(|provider| !before.answers.contains(provider))
        .copied()
        .collect();
    // A copy in another archive shares the cover.
    let shares = shown().shares(key.as_str(), window);
    if new.is_none() && answers.is_empty() && !shares {
        return Ok(());
    }
    write_added(
        root,
        &Entry {
            game: place.to_path_buf(),
            key: key.as_str().to_string(),
            cover: new.as_ref().map(|cover| cover.path.clone()),
            from: new.as_ref().map(|cover| cover.provenance.provider),
            answers,
            windows: BTreeSet::from([window.to_string()]),
            at: now_unix(),
            undone: false,
        },
    )?;
    let mut shown = shown();
    if let Some(cover) = &new {
        shown
            .covers
            .insert(key.as_str().to_string(), cover.provenance.provider);
    }
    if new.is_some() || shares {
        shown
            .windows
            .insert(window.to_string(), key.as_str().to_string());
    }
    Ok(())
}

/// Takes away what the search added, for one game or for all: the cover's
/// file in the picture store and the answers stored with it. What the person
/// confirmed or chose since stays. These games are not looked up again.
/// Returns the number of covers removed.
fn undo(root: &Path, only: Option<&str>) -> Result<usize, String> {
    let _wanted = EngineLock::wait_for_job(root, Duration::from_secs(60));
    let _job = EngineLock::try_job(root)?;
    let (store, assets) = (MetadataStore::new(root), AssetCache::new(root));
    let mut removed = 0;
    for entry in read_added(root).into_values() {
        if entry.undone || only.is_some_and(|only| only != entry.key) {
            continue;
        }
        let Some(key) = GameKey::parse(&entry.key) else {
            continue;
        };
        let record = store.load(&key)?;
        let kept_by_person = |provider: &Provider| {
            record
                .providers
                .get(provider)
                .is_some_and(|held| matches!(held.state, RecordState::Confirmed { .. }))
        };
        if let Some(cover) = &entry.cover
            && !record.manual_assets.values().any(|own| own.path == *cover)
            && !entry.from.as_ref().is_some_and(kept_by_person)
        {
            for stored in assets.entries(&key, AssetKind::CoverFront, &[], &[]) {
                if stored.path == *cover {
                    assets.remove(&stored)?;
                    removed += 1;
                }
            }
        }
        store.update(&key, |record| {
            for provider in &entry.answers {
                // The person has used the answer since: for its details, or
                // for another picture that is here.
                let used_since = record.providers.get(provider).is_some_and(|held| {
                    held.fields
                        .keys()
                        .any(|field| *field != MetadataField::Title)
                        || held.assets.iter().any(|picture| {
                            picture.kind != AssetKind::CoverFront
                                && assets.cached(&key, *provider, picture).is_some()
                        })
                });
                if used_since {
                    continue;
                }
                if record.providers.get(provider).is_some_and(|held| {
                    matches!(
                        held.state,
                        RecordState::Accepted | RecordState::Suggested { .. }
                    )
                }) {
                    record.providers.remove(provider);
                }
            }
            Ok(())
        })?;
        write_added(
            root,
            &Entry {
                undone: true,
                ..entry
            },
        )?;
    }
    Ok(removed)
}

/// The covers added and not removed, by game file, for the pages.
static SHOWN: Mutex<Shown> = Mutex::new(Shown {
    covers: BTreeMap::new(),
    windows: BTreeMap::new(),
});
/// Covers were removed: the index in use still names them.
static REMOVED: AtomicBool = AtomicBool::new(false);
static REMOVING: AtomicBool = AtomicBool::new(false);

fn shown() -> std::sync::MutexGuard<'static, Shown> {
    SHOWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn show_all(added: &Added) {
    *shown() = Shown::from(added);
}

/// The covers added, by the engine's key, and which game of the window has
/// which.
struct Shown {
    covers: BTreeMap<String, Provider>,
    windows: BTreeMap<String, String>,
}

impl Shown {
    fn from(added: &Added) -> Self {
        let here = || {
            added
                .values()
                .filter(|entry| !entry.undone && entry.cover.is_some())
        };
        Self {
            covers: here()
                .filter_map(|entry| Some((entry.key.clone(), entry.from?)))
                .collect(),
            windows: here()
                .flat_map(|entry| {
                    entry
                        .windows
                        .iter()
                        .map(|window| (window.clone(), entry.key.clone()))
                })
                .collect(),
        }
    }

    /// The engine's key and the source of a game's added cover.
    fn of(&self, window: &str) -> Option<(String, Provider)> {
        let key = self.windows.get(window).map_or(window, String::as_str);
        Some((key.to_string(), *self.covers.get(key)?))
    }

    /// An added cover is this game's too, and that is not noted yet.
    fn shares(&self, key: &str, window: &str) -> bool {
        self.covers.contains_key(key) && self.windows.get(window).is_none_or(|noted| noted != key)
    }
}

fn remove_in_background(only: Option<String>, wake: egui::Context) {
    if REMOVING.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        match engine_root().and_then(|root| {
            let removed = undo(&root, only.as_deref());
            // Also after a failure part of the way: what is gone is gone.
            show_all(&read_added(&root));
            removed
        }) {
            Ok(removed) => say(format!("{removed} automatic covers removed.")),
            Err(error) => say(format!("Not every cover could be removed: {error}")),
        }
        REMOVED.store(true, Ordering::Release);
        REMOVING.store(false, Ordering::Release);
        wake.request_repaint();
    });
}

/// On a game's page: where its automatic cover came from, and its Undo.
pub(super) fn show_added(ui: &mut egui::Ui, game: &Game) {
    let Some((key, from)) = shown().of(&key_of(game)) else {
        return;
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(format!(
            "This cover was added automatically, from {}.",
            from.label()
        ));
        let idle = !REMOVING.load(Ordering::Acquire);
        if ui
            .add_enabled(idle, egui::Button::new("Remove this cover"))
            .on_hover_text(
                "Also removed from identical copies of this game. It is not looked up again automatically.",
            )
            .clicked()
        {
            remove_in_background(Some(key), ui.ctx().clone());
        }
    });
}

/// How far the search is, for its card.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Numbers {
    /// Verified games without a cover.
    without: usize,
    /// Of those, waiting for RomM's saved list.
    held: usize,
    looked: usize,
    /// Requests sent for the games looked up.
    requests: u32,
    daily_total: Option<u32>,
}

/// The providers that may be asked, and those that were.
type Asked = (Vec<Provider>, Vec<Provider>);

static ASKED: Mutex<Asked> = Mutex::new((Vec::new(), Vec::new()));

fn asked() -> std::sync::MutexGuard<'static, Asked> {
    ASKED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A provider without its key, or that does not know the system, is not asked.
fn note_asked(report: &ScrapeReport) {
    let mut asked = asked();
    for (provider, step) in &report.steps {
        let was_asked = matches!(
            step,
            ProviderStep::Used {
                new_lookup: true,
                ..
            } | ProviderStep::Suggested { .. }
                | ProviderStep::NotFound
                | ProviderStep::RateLimited { .. }
                | ProviderStep::Unavailable { .. }
        );
        if was_asked && *provider != Provider::Romm && !asked.1.contains(provider) {
            asked.1.push(*provider);
        }
    }
}

fn asked_words(may: &[Provider], were: &[Provider]) -> Option<String> {
    let names = |providers: &[Provider]| {
        providers
            .iter()
            .map(|provider| provider.label())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !were.is_empty() {
        return Some(format!("Asking: {}.", names(were)));
    }
    (!may.is_empty()).then(|| format!("May ask: {}.", names(may)))
}

static NUMBERS: Mutex<Option<Numbers>> = Mutex::new(None);

fn numbers() -> std::sync::MutexGuard<'static, Option<Numbers>> {
    NUMBERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Numbers {
    fn words(&self) -> String {
        let thousands = super::browse_play::thousands;
        let games = if self.without == 1 {
            "verified game"
        } else {
            "verified games"
        };
        let mut said = format!(
            "Covers: {} {games} still without one",
            thousands(self.without)
        );
        match self.daily_total {
            // A few games say too little about how many requests one needs.
            Some(total) if self.looked >= 20 && self.requests > 0 => {
                let a_day = u64::from(total) * self.looked as u64 / u64::from(self.requests);
                said.push_str(&format!(
                    ", about {} a day",
                    thousands((a_day as usize).max(1))
                ));
            }
            Some(total) => said.push_str(&format!(
                ", at most {} requests a day",
                thousands(total as usize)
            )),
            None => {}
        }
        said.push('.');
        said
    }
}

#[derive(Default)]
struct Shared {
    running: AtomicBool,
    /// Unix seconds; nothing starts before it.
    next_at: AtomicU64,
    /// Work on the library is going on: that comes first.
    library_work: AtomicBool,
    found: Mutex<HashMap<i64, PathBuf>>,
}

impl Shared {
    fn found(&self) -> std::sync::MutexGuard<'_, HashMap<i64, PathBuf>> {
        self.found
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Default)]
pub(super) struct State {
    shared: Arc<Shared>,
    shown: Option<Instant>,
    settings: Option<(Instant, CatchUpSettings)>,
    /// "Remove all" was pressed once.
    ask_remove: bool,
    /// Newly verified games the catch-up has still to look at, by id.
    pub(super) newly_verified: HashSet<i64>,
    /// Gives back the games it could not look at now.
    pub(super) catching_up: Option<std::thread::JoinHandle<HashSet<i64>>>,
    /// Those games, and when they are looked at again (Unix seconds).
    pub(super) left_over: (HashSet<i64>, u64),
}

/// When the last of the short pauses is over.
fn short_pause(ends: impl Iterator<Item = u64>, now: u64) -> Option<u64> {
    ends.filter(|end| *end <= now + SHORT_PAUSE).max()
}

fn run(
    library: Arc<Library>,
    index: Arc<MediaIndex>,
    shared: &Shared,
    wake: &eframe::egui::Context,
) -> Result<Ended, String> {
    let root = engine_root()?;
    show_all(&read_added(&root));
    let rules = Rules::now(&root, &library, &index)?;
    let settings = &rules.settings;
    let (without, held) = without_cover(&library, &index, &rules.romm);
    // The pace measured before still holds.
    let before = numbers().unwrap_or_default();
    *numbers() = Some(Numbers {
        without,
        held,
        daily_total: settings.daily_total,
        ..before
    });
    if !settings.may_run() {
        return Ok(Ended::Stopped);
    }
    if rules.folder_away {
        return Err("one of your picture folders is not available".into());
    }
    let policy = load_policy(&root)?;
    let asked_with = settings.may_ask(&root, &policy);
    if asked_with.is_empty() {
        say("No provider may be asked for missing covers.".into());
        return Ok(Ended::Done);
    }
    asked().0.clone_from(&asked_with);
    let started = now_unix();
    let mut kept = Kept::open(&root, &asked_with)?;
    if kept.put.not_before > started {
        return Ok(Ended::NotBefore(kept.put.not_before));
    }
    let games = wanted(&library, &index, &kept, &rules, policy.not_found_seconds());
    drop(rules);
    // Not held on to for the hours this can take.
    drop((library, index));
    let total = games.len();
    if total == 0 {
        say(String::new());
        return Ok(Ended::Done);
    }
    let limiter = RequestLimiter::shared(&root);
    let refusals = Refusals::watch(&limiter, started);
    let assets = AssetCache::new(&root);
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: vec![AssetKind::CoverFront],
    };
    let never = AtomicBool::new(false);
    let mut catalogues = Catalogues::new();
    let mut since = Instant::now();
    let (mut looked, mut covers) = (0usize, 0usize);
    let mut used = limiter.used_today_in_all();
    let (mut waits, mut pause_ends) = (0usize, 0u64);
    let mut game_seen: Option<(Instant, bool)> = None;
    // A game, an emulator, gaming mode or work on the library comes first.
    let mut others_first = move || {
        if shared.library_work.load(Ordering::Acquire)
            || archivefs_core::emulator_maintenance::game_running()
        {
            return true;
        }
        match game_seen {
            Some((at, playing)) if at.elapsed() < GAME_LOOK => playing,
            _ => {
                let playing = archivefs_core::dat::gaming_guard::gaming_activity().is_some();
                game_seen = Some((Instant::now(), playing));
                playing
            }
        }
    };
    pass(&mut kept, games, &now_unix, &mut |group, tell| {
        let settings = CatchUpSettings::load(&root);
        if !settings.may_run() {
            return Ok(Went::Stopped);
        }
        if let Some(until) = settings.used_up_until(&limiter, now_unix()) {
            return Ok(Went::Until(until));
        }
        if others_first() {
            say("Waiting: a game or work on your library comes first.".into());
            std::thread::sleep(Duration::from_secs(5));
            return Ok(Went::On(0));
        }
        // Somebody else works with the engine, or is waiting to.
        if EngineLock::job_is_wanted() || EngineLock::try_job(&root).is_err() {
            std::thread::sleep(Duration::from_secs(2));
            return Ok(Went::On(0));
        }
        if room_left(&root)? < KEEP_FREE {
            return Err("there is too little free space for more pictures".into());
        }
        if now_unix() < pause_ends {
            std::thread::sleep(Duration::from_secs(1));
            return Ok(Went::On(0));
        }
        // The person changed who may be asked: started again with those.
        if settings.may_ask(&root, &load_policy(&root)?) != asked_with {
            return Ok(Went::Stopped);
        }
        // Read each time: one can be removed while this goes on.
        let removed = removed_keys(&read_added(&root));
        let (mut went, mut stopped) = (0, false);
        let mut unrecorded = None;
        let ran = with_engine(
            RunSettings {
                engine_root: &root,
                priority: Priority::Background,
                queue_artwork: false,
                screenscraper: None,
            },
            &mut |_| {},
            |scraper, store, policy| {
                for wanted in group {
                    let game = &wanted.archive;
                    archivefs_core::dat::auto_identify::pace_for_a_person(&mut since, &never);
                    if EngineLock::job_is_wanted() || others_first() {
                        break;
                    }
                    let settings = CatchUpSettings::load(&root);
                    if !settings.may_run() {
                        stopped = true;
                        break;
                    }
                    let used_now = limiter.used_today_in_all();
                    if let Some(numbers) = numbers().as_mut() {
                        // The day can have changed meanwhile.
                        numbers.requests += used_now.saturating_sub(used);
                        numbers.daily_total = settings.daily_total;
                    }
                    used = used_now;
                    if settings.used_up_until(&limiter, now_unix()).is_some() {
                        break;
                    }
                    let evidence = evidence_with(game, &mut catalogues);
                    let before = evidence
                        .as_ref()
                        .map_err(Clone::clone)
                        .and_then(|evidence| {
                            Before::of(store, &assets, policy, &evidence.key, &game.absolute_path)
                        });
                    let answer = match evidence {
                        // Not known what is there already: left alone.
                        _ if before.is_err() => Answer::Partly,
                        // The person removed this cover, perhaps from a copy.
                        Ok(evidence) if removed.contains(evidence.key.as_str()) => Answer::Skipped,
                        // The person chose this cover.
                        Ok(_) if before.as_ref().is_ok_and(|before| before.chosen) => {
                            Answer::Skipped
                        }
                        // No longer verified: nothing is asked on a guess.
                        Ok(evidence) if evidence.verified.is_none() => Answer::Skipped,
                        Ok(evidence) => match scraper.scrape_game(
                            &evidence,
                            &KnownFacts::default(),
                            &request,
                            now_unix(),
                            None,
                        ) {
                            Ok(report) => {
                                note_asked(&report);
                                let noted =
                                    before.as_ref().map_err(Clone::clone).and_then(|before| {
                                        record_added(
                                            &root,
                                            store,
                                            policy,
                                            before,
                                            &report.key,
                                            &game.absolute_path,
                                            &wanted.key,
                                        )
                                    });
                                // Without its record it could not be undone.
                                if let Err(error) = noted {
                                    unrecorded = Some(error);
                                }
                                let cover = store
                                    .load(&report.key)
                                    .ok()
                                    .and_then(|record| covers_of(&record, &assets, policy).next());
                                if let Some(cover) = cover {
                                    covers += 1;
                                    if let Some(numbers) = numbers().as_mut() {
                                        numbers.without = numbers.without.saturating_sub(1);
                                    }
                                    shared.found().insert(game.id, cover.path);
                                    wake.request_repaint_after(SHOW_EVERY);
                                }
                                answer_of(&report)
                            }
                            Err(_) => Answer::Partly,
                        },
                        Err(_) => Answer::Partly,
                    };
                    let answer = if refusals.any() {
                        Answer::Refused
                    } else {
                        answer
                    };
                    if matches!(answer, Answer::Nobody | Answer::Partly)
                        && waits < WAITS
                        && let Some(ends) = short_pause(
                            asked_with
                                .iter()
                                .filter_map(|provider| scraper.paused_until(*provider, now_unix())),
                            now_unix(),
                        )
                    {
                        // The same game again, when the pause is over.
                        waits += 1;
                        pause_ends = ends;
                        break;
                    }
                    waits = 0;
                    went += 1;
                    looked += 1;
                    if let Some(numbers) = numbers().as_mut() {
                        numbers.looked += 1;
                    }
                    say(format!(
                        "Looking for missing covers: {looked} of {total} games, {covers} found."
                    ));
                    if !tell(wanted, answer) || unrecorded.is_some() {
                        break;
                    }
                }
            },
        );
        match ran {
            Ok(()) => {}
            // Somebody took the engine in the same instant.
            Err(_) if went == 0 && EngineLock::try_job(&root).is_err() => {
                return Ok(Went::On(0));
            }
            Err(error) => return Err(error),
        }
        if let Some(error) = unrecorded {
            return Err(error);
        }
        Ok(if stopped {
            Went::Stopped
        } else {
            Went::On(went)
        })
    })
}

impl App {
    /// On every frame: shows covers found since, and starts the next look when
    /// one is due.
    pub(super) fn poll_artwork_fill(&mut self) {
        if REMOVED.swap(false, Ordering::AcqRel) {
            self.refresh_artwork_index();
        }
        self.artwork_fill
            .shared
            .library_work
            .store(self.activity.library_work_active(), Ordering::Release);
        let Some(index) = self.artwork.index.clone() else {
            return;
        };
        let shared = self.artwork_fill.shared.clone();
        let running = shared.running.load(Ordering::Acquire);
        let show = !running
            || self
                .artwork_fill
                .shown
                .is_none_or(|shown| shown.elapsed() >= SHOW_EVERY);
        if show {
            let found = std::mem::take(&mut *shared.found());
            if !found.is_empty() {
                index.add_found_covers(found);
                self.artwork.ask_missing_again();
                self.artwork_fill.shown = Some(Instant::now());
                self.catch_up_context.request_repaint();
            }
        }
        // Never from a test: it reads the real profile and asks providers.
        if cfg!(test)
            || running
            || !self.loaded
            || !self.library.settled()
            || !index.complete.load(Ordering::Acquire)
            || now_unix() < shared.next_at.load(Ordering::Acquire)
        {
            return;
        }
        shared.running.store(true, Ordering::Release);
        let library = self.library.clone();
        let wake = self.catch_up_context.clone();
        std::thread::spawn(move || {
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(library, index, &shared, &wake)
            }))
            .unwrap_or_else(|_| Err("it stopped unexpectedly".into()));
            let now = now_unix();
            let next = match ended {
                Ok(Ended::Done) => now + LOOK_AGAIN,
                Ok(Ended::Stopped) => {
                    say(String::new());
                    now + LOOK_AT_SWITCH
                }
                Ok(Ended::NotBefore(at)) => {
                    say("Waiting: today's limit is reached, or a provider did not answer.".into());
                    // Looked at before then too: the limit may be raised.
                    at.min(now + LIMIT_LOOK)
                }
                Err(error) => {
                    log::warn!("missing covers were not looked for: {error}");
                    say(format!("Missing covers are not looked for now: {error}."));
                    now + LOOK_AGAIN
                }
            };
            shared.next_at.store(next, Ordering::Release);
            shared.running.store(false, Ordering::Release);
            wake.request_repaint_after(Duration::from_secs(next.saturating_sub(now) + 1));
        });
    }

    /// On Activity: how many covers are missing, with Pause, Stop and Undo.
    /// Pause and Stop are the "Automatic artwork" switches, so they are still
    /// set after a restart.
    pub(super) fn artwork_fill_card(&mut self, ui: &mut egui::Ui) {
        let Some(numbers) = *numbers() else {
            return;
        };
        let added = shown().covers.len();
        if numbers.without == 0 && added == 0 {
            return;
        }
        let Ok(root) = engine_root() else {
            return;
        };
        let state = &mut self.artwork_fill;
        if state
            .settings
            .as_ref()
            .is_none_or(|(read, _)| read.elapsed() > Duration::from_secs(5))
        {
            state.settings = Some((Instant::now(), CatchUpSettings::load(&root)));
        }
        let Some((_, settings)) = state.settings.as_mut() else {
            return;
        };
        let before = settings.clone();
        ui.group(|ui| {
            ui.label(numbers.words());
            let providers = {
                let asked = asked();
                asked_words(&asked.0, &asked.1)
            };
            if let Some(providers) = providers.filter(|_| settings.may_run()) {
                ui.label(providers);
            }
            if numbers.held > 0 {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{} of them wait for RomM's saved list, which cannot be read now.",
                        super::browse_play::thousands(numbers.held)
                    ));
                    if ui.button("Go on without it").clicked() {
                        match std::fs::write(root.join(WITHOUT_ROMM), "") {
                            Ok(()) => state.shared.next_at.store(0, Ordering::Release),
                            Err(error) => say(format!("Not saved: {error}")),
                        }
                    }
                });
            }
            let line = line();
            if !settings.enabled {
                ui.label("Stopped. Nothing is looked up automatically.");
            } else if settings.paused {
                ui.label("Paused, also after a restart, until you press Resume.");
            } else if !line.is_empty() {
                ui.label(line);
            }
            ui.horizontal_wrapped(|ui| {
                if settings.enabled {
                    let pause = if settings.paused { "Resume" } else { "Pause" };
                    if ui.button(pause).clicked() {
                        settings.paused = !settings.paused;
                    }
                    if ui.button("Stop").clicked() {
                        settings.enabled = false;
                    }
                } else if ui.button("Start").clicked() {
                    settings.enabled = true;
                    settings.paused = false;
                }
                if added > 0 && !REMOVING.load(Ordering::Acquire) {
                    ui.label(
                        "Covers that earlier versions of EmuWiz fetched have no such record and stay.",
                    );
                    let all = if added == 1 {
                        "the 1 cover it added".to_string()
                    } else {
                        format!(
                            "the {} covers it added",
                            super::browse_play::thousands(added)
                        )
                    };
                    if !state.ask_remove {
                        state.ask_remove = ui.button(format!("Remove {all}…")).clicked();
                    } else {
                        if ui.button(format!("Yes, remove {all}")).clicked() {
                            state.ask_remove = false;
                            remove_in_background(None, ui.ctx().clone());
                        }
                        if ui.button("Keep them").clicked() {
                            state.ask_remove = false;
                        }
                    }
                }
            });
        });
        if *settings != before {
            if let Err(error) = settings.save(&root) {
                say(format!("Not saved: {error}"));
                *settings = before;
            } else {
                // Looked at straight away, not at the next minute.
                state.shared.next_at.store(0, Ordering::Release);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WITH: [Provider; 1] = [Provider::LibretroThumbnails];
    const INTERVAL: u64 = 30 * 86_400;

    fn game(id: i64) -> Wanted {
        Wanted {
            key: id.to_string(),
            archive: archive(id),
        }
    }

    fn archive(id: i64) -> PersistedArchive {
        PersistedArchive {
            id,
            source_folder_id: 1,
            relative_path: format!("{id}.gba").into(),
            absolute_path: format!("/fixture/{id}.gba").into(),
            archive_kind: "direct_game_image".into(),
            display_name: id.to_string(),
            normalized_name: id.to_string(),
            size_bytes: Some(1),
            modified_time_unix_seconds: Some(1),
            platform: Some("Game Boy Advance".into()),
            platform_source: Some("fixture".into()),
            last_known_health: "pending".into(),
            last_seen_at: "fixture".into(),
            last_verified_missing_at: None,
            identity_report: None,
        }
    }

    /// One pass over the games still due: the ids asked about, and the end.
    fn one_pass(
        root: &Path,
        ids: std::ops::Range<i64>,
        answer: impl Fn(i64) -> Answer,
    ) -> (Vec<i64>, Ended) {
        one_pass_at(1000, root, ids, answer)
    }

    fn one_pass_at(
        now: u64,
        root: &Path,
        ids: std::ops::Range<i64>,
        answer: impl Fn(i64) -> Answer,
    ) -> (Vec<i64>, Ended) {
        let mut kept = Kept::open(root, &WITH).unwrap();
        let due = ids
            .map(game)
            .filter(|game| kept.is_due(game, now, INTERVAL))
            .collect();
        let mut asked = Vec::new();
        let ended = pass(&mut kept, due, &|| now, &mut |group, tell| {
            let mut went = 0;
            for game in group {
                asked.push(game.archive.id);
                went += 1;
                if !tell(game, answer(game.archive.id)) {
                    break;
                }
            }
            Ok(Went::On(went))
        })
        .unwrap();
        (asked, ended)
    }

    #[test]
    fn every_game_is_asked_about_once_across_restarts() {
        let root = tempfile::tempdir().unwrap();
        // Game 3 was only partly answered for: it is asked about again.
        let (asked, ended) = one_pass(root.path(), 0..120, |id| {
            if id == 3 {
                Answer::Partly
            } else {
                Answer::Finished
            }
        });
        assert_eq!(asked, (0..120).collect::<Vec<_>>());
        assert_eq!(ended, Ended::Done);
        // The one left over waits a day, and a new game comes before it.
        assert!(
            one_pass(root.path(), 0..120, |_| Answer::Finished)
                .0
                .is_empty()
        );
        let (asked, _) = one_pass_at(1000 + PARTLY_AGAIN, root.path(), 0..121, |_| {
            Answer::Finished
        });
        assert_eq!(asked, [120, 3]);
        // Not before the time the person set; after it, not all on one day.
        let again = |now| {
            let kept = Kept::open(root.path(), &WITH).unwrap();
            (0..121)
                .filter(|id| kept.is_due(&game(*id), now, INTERVAL))
                .count()
        };
        assert_eq!(again(999 + INTERVAL), 0);
        let some = again(1000 + INTERVAL + INTERVAL / 6);
        assert!((20..100).contains(&some), "{some}");
        assert_eq!(again(1000 + PARTLY_AGAIN + INTERVAL + INTERVAL / 3), 121);
    }

    #[test]
    fn it_waits_when_nobody_answers_or_a_provider_refuses() {
        let root = tempfile::tempdir().unwrap();
        let (asked, ended) = one_pass(root.path(), 0..100, |_| Answer::Nobody);
        assert_eq!(asked.len(), NOBODY);
        assert_eq!(ended, Ended::NotBefore(1000 + 3600));
        let (asked, ended) = one_pass(root.path(), 0..100, |_| Answer::Refused);
        assert_eq!(asked.len(), 1);
        assert_eq!(ended, Ended::NotBefore(1000 + 7200));
        // Those it asked about wait a day; the others are due.
        // One that somebody answered for in between is no failure in a row.
        let (asked, ended) = one_pass(root.path(), 100..200, |id| {
            if id % 2 == 0 {
                Answer::Nobody
            } else {
                Answer::Partly
            }
        });
        assert_eq!((asked.len(), ended), (100, Ended::Done));
    }

    #[test]
    fn only_other_providers_or_another_system_start_it_over() {
        let root = tempfile::tempdir().unwrap();
        one_pass(root.path(), 0..3, |_| Answer::Finished);
        let due = |with: &[Provider], game: &Wanted| {
            Kept::open(root.path(), with)
                .unwrap()
                .is_due(game, 1001, INTERVAL)
        };
        // A new name or place is the same game.
        let mut moved = game(1);
        moved.archive.absolute_path = "/fixture/elsewhere/one.gba".into();
        assert!(!due(&WITH, &moved));
        moved.archive.platform = Some("Game Boy".into());
        assert!(due(&WITH, &moved));
        assert!(due(&[Provider::Igdb], &game(1)));
    }

    #[test]
    fn a_found_cover_shows_without_a_new_index() {
        let index = MediaIndex::default();
        assert!(index.source(1, Kind::Cover).is_none());
        index.add_found_covers(HashMap::from([(1, PathBuf::from("/fixture/1.png"))]));
        index.add_found_covers(HashMap::from([(2, PathBuf::from("/fixture/2.png"))]));
        assert!(index.source(1, Kind::Cover).is_some());
        assert!(index.source(2, Kind::Cover).is_some());
        assert!(index.source(3, Kind::Cover).is_none());
        assert!(index.source(1, Kind::Screenshot(0)).is_none());
    }

    #[test]
    fn what_is_missing_is_said_with_a_measured_pace() {
        let mut numbers = Numbers {
            without: 12_345,
            daily_total: Some(2_000),
            ..Numbers::default()
        };
        assert_eq!(
            numbers.words(),
            "Covers: 12,345 verified games still without one, at most 2,000 requests a day."
        );
        numbers.looked = 100;
        numbers.requests = 400;
        assert_eq!(
            numbers.words(),
            "Covers: 12,345 verified games still without one, about 500 a day."
        );
        numbers.daily_total = None;
        numbers.without = 1;
        assert_eq!(
            numbers.words(),
            "Covers: 1 verified game still without one."
        );
    }

    #[test]
    fn the_daily_limit_waits_without_counting_as_a_failure() {
        let root = tempfile::tempdir().unwrap();
        let mut kept = Kept::open(root.path(), &WITH).unwrap();
        let ended = pass(&mut kept, vec![game(1)], &|| 1000, &mut |_, _| {
            Ok(Went::Until(86_400))
        });
        assert_eq!(ended, Ok(Ended::NotBefore(86_400)));
        assert_eq!(kept.put, Put::default());
        assert!(kept.is_due(&game(1), 1000, INTERVAL));
    }

    /// Many games can lose their only cover at once: a file that just says
    /// there is no picture is no cover any more. They queue up behind the same
    /// daily limit, each is asked about once, and none that is not verified.
    /// No request is made here: the limit is the real one, the answers are not.
    #[test]
    fn five_hundred_games_without_a_cover_at_once_keep_to_the_daily_limit() {
        use archivefs_core::dat::library_identity_summary::LibraryItemHashes;
        use archivefs_core::metadata_engine::limiter::{Clock, RequestOutcome};
        struct Hand(AtomicU64);
        impl Clock for Hand {
            fn now(&self) -> u64 {
                self.0.load(Ordering::Relaxed)
            }
            fn sleep(&self, _: Duration) {}
        }
        const A_GAME: u32 = 4;
        let mut library = Library::new((0..510).map(archive).collect());
        for game in &mut library.games {
            // The last five are not verified.
            if game.archive.id < 505 {
                game.dat_exact_hashes = Some(LibraryItemHashes {
                    sha1: Some(format!("{:040x}", game.archive.id + 1)),
                    ..Default::default()
                });
            }
        }
        let index = MediaIndex::default();
        let root = tempfile::tempdir().unwrap();
        let today = now_unix() / 86_400 * 86_400;
        let clock = Arc::new(Hand(AtomicU64::new(today)));
        let limiter = RequestLimiter::with_clock(clock.clone(), None);
        let settings = CatchUpSettings::default();
        assert_eq!(settings.daily_total, Some(2_000));
        let mut asked = Vec::new();
        let mut one_day = || {
            let rules = Rules::now(root.path(), &library, &index).unwrap();
            let mut kept = Kept::open(root.path(), &WITH).unwrap();
            let games = wanted(&library, &index, &kept, &rules, INTERVAL);
            let ended = pass(&mut kept, games, &|| clock.now(), &mut |group, tell| {
                if let Some(until) = settings.used_up_until(&limiter, clock.now()) {
                    return Ok(Went::Until(until));
                }
                let mut went = 0;
                for game in group {
                    if settings.used_up_until(&limiter, clock.now()).is_some() {
                        break;
                    }
                    for _ in 0..A_GAME {
                        clock.0.fetch_add(1, Ordering::Relaxed);
                        limiter
                            .try_acquire(WITH[0], Priority::Background)
                            .unwrap()
                            .finish(RequestOutcome::Success);
                    }
                    asked.push(game.archive.id);
                    went += 1;
                    tell(game, Answer::Finished);
                }
                Ok(Went::On(went))
            })
            .unwrap();
            (ended, limiter.used_today_in_all())
        };
        let tomorrow = today + 86_400;
        assert_eq!(one_day(), (Ended::NotBefore(tomorrow), 2_000));
        // Looking again on the same day asks nobody.
        assert_eq!(one_day(), (Ended::NotBefore(tomorrow), 2_000));
        clock.0.store(tomorrow, Ordering::Relaxed);
        assert_eq!(one_day(), (Ended::Done, 5 * A_GAME));
        assert_eq!(one_day(), (Ended::Done, 5 * A_GAME));
        asked.sort_unstable();
        assert_eq!(asked, (0..505).collect::<Vec<_>>());
    }

    /// A stored cover with its record, as the search leaves it.
    fn added(root: &Path, name: &str, state: RecordState) -> Entry {
        use archivefs_core::metadata_engine::evidence::MatchBasis;
        use archivefs_core::metadata_engine::store::ProviderRecord;
        let game = PathBuf::from(format!("/fixture/{name}.gba"));
        let key = GameKey::from_path(&game);
        let assets = AssetCache::new(root);
        let cover = assets.root().join(format!("{name}.png"));
        std::fs::create_dir_all(assets.root()).unwrap();
        std::fs::write(&cover, name).unwrap();
        let from = Provider::LibretroThumbnails;
        assets
            .record_download(&key, AssetKind::CoverFront, None, from, &cover)
            .unwrap();
        MetadataStore::new(root)
            .update(&key, |record| {
                record.put_provider_record(
                    from,
                    ProviderRecord {
                        provider_game_id: None,
                        title: Some(name.to_string()),
                        fetched_at_unix_seconds: 1,
                        basis: MatchBasis::VerifiedNamePlatform,
                        state,
                        fields: Default::default(),
                        assets: Vec::new(),
                    },
                );
                Ok(())
            })
            .unwrap();
        let entry = Entry {
            game,
            key: key.as_str().to_string(),
            cover: Some(cover),
            from: Some(from),
            answers: vec![from],
            windows: BTreeSet::from([format!("file of {name}")]),
            at: 1,
            undone: false,
        };
        write_added(root, &entry).unwrap();
        entry
    }

    #[test]
    fn covers_it_added_are_removed_for_one_game_or_all_but_not_confirmed_ones() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let one = added(root, "one", RecordState::Accepted);
        let two = added(root, "two", RecordState::Accepted);
        let own = added(root, "own", RecordState::Confirmed { at_unix_seconds: 2 });
        let there = |entry: &Entry| entry.cover.as_ref().unwrap().is_file();
        assert_eq!(undo(root, Some(&one.key)), Ok(1));
        assert!(!there(&one) && there(&two) && there(&own));
        assert_eq!(undo(root, None), Ok(1));
        assert!(!there(&two) && there(&own));
        let record = |entry: &Entry| {
            MetadataStore::new(root)
                .load(&GameKey::parse(&entry.key).unwrap())
                .unwrap()
        };
        assert!(record(&two).providers.is_empty());
        assert_eq!(record(&own).providers.len(), 1);
        // Remembered, so that it is not fetched again; a second Undo does
        // nothing.
        assert!(read_added(root).values().all(|entry| entry.undone));
        assert_eq!(undo(root, None), Ok(0));
    }

    #[test]
    fn a_picture_that_did_not_come_is_no_answer() {
        let report = |provider, downloaded, deferred| ScrapeReport {
            key: GameKey::from_path(Path::new("/fixture/1.gba")),
            steps: vec![(
                provider,
                ProviderStep::Used {
                    new_lookup: true,
                    downloaded,
                    queued: deferred,
                },
            )],
            missing_fields: Vec::new(),
            missing_assets: Vec::new(),
            lookups: 1,
            downloaded,
            queued: deferred,
            deferred,
            suggestions: 0,
            cancelled: false,
        };
        // Offline, libretro's address is made up here and nothing arrives.
        let libretro = Provider::LibretroThumbnails;
        assert_eq!(answer_of(&report(libretro, 0, 1)), Answer::Nobody);
        assert_eq!(answer_of(&report(libretro, 1, 0)), Answer::Finished);
        // Not asked now, while the others were asked lately: no failure, so
        // the search does not hold back as if nobody could be reached.
        let mut kept_for_the_person = report(Provider::TheGamesDb, 0, 0);
        kept_for_the_person.steps = vec![
            (Provider::Igdb, ProviderStep::NotFoundRecently),
            (
                Provider::TheGamesDb,
                ProviderStep::NotApplicable {
                    detail: String::new(),
                },
            ),
        ];
        assert_eq!(answer_of(&kept_for_the_person), Answer::Finished);
        // Another provider's answer came over the network.
        assert_eq!(
            answer_of(&report(Provider::SteamGridDb, 0, 1)),
            Answer::Partly
        );
    }

    #[test]
    fn only_a_short_pause_is_waited_for() {
        assert_eq!(short_pause([].into_iter(), 100), None);
        assert_eq!(short_pause([130, 160].into_iter(), 100), Some(160));
        // One that is away for an hour does not keep the others from answering.
        assert_eq!(short_pause([130, 3700].into_iter(), 100), Some(130));
        assert_eq!(short_pause([3700].into_iter(), 100), None);
    }

    #[test]
    fn a_game_that_is_not_verified_now_is_not_remembered() {
        let root = tempfile::tempdir().unwrap();
        let (asked, ended) = one_pass(root.path(), 0..9, |_| Answer::Skipped);
        assert_eq!((asked.len(), ended), (9, Ended::Done));
        let (asked, _) = one_pass(root.path(), 0..9, |_| Answer::Finished);
        assert_eq!(asked.len(), 9);
    }

    #[test]
    fn a_cover_that_came_later_is_undone_with_the_answer_it_came_from() {
        let root = tempfile::tempdir().unwrap();
        let entry = |cover: Option<&str>, answers: &[Provider]| Entry {
            game: "/fixture/1.gba".into(),
            key: GameKey::from_path(Path::new("/fixture/1.gba"))
                .as_str()
                .into(),
            cover: cover.map(PathBuf::from),
            from: cover.map(|_| Provider::Igdb),
            answers: answers.to_vec(),
            windows: BTreeSet::new(),
            at: 1,
            undone: false,
        };
        write_added(root.path(), &entry(None, &[Provider::Igdb])).unwrap();
        write_added(root.path(), &entry(Some("/store/1.png"), &[])).unwrap();
        assert_eq!(
            read_added(root.path()).into_values().collect::<Vec<_>>(),
            [entry(Some("/store/1.png"), &[Provider::Igdb])]
        );
    }

    #[test]
    fn only_games_romm_had_a_cover_for_wait_while_its_list_cannot_be_read() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let (had, other) = (Path::new("/fixture/1.gba"), Path::new("/fixture/2.gba"));
        let now = |list, without| Romm::now(root, list, without, || vec![mark(had)]).unwrap();
        // Never read here, or no RomM at all: nothing waits.
        assert_eq!(now(RommList::Unreadable, false), Romm::HoldsNone);
        assert_eq!(now(RommList::Absent, false), Romm::HoldsNone);
        assert_eq!(now(RommList::Read, false), Romm::HoldsNone);
        for list in [RommList::Unreadable, RommList::Absent] {
            let romm = now(list, false);
            assert!(romm.holds(had) && !romm.holds(other), "{list:?}");
        }
        assert!(!now(RommList::Unreadable, true).holds(had));
    }

    #[test]
    fn the_card_names_the_providers_that_were_asked() {
        let may = [Provider::LibretroThumbnails, Provider::SteamGridDb];
        assert_eq!(asked_words(&[], &[]), None);
        assert!(asked_words(&may, &[]).unwrap().starts_with("May ask: "));
        let said = asked_words(&may, &may[..1]).unwrap();
        assert!(!said.contains(may[1].label()), "{said}");
        assert!(said.contains(may[0].label()), "{said}");
    }

    #[test]
    fn an_answer_the_person_used_since_survives_undo() {
        use archivefs_core::metadata_engine::provider::AssetReference;
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let entry = added(root, "one", RecordState::Accepted);
        let key = GameKey::parse(&entry.key).unwrap();
        let store = MetadataStore::new(root);
        let assets = AssetCache::new(root);
        let screenshot = AssetReference {
            kind: AssetKind::Screenshot,
            url: "https://example.invalid/shot.png".into(),
            region: None,
        };
        // "Get artwork" fetched a screenshot from the same answer.
        let file = assets.stem_for_test(&key, Provider::LibretroThumbnails, &screenshot);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file.with_extension("png"), "shot").unwrap();
        store
            .update(&key, |record| {
                let held = record
                    .providers
                    .get_mut(&Provider::LibretroThumbnails)
                    .unwrap();
                held.assets.push(screenshot);
                Ok(())
            })
            .unwrap();
        assert_eq!(undo(root, None), Ok(1));
        assert!(!entry.cover.unwrap().exists(), "the cover itself goes");
        assert_eq!(store.load(&key).unwrap().providers.len(), 1);
    }

    #[test]
    fn an_answer_from_before_a_rename_is_not_the_searchs_own() {
        let folder = tempfile::tempdir().unwrap();
        let entry = added(folder.path(), "one", RecordState::Accepted);
        let before = Before::of(
            &MetadataStore::new(folder.path()),
            &AssetCache::new(folder.path()),
            &ProviderPolicy::default(),
            &GameKey::parse(&entry.key).unwrap(),
            Path::new("/fixture/new name.gba"),
        );
        assert_eq!(
            before,
            Ok(Before {
                chosen: false,
                answers: vec![Provider::LibretroThumbnails],
                covers: Vec::new(),
            })
        );
    }

    #[test]
    fn a_game_in_an_archive_has_its_undo_and_stays_removed() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let entry = added(root, "one", RecordState::Accepted);
        // The window knows the archive's checksum, the engine the game's.
        let from = Provider::LibretroThumbnails;
        let shown = Shown::from(&read_added(root));
        assert_eq!(shown.of("file of one"), Some((entry.key.clone(), from)));
        assert_eq!(shown.of("file of two"), None);
        assert!(shown.shares(&entry.key, "file of two"));
        assert!(!shown.shares(&entry.key, "file of one"));
        // The same game in another archive.
        let copy = Entry {
            cover: None,
            from: None,
            answers: Vec::new(),
            windows: BTreeSet::from(["file of two".to_string()]),
            ..entry.clone()
        };
        write_added(root, &copy).unwrap();
        let shown = Shown::from(&read_added(root));
        for window in ["file of one", "file of two"] {
            assert_eq!(shown.of(window), Some((entry.key.clone(), from)));
        }
        assert_eq!(undo(root, Some(&entry.key)), Ok(1));
        let removed = removed_keys(&read_added(root));
        for key in ["file of one", "file of two", &entry.key] {
            assert!(removed.contains(key), "{key}");
        }
    }

    #[test]
    fn a_cover_is_recorded_as_added_only_when_it_was_not_there_before() {
        use archivefs_core::metadata_engine::provider::AssetReference;
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        let (store, assets) = (MetadataStore::new(root), AssetCache::new(root));
        let policy = ProviderPolicy::default();
        let from = Provider::LibretroThumbnails;
        let entry = added(root, "one", RecordState::Accepted);
        std::fs::remove_file(root.join(ADDED)).unwrap();
        let key = GameKey::parse(&entry.key).unwrap();
        let before = || Before::of(&store, &assets, &policy, &key, &entry.game).unwrap();
        let nothing = before();
        // The cover its answer names comes in.
        let cover = AssetReference {
            kind: AssetKind::CoverFront,
            url: "https://example.invalid/cover.png".into(),
            region: None,
        };
        let file = assets
            .stem_for_test(&key, from, &cover)
            .with_extension("png");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "cover").unwrap();
        store
            .update(&key, |record| {
                record.providers.get_mut(&from).unwrap().assets.push(cover);
                Ok(())
            })
            .unwrap();
        let record = |before: &Before| {
            record_added(root, &store, &policy, before, &key, &entry.game, "window").unwrap();
            read_added(root).into_values().next()
        };
        // It was there already: nothing of ours.
        assert_eq!(record(&before()), None);
        let noted = record(&nothing).unwrap();
        assert_eq!((noted.cover, noted.from), (Some(file), Some(from)));
        assert!(noted.answers.is_empty(), "the answer was there before");
        assert!(noted.windows.contains("window"));
    }
}
