//! Covers for verified games that have none, however long they have been
//! verified. Local pictures come first: this starts only once every picture
//! folder on hand has been looked through, and asks the allowed providers for
//! what is still missing. It works slowly in the background, gives way to a
//! person, remembers where it got to, and a cover shows as soon as it is there.

use super::App;
use super::get_artwork::{Catalogues, Refusals, back_off_seconds, evidence_with, finished};
use super::library::Library;
use super::media_sources::{Kind, MediaIndex, RommList, Source};
use archivefs_core::PersistedArchive;
use archivefs_core::metadata_aggregation::{AggregationInput, AssetKind, Provider};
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
    store::{MetadataStore, RecordState, add_candidates},
};
use eframe::egui;
use std::collections::{BTreeMap, HashMap, HashSet};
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
/// Between two looks for games that have come to need a cover.
const LOOK_AGAIN: u64 = 3600;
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

/// The same for a path in every version of EmuWiz (FNV-1a).
fn mark(path: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str()
        .as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        })
}

#[derive(Default, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
struct Head {
    asked_with: Vec<Provider>,
    since: u64,
}

#[derive(Default, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
struct Put {
    failures: u32,
    not_before: u64,
}

/// Which games were asked about already, with which providers. Asking starts
/// over when the person allows other providers, and after `valid` seconds.
struct Kept {
    log: std::fs::File,
    waiting: PathBuf,
    passed: HashSet<u64>,
    again: HashSet<u64>,
    put: Put,
}

