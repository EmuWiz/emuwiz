//! Covers for verified games that have none, however long they have been
//! verified. Local pictures come first: this starts only once every picture
//! folder on hand has been looked through, and asks the allowed providers for
//! what is still missing. It works slowly in the background, gives way to a
//! person, remembers where it got to, and a cover shows as soon as it is there.

use super::App;
use super::get_artwork::{Catalogues, Refusals, back_off_seconds, evidence_with, finished};
use super::library::Library;
use super::media_sources::{Kind, MediaIndex};
use archivefs_core::PersistedArchive;
use archivefs_core::metadata_aggregation::{AggregationInput, AssetKind, Provider};
use archivefs_core::metadata_engine::{
    EngineLock,
    assets::AssetCache,
    catch_up::CatchUpSettings,
    engine::{KnownFacts, ProviderStep, ScrapeReport, ScrapeRequest},
    limiter::{Priority, RequestLimiter},
    now_unix,
    policy::load_policy,
    room_left,
    runner::{RunSettings, engine_root, with_engine},
    store::add_candidates,
};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Games asked about before the engine is built again.
const GROUP: usize = 50;
/// Games in a row nobody could answer for before it waits.
const NOBODY: usize = 5;
/// Free space below which no picture is fetched.
const KEEP_FREE: u64 = 20 * 1024 * 1024 * 1024;
/// Between two looks for games that have come to need a cover.
const LOOK_AGAIN: u64 = 3600;
/// While it is switched off or paused.
const LOOK_AT_SWITCH: u64 = 60;
/// Covers found are shown in batches, this far apart.
const SHOW_EVERY: Duration = Duration::from_secs(60);

const PASSED: &str = "artwork-fill-passed.txt";
const WAITING: &str = "artwork-fill.json";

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
}

fn answer_of(report: &ScrapeReport) -> Answer {
    if finished(report) {
        return Answer::Finished;
    }
    let answered = report.steps.iter().any(|(_, step)| {
        matches!(
            step,
            ProviderStep::Used { .. } | ProviderStep::Suggested { .. } | ProviderStep::NotFound
        )
    });
    if answered {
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
        }
    }
    if kept.put != Put::default() {
        kept.put = Put::default();
        kept.save()?;
    }
    Ok(Ended::Done)
}

/// Verified games with no cover from any source, not asked about yet.
fn wanted(library: &Library, index: &MediaIndex, kept: &Kept) -> Vec<PersistedArchive> {
    library
        .games
        .iter()
        .filter(|game| {
            game.dat_exact_hashes.is_some()
                && index.source(game.archive.id, Kind::Cover).is_none()
                && kept.is_due(&game.archive.absolute_path)
        })
        .map(|game| game.archive.clone())
        .collect()
}

#[derive(Default)]
struct Shared {
    running: AtomicBool,
    /// Unix seconds; nothing starts before it.
    next_at: AtomicU64,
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
}

fn run(
    library: Arc<Library>,
    index: Arc<MediaIndex>,
    shared: &Shared,
    wake: &eframe::egui::Context,
) -> Result<Ended, String> {
    let root = engine_root()?;
    if !CatchUpSettings::load(&root).may_run() {
        return Ok(Ended::Stopped);
    }
    let policy = load_policy(&root)?;
    let mut asked_with = policy.askable_order();
    // RomM answers from its copy on this computer, already in the index.
    asked_with.retain(|provider| *provider != Provider::Romm);
    if asked_with.is_empty() {
        say("No provider may be asked for missing covers.".into());
        return Ok(Ended::Done);
    }
    let started = now_unix();
    let mut kept = Kept::open(&root, &asked_with, started, policy.not_found_seconds())?;
    if kept.put.not_before > started {
        return Ok(Ended::NotBefore(kept.put.not_before));
    }
    let games = wanted(&library, &index, &kept);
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
    pass(&mut kept, games, &now_unix, &mut |group, tell| {
        if !CatchUpSettings::load(&root).may_run() {
            return Ok(Went::Stopped);
        }
        // Somebody else works with the engine, or is waiting to.
        if EngineLock::job_is_wanted() || EngineLock::try_job(&root).is_err() {
            std::thread::sleep(Duration::from_secs(2));
            return Ok(Went::On(0));
        }
        if room_left(&root)? < KEEP_FREE {
            return Err("there is too little free space for more pictures".into());
        }
        let (mut went, mut stopped) = (0, false);
        with_engine(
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
                    if EngineLock::job_is_wanted() {
                        break;
                    }
                    if !CatchUpSettings::load(&root).may_run() {
                        stopped = true;
                        break;
                    }
                    let answer = match evidence_with(game, &mut catalogues) {
                        // No longer verified: nothing is asked on a guess.
                        Ok(evidence) if evidence.verified.is_none() => Answer::Finished,
                        Ok(evidence) => match scraper.scrape_game(
                            &evidence,
                            &KnownFacts::default(),
                            &request,
                            now_unix(),
                            None,
                        ) {
                            Ok(report) => {
                                let mut held = AggregationInput::default();
                                if let Ok(record) = store.load(&report.key) {
                                    add_candidates(&record, &assets, policy, &mut held);
                                }
                                if let Some(cover) = held
                                    .artwork
                                    .into_iter()
                                    .find(|picture| picture.kind == AssetKind::CoverFront)
                                {
                                    covers += 1;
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
                    went += 1;
                    looked += 1;
                    say(format!(
                        "Looking for missing covers: {looked} of {total} games, {covers} found."
                    ));
                    if !tell(game, answer) {
                        break;
                    }
                }
            },
        )?;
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
                    say("Missing covers: a provider did not answer. Trying again later.".into());
                    at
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
}