impl Kept {
    fn open(root: &Path, asked_with: &[Provider], now: u64, valid: u64) -> Result<Self, String> {
        let file = root.join(PASSED);
        let waiting = root.join(WAITING);
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut lines = text.lines();
        let head: Option<Head> = lines.next().and_then(|l| serde_json::from_str(l).ok());
        let holds = head
            .is_some_and(|head| head.asked_with == asked_with && now < head.since + valid.max(1));
        let (mut passed, mut again) = (HashSet::new(), HashSet::new());
        let mut put = Put::default();
        if holds {
            for line in lines {
                let (set, hash) = match line.strip_prefix('~') {
                    Some(hash) => (&mut again, hash),
                    None => (&mut passed, line),
                };
                if let Ok(hash) = u64::from_str_radix(hash, 16) {
                    set.insert(hash);
                }
            }
            put = std::fs::read(&waiting)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
        } else {
            let head = Head {
                asked_with: asked_with.to_vec(),
                since: now,
            };
            let head = serde_json::to_string(&head).map_err(|error| error.to_string())?;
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

    fn is_due(&self, path: &Path) -> bool {
        !self.passed.contains(&mark(path))
    }

    /// Games never asked about come before those somebody did not answer for.
    fn in_order(&self, mut games: Vec<PersistedArchive>) -> Vec<PersistedArchive> {
        games.sort_by_key(|game| self.again.contains(&mark(&game.absolute_path)));
        games
    }

    fn note(&mut self, path: &Path, done: bool) -> Result<(), String> {
        let hash = mark(path);
        let new = if done {
            self.passed.insert(hash)
        } else {
            self.again.insert(hash)
        };
        if new {
            let sign = if done { "" } else { "~" };
            writeln!(self.log, "{sign}{hash:016x}").map_err(|error| error.to_string())?;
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
    // Libretro's lookup makes no request, so only a picture that came says
    // that it could be reached.
    let answered = report.steps.iter().any(|(provider, step)| {
        *provider != Provider::LibretroThumbnails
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

type Tell<'a> = dyn FnMut(&PersistedArchive, Answer) -> bool + 'a;

/// Works through `games`. `ask` is given the games still to do, a group at a
/// time, tells each answer, and ends the group when told `false`.
fn pass(
    kept: &mut Kept,
    games: Vec<PersistedArchive>,
    now: &dyn Fn() -> u64,
    ask: &mut dyn FnMut(&[PersistedArchive], &mut Tell<'_>) -> Result<Went, String>,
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
            if let Err(error) = kept.note(&game.absolute_path, answer == Answer::Finished) {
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

/// Verified games with no cover from any source, not asked about yet.
/// Left out: a game whose own folders are away, one that waits for RomM's
/// list, and one whose automatic cover the person removed.
fn wanted(
    library: &Library,
    index: &MediaIndex,
    kept: &Kept,
    added: &Added,
    romm: &Romm,
) -> Vec<PersistedArchive> {
    let away = index.late.get().map(|late| &late.not_looked);
    library
        .games
        .iter()
        .filter(|game| {
            game.dat_exact_hashes.is_some()
                && index.source(game.archive.id, Kind::Cover).is_none()
                && !away.is_some_and(|away| away.contains(&game.archive.id))
                && !romm.holds(&game.archive.absolute_path)
                && !added
                    .get(&game.archive.absolute_path)
                    .is_some_and(|entry| entry.undone)
                && kept.is_due(&game.archive.absolute_path)
        })
        .map(|game| game.archive.clone())
        .collect()
}

/// The games that may have a cover in RomM's saved list while it cannot be
/// read.
#[derive(Debug, PartialEq)]
enum Romm {
    HoldsNone,
    /// The games that had their cover from it when it was last read.
    Holds(HashSet<u64>),
    /// It was never read here, so nothing is known about any game.
    HoldsAll,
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
        Ok(match (known, list) {
            (Some(known), _) => Self::Holds(
                known
                    .lines()
                    .filter_map(|line| u64::from_str_radix(line, 16).ok())
                    .collect(),
            ),
            (None, RommList::Unreadable) => Self::HoldsAll,
            // RomM was never set up, or never read: there is nothing to wait
            // for.
            (None, _) => Self::HoldsNone,
        })
    }

    fn holds(&self, game: &Path) -> bool {
        match self {
            Self::HoldsNone => false,
            Self::Holds(games) => games.contains(&mark(game)),
            Self::HoldsAll => true,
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
    at: u64,
    #[serde(default)]
    undone: bool,
}

type Added = BTreeMap<PathBuf, Entry>;

fn read_added(root: &Path) -> Added {
    std::fs::read_to_string(root.join(ADDED))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
        .fold(Added::new(), |mut added, mut entry| {
            // A cover that came at a later look adds to the first one.
            if !entry.undone
                && let Some(first) = added.get(&entry.game)
                && !first.undone
            {
                for provider in &first.answers {
                    if !entry.answers.contains(provider) {
                        entry.answers.push(*provider);
                    }
                }
                entry.cover = entry.cover.or_else(|| first.cover.clone());
                entry.from = entry.from.or(first.from);
            }
            added.insert(entry.game.clone(), entry);
            added
        })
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

/// Takes away what the search added, for one game or for all: the cover's
/// file in the picture store and the answers stored with it. What the person
/// confirmed or chose since stays. These games are not looked up again.
/// Returns the number of covers removed.
fn undo(root: &Path, only: Option<&Path>) -> Result<usize, String> {
    let _wanted = EngineLock::wait_for_job(root, Duration::from_secs(60));
    let _job = EngineLock::try_job(root)?;
    let (store, assets) = (MetadataStore::new(root), AssetCache::new(root));
    let mut removed = 0;
    for entry in read_added(root).into_values() {
        if entry.undone || only.is_some_and(|only| only != entry.game) {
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
static SHOWN: Mutex<BTreeMap<PathBuf, Provider>> = Mutex::new(BTreeMap::new());
/// Covers were removed: the index in use still names them.
static REMOVED: AtomicBool = AtomicBool::new(false);
static REMOVING: AtomicBool = AtomicBool::new(false);

fn shown() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, Provider>> {
    SHOWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn show_all(added: &Added) {
    *shown() = added
        .values()
        .filter(|entry| !entry.undone && entry.cover.is_some())
        .filter_map(|entry| Some((entry.game.clone(), entry.from?)))
        .collect();
}

fn remove_in_background(only: Option<PathBuf>, wake: egui::Context) {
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
pub(super) fn show_added(ui: &mut egui::Ui, game: &Path) {
    let Some(from) = shown().get(game).copied() else {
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
            .on_hover_text("It is not looked up again automatically.")
            .clicked()
        {
            remove_in_background(Some(game.to_path_buf()), ui.ctx().clone());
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
static ASKED: Mutex<(Vec<Provider>, Vec<Provider>)> = Mutex::new((Vec::new(), Vec::new()));

fn asked() -> std::sync::MutexGuard<'static, (Vec<Provider>, Vec<Provider>)> {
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
    (!may.is_empty()).then(|| {
        format!(
            "May ask: {}. One that needs a key is asked only when you have saved it.",
            names(may)
        )
    })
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
        let games = if self.without == 1 { "game" } else { "games" };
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
}

/// RomM answers from its copy on this computer, already in the index.
fn askable(policy: &ProviderPolicy) -> Vec<Provider> {
    let mut providers = policy.askable_order();
    providers.retain(|provider| *provider != Provider::Romm);
    providers
}

/// When the last of these pauses is over, if all of them are short.
fn short_pause(ends: impl Iterator<Item = u64>, now: u64) -> Option<u64> {
    ends.max().filter(|end| *end <= now + SHORT_PAUSE)
}

fn run(
    library: Arc<Library>,
    index: Arc<MediaIndex>,
    shared: &Shared,
    wake: &eframe::egui::Context,
) -> Result<Ended, String> {
    let root = engine_root()?;
    let added = read_added(&root);
    show_all(&added);
    let mut settings = CatchUpSettings::load(&root);
    if index.romm_list == RommList::Read && settings.without_romm {
        // It is back: the next time it cannot be read is a new question.
        settings.without_romm = false;
        settings.save(&root)?;
    }
    let romm = Romm::now(&root, index.romm_list, settings.without_romm, || {
        covered_by_romm(&library, &index)
    })?;
    let (without, held) = without_cover(&library, &index, &romm);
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
    if index.folder_away {
        return Err("one of your picture folders is not available".into());
    }
    let policy = load_policy(&root)?;
    let asked_with = askable(&policy);
    if asked_with.is_empty() {
        say("No provider may be asked for missing covers.".into());
        return Ok(Ended::Done);
    }
    asked().0.clone_from(&asked_with);
    let started = now_unix();
    let mut kept = Kept::open(&root, &asked_with, started, policy.not_found_seconds())?;
    if kept.put.not_before > started {
        return Ok(Ended::NotBefore(kept.put.not_before));
    }
    let games = wanted(&library, &index, &kept, &added, &romm);
    drop(added);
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
        if !CatchUpSettings::load(&root).may_run() {
            return Ok(Went::Stopped);
        }
        if let Some(total) = CatchUpSettings::load(&root).daily_total
            && limiter.used_today_in_all() >= total
        {
            return Ok(Went::Until((now_unix() / 86_400 + 1) * 86_400));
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
        if askable(&load_policy(&root)?) != asked_with {
            return Ok(Went::Stopped);
        }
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
                for game in group {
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
                    if settings.daily_total.is_some_and(|total| used >= total) {
                        break;
                    }
                    let had: Vec<Provider> = store
                        .find(None, &game.absolute_path)
                        .ok()
                        .flatten()
                        .map(|record| record.providers.keys().copied().collect())
                        .unwrap_or_default();
                    let answer = match evidence_with(game, &mut catalogues) {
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
                                let mut held = AggregationInput::default();
                                let mut answers = Vec::new();
                                if let Ok(record) = store.load(&report.key) {
                                    add_candidates(&record, &assets, policy, &mut held);
                                    answers = record
                                        .providers
                                        .keys()
                                        .filter(|provider| !had.contains(provider))
                                        .copied()
                                        .collect();
                                }
                                let cover = held
                                    .artwork
                                    .into_iter()
                                    .find(|picture| picture.kind == AssetKind::CoverFront);
                                let fetched = cover.as_ref().filter(|_| report.downloaded > 0);
                                if fetched.is_some() || !answers.is_empty() {
                                    let noted = write_added(
                                        &root,
                                        &Entry {
                                            game: game.absolute_path.clone(),
                                            key: report.key.as_str().to_string(),
                                            cover: fetched.map(|cover| cover.path.clone()),
                                            from: fetched.map(|cover| cover.provenance.provider),
                                            answers,
                                            at: now_unix(),
                                            undone: false,
                                        },
                                    );
                                    // Without its record it could not be undone.
                                    if let Err(error) = noted {
                                        unrecorded = Some(error);
                                    }
                                }
                                if let Some(cover) = fetched {
                                    shown().insert(
                                        game.absolute_path.clone(),
                                        cover.provenance.provider,
                                    );
                                }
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
                    if !tell(game, answer) || unrecorded.is_some() {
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
        let added = shown().len();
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
            if numbers.held > 0 && !settings.without_romm {
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!(
                        "{} of them wait for RomM's saved list, which cannot be read now.",
                        super::browse_play::thousands(numbers.held)
                    ));
                    if ui.button("Go on without it").clicked() {
                        settings.without_romm = true;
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

    fn game(id: i64) -> PersistedArchive {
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
        let mut kept = Kept::open(root, &WITH, 1000, 100).unwrap();
        let due = ids
            .map(game)
            .filter(|game| kept.is_due(&game.absolute_path))
            .collect();
        let mut asked = Vec::new();
        let ended = pass(&mut kept, due, &|| 1000, &mut |group, tell| {
            let mut went = 0;
            for game in group {
                asked.push(game.id);
                went += 1;
                if !tell(game, answer(game.id)) {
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
        // A new game comes before the one left over.
        let (asked, _) = one_pass(root.path(), 0..121, |_| Answer::Finished);
        assert_eq!(asked, [120, 3]);
        assert!(
            one_pass(root.path(), 0..121, |_| Answer::Finished)
                .0
                .is_empty()
        );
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
        // One that somebody answered for in between is no failure in a row.
        let (asked, ended) = one_pass(root.path(), 0..100, |id| {
            if id % 2 == 0 {
                Answer::Nobody
            } else {
                Answer::Partly
            }
        });
        assert_eq!((asked.len(), ended), (100, Ended::Done));
    }

    #[test]
    fn other_providers_or_enough_time_start_it_over() {
        let root = tempfile::tempdir().unwrap();
        one_pass(root.path(), 0..3, |_| Answer::Finished);
        let due = |with: &[Provider], now| {
            Kept::open(root.path(), with, now, 100)
                .unwrap()
                .is_due(Path::new("/fixture/1.gba"))
        };
        assert!(!due(&WITH, 1099));
        assert!(due(&WITH, 1100));
        one_pass(root.path(), 0..3, |_| Answer::Finished);
        assert!(due(&[Provider::Igdb], 1001));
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
            "Covers: 12,345 games still without one, at most 2,000 requests a day."
        );
        numbers.looked = 100;
        numbers.requests = 400;
        assert_eq!(
            numbers.words(),
            "Covers: 12,345 games still without one, about 500 a day."
        );
        numbers.daily_total = None;
        numbers.without = 1;
        assert_eq!(numbers.words(), "Covers: 1 game still without one.");
    }

    #[test]
    fn the_daily_limit_waits_without_counting_as_a_failure() {
        let root = tempfile::tempdir().unwrap();
        let mut kept = Kept::open(root.path(), &WITH, 1000, 100).unwrap();
        let ended = pass(&mut kept, vec![game(1)], &|| 1000, &mut |_, _| {
            Ok(Went::Until(86_400))
        });
        assert_eq!(ended, Ok(Ended::NotBefore(86_400)));
        assert_eq!(kept.put, Put::default());
        assert!(kept.is_due(Path::new("/fixture/1.gba")));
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
        assert_eq!(undo(root, Some(&one.game)), Ok(1));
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
        assert_eq!(short_pause([130, 100 + 3600].into_iter(), 100), None);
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
        // Never read here: nothing is known, so every game waits.
        assert_eq!(now(RommList::Unreadable, false), Romm::HoldsAll);
        // No RomM at all: nothing waits.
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
}
