//! "Get artwork for this game": the metadata engine run for one game, asking
//! the providers in the set order for what is still missing. Every request
//! goes through the shared limiter. Nothing runs until the button is pressed,
//! and the person's own choices are never replaced.

use super::artwork_fill::{Before, Rules, key_of, record_added};
use super::library::{Game, Library};
use super::media_sources::MediaIndex;
use archivefs_core::PersistedArchive;
use archivefs_core::dat::configured_catalogues::ConfiguredCatalogue;
use archivefs_core::game_identity_view::GameIdentityView;
use archivefs_core::identity_source::screenscraper::ScreenScraperCredentials;
use archivefs_core::metadata_aggregation::{AssetKind, Provider};
use archivefs_core::metadata_engine::{
    EngineLock,
    assets::AssetCache,
    catch_up::CatchUpSettings,
    engine::{KnownFacts, ProviderStep, ScrapeReport, ScrapeRequest, needs_another_look},
    evidence::{GameEvidence, evidence_from_view},
    limiter::{Held, Priority, RequestLimiter},
    now_unix,
    providers::igdb,
    runner::{RunSettings, engine_root, with_engine},
    store::{GameRecord, MetadataStore, RecordState},
};
use eframe::egui;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

fn evidence_of(archive: &PersistedArchive) -> Result<GameEvidence, String> {
    evidence_with(archive, &mut HashMap::new())
}

/// The catalogues already read, by the sources that were asked for.
pub(super) type Catalogues = HashMap<BTreeSet<String>, Rc<HashMap<String, ConfiguredCatalogue>>>;

pub(super) fn evidence_with(
    archive: &PersistedArchive,
    loaded: &mut Catalogues,
) -> Result<GameEvidence, String> {
    let path = archivefs_core::default_database_path().map_err(|error| error.to_string())?;
    let database =
        archivefs_core::Database::open_read_only(&path).map_err(|error| error.to_string())?;
    let sources: HashSet<String> = database
        .library_dat_identities_for_item(archive.id)
        .map(|rows| rows.into_iter().map(|row| row.source.source_id).collect())
        .unwrap_or_default();
    let configured = loaded
        .entry(sources.iter().cloned().collect())
        .or_insert_with(|| {
            Rc::new(
                archivefs_core::dat::sources::default_dat_sources_config_path()
                    .map(|path| {
                        archivefs_core::dat::configured_catalogues::load_configured_catalogues_among(
                            &path,
                            Some(&sources),
                        )
                    })
                    .unwrap_or_default(),
            )
        })
        .clone();
    // A view that cannot be built means "nothing verified", never a guess.
    let view =
        GameIdentityView::load_with_lookup(&database, archive, &configured).unwrap_or_default();
    let mut evidence = evidence_from_view(archive, &view);
    // A game without a checksum keeps what is stored for it when renamed.
    if let Ok(root) = engine_root() {
        evidence.key =
            MetadataStore::new(&root).key_since_renames(evidence.key, &archive.absolute_path);
    }
    Ok(evidence)
}

/// What is already here (local files, earlier answers): it is not asked for.
pub(super) fn held(index: Option<&MediaIndex>, game: &Game) -> KnownFacts {
    let Some(index) = index else {
        return KnownFacts::default();
    };
    let resolved = index.resolved_for(game);
    KnownFacts {
        fields: resolved.fields.keys().copied().collect(),
        assets: resolved.artwork.keys().copied().collect(),
    }
}

fn kind_name(kind: AssetKind) -> &'static str {
    match kind {
        AssetKind::CoverFront => "Cover",
        AssetKind::Screenshot => "Screenshot",
        AssetKind::HeroBackground => "Background",
        AssetKind::Logo => "Logo",
        AssetKind::Icon => "Icon",
        _ => "Other picture",
    }
}

/// Who supplied each kind of picture, and the credit each of them asks for.
fn suppliers(record: &GameRecord, order: &[Provider]) -> Vec<String> {
    let mut lines = Vec::new();
    let mut named = Vec::new();
    for kind in [
        AssetKind::CoverFront,
        AssetKind::Screenshot,
        AssetKind::HeroBackground,
        AssetKind::Logo,
        AssetKind::Icon,
    ] {
        if record.manual_assets.contains_key(&kind) {
            lines.push(format!("{}: your own choice", kind_name(kind)));
            continue;
        }
        let from = order.iter().copied().find(|provider| {
            record.providers.get(provider).is_some_and(|answer| {
                answer.state.is_used() && answer.assets.iter().any(|asset| asset.kind == kind)
            })
        });
        if let Some(from) = from {
            lines.push(format!("{}: {}", kind_name(kind), from.label()));
            named.push(from);
        }
    }
    if named.contains(&Provider::SteamGridDb) {
        lines.push(archivefs_core::metadata_engine::providers::steamgriddb::CREDIT.to_string());
    }
    if record
        .providers
        .get(&Provider::Igdb)
        .is_some_and(|answer| answer.state.is_used())
    {
        lines.push(igdb::CREDIT.to_string());
    }
    lines
}

/// What one run needs from the window.
struct Asked {
    archive: PersistedArchive,
    by_file_name: bool,
    known: KnownFacts,
    screenscraper: Option<ScreenScraperCredentials>,
}

fn fetch(asked: Asked) -> Result<(ScrapeReport, Vec<String>), String> {
    let Asked {
        archive,
        by_file_name,
        known,
        screenscraper,
    } = asked;
    let root = engine_root()?;
    let mut evidence = evidence_of(&archive)?;
    evidence.send_unverified_name = by_file_name;
    // The search for missing covers steps aside for a person.
    let _wanted = EngineLock::wait_for_job(&root, Duration::from_secs(30));
    // The engine's one runner: consent, limits, keys and the one-run lock.
    let mut notes = Vec::new();
    let (report, mut lines) = with_engine(
        RunSettings {
            engine_root: &root,
            priority: Priority::Foreground,
            queue_artwork: false,
            screenscraper: screenscraper.as_ref(),
        },
        &mut |note| notes.push(note.to_string()),
        |scraper, store, policy| {
            let report = scraper.scrape_game(
                &evidence,
                &known,
                &ScrapeRequest::default(),
                now_unix(),
                None,
            )?;
            let supplied = suppliers(&store.load(&report.key)?, &policy.enabled_order());
            Ok::<_, String>((report, supplied))
        },
    )??;
    lines.append(&mut notes);
    Ok((report, lines))
}

/// Games asked about earlier whose answers are worth another look, because
/// they have since been verified: held matches are used, and their pictures
/// fetched. No name is sent that was not already allowed, and a game never
/// asked about is left alone. Runs on the caller's thread, which must not be
/// the window's. Returns how many games were worked on, and those to look at
/// again later in this session.
// The window calls this once the library and its picture index are in: what is
// on hand comes first.
pub(super) fn catch_up(
    library: Arc<Library>,
    index: Arc<MediaIndex>,
    newly_verified: &HashSet<i64>,
) -> Result<(usize, HashSet<i64>), String> {
    let root = engine_root()?;
    let rules = Rules::now(&root, &library, &index)?;
    // Off or paused: nothing is read or sent. What is due is found again at
    // the next start, from the records themselves.
    if !rules.settings.may_run() {
        return Ok((0, HashSet::new()));
    }
    let store = MetadataStore::new(&root);
    let pending_file = root.join(CATCH_UP_PENDING);
    let saved = read_pending(&pending_file);
    let started = now_unix();
    // Games left over from a failed run wait their turn; newly verified
    // games do not.
    let waiting = saved.not_before > started;
    let mut pending = saved.games;
    let mut loaded = Catalogues::new();
    let mut due = Vec::new();
    let mut left = HashSet::new();
    let mut ids = HashMap::new();
    for game in &library.games {
        let archive = &game.archive;
        if game.dat_exact_hashes.is_none() || !newly_verified.contains(&archive.id) {
            continue;
        }
        if !rules.looked_here(archive) {
            left.insert(archive.id);
            continue;
        }
        let Ok(Some(record)) = store.find(None, &archive.absolute_path) else {
            continue;
        };
        let unfinished = pending.contains(&archive.absolute_path);
        if unfinished && waiting {
            left.insert(archive.id);
            continue;
        }
        // Looked at before anything else is read: only a record that holds a
        // match, or remembers finding nothing, can have something to gain.
        if !unfinished && !has_something_held(&record) {
            continue;
        }
        let Ok(evidence) = evidence_with(archive, &mut loaded) else {
            continue;
        };
        if unfinished || needs_another_look(&record, &evidence) {
            let mut known = held(Some(&index), game);
            if rules.cover_removed(&key_of(game), evidence.key.as_str()) {
                // The person took the automatic cover away: not wanted again.
                known.assets.insert(AssetKind::CoverFront);
            }
            due.push((archive.absolute_path.clone(), evidence, known, key_of(game)));
            ids.insert(archive.absolute_path.clone(), archive.id);
        }
    }
    // Not held on to while the providers are asked.
    drop((rules, library, index));
    if due.is_empty() {
        return Ok((0, left));
    }
    // Written down before the first request, so that a quit, a pause or a
    // failure leaves the game to be finished at the next start.
    pending.extend(due.iter().map(|(path, ..)| path.clone()));
    let mut state = Pending {
        games: pending,
        failures: saved.failures,
        not_before: saved.not_before,
    };
    write_pending(&pending_file, &state)?;
    let limiter = RequestLimiter::shared(&root);
    let refusals = Refusals::watch(&limiter, started);
    let mut stopped = false;
    let mut worked = 0;
    let mut by_person = false;
    let mut used_up = None;
    let assets = AssetCache::new(&root);
    let unrecorded = RefCell::new(None);
    let _progress = Progress::start(due.len());
    // A few at a time: "Get artwork" is not locked out until all are done.
    for group in due.chunks(5) {
        let _wanted = EngineLock::wait_for_job(&root, Duration::from_secs(60));
        with_engine(
            RunSettings {
                engine_root: &root,
                priority: Priority::Background,
                queue_artwork: false,
                screenscraper: None,
            },
            &mut |_| {},
            |scraper, store, policy| {
                stopped = each_until(
                    group,
                    || {
                        let settings = CatchUpSettings::load(&root);
                        by_person = by_person || !settings.may_run();
                        used_up = settings.used_up_until(&limiter, now_unix());
                        by_person
                            || used_up.is_some()
                            || unrecorded.borrow().is_some()
                            || refusals.any()
                    },
                    |(path, evidence, known, window)| {
                        // Not known what is there already: left for later.
                        let Ok(before) = Before::of(store, &assets, policy, &evidence.key, path)
                        else {
                            return;
                        };
                        let report = scraper.scrape_game(
                            evidence,
                            known,
                            &ScrapeRequest::default(),
                            now_unix(),
                            None,
                        );
                        if let Ok(report) = &report
                            && let Err(error) = record_added(
                                &root,
                                store,
                                policy,
                                &before,
                                &report.key,
                                path,
                                window,
                            )
                        {
                            // Without its record it could not be undone.
                            *unrecorded.borrow_mut() = Some(error);
                        }
                        if report.is_ok_and(|report| finished(&report)) {
                            state.games.remove(path);
                        }
                        worked += 1;
                        Progress::advance();
                    },
                );
            },
        )?;
        write_pending(&pending_file, &state)?;
        if stopped {
            break;
        }
    }
    if state.games.is_empty() {
        state.failures = 0;
        state.not_before = 0;
    } else if !by_person && used_up.is_none() {
        // Stopping it, or using up today's requests, is not a failure: it
        // goes on when it is resumed or the limit allows.
        state.failures = state.failures.saturating_add(1);
        state.not_before = now_unix() + back_off_seconds(state.failures);
    }
    write_pending(&pending_file, &state)?;
    if let Some(error) = unrecorded.into_inner() {
        return Err(error);
    }
    left.extend(
        ids.into_iter()
            .filter(|(path, _)| state.games.contains(path))
            .map(|(_, id)| id),
    );
    Ok((worked, left))
}

/// How far the run in this window has got: games done and games due.
static RUNNING: Mutex<Option<(usize, usize)>> = Mutex::new(None);

pub(super) struct Progress;

impl Progress {
    fn start(total: usize) -> Self {
        Self::set(Some((0, total)));
        Self
    }

    fn set(value: Option<(usize, usize)>) {
        *RUNNING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = value;
    }

    fn advance() {
        if let Some((done, _)) = RUNNING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_mut()
        {
            *done += 1;
        }
    }

    pub(super) fn now() -> Option<(usize, usize)> {
        *RUNNING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        Self::set(None);
    }
}

/// Games left unfinished, and when they are tried again (0: at the next start
/// or on Resume).
pub(super) fn catch_up_left(root: &Path) -> (usize, u64) {
    let pending = read_pending(&root.join(CATCH_UP_PENDING));
    (pending.games.len(), pending.not_before)
}

/// The games a catch-up has started on and not finished, by file.
const CATCH_UP_PENDING: &str = "catch-up-pending.json";

#[derive(Default, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
struct Pending {
    games: BTreeSet<PathBuf>,
    /// Runs in a row that left something unfinished.
    #[serde(default)]
    failures: u32,
    #[serde(default)]
    not_before: u64,
}

/// One hour, then two, four and so on, never more than a day.
pub(super) fn back_off_seconds(failures: u32) -> u64 {
    (3600 << failures.saturating_sub(1).min(5)).min(86_400)
}

/// The providers a catch-up can ask.
const ASKED: [Provider; 5] = [
    Provider::Hasheous,
    Provider::LibretroThumbnails,
    Provider::TheGamesDb,
    Provider::Igdb,
    Provider::SteamGridDb,
];

fn paused(limiter: &RequestLimiter, provider: Provider) -> bool {
    matches!(limiter.status(provider).held, Some(Held::Paused { .. }))
}

/// Watches for a refusal (401, 403) or a slow-down (429) that happens from
/// now on. A pause that was already running is not a new one.
pub(super) struct Refusals<'a> {
    limiter: &'a RequestLimiter,
    started: u64,
    paused_before: Vec<Provider>,
}

impl<'a> Refusals<'a> {
    pub(super) fn watch(limiter: &'a RequestLimiter, started: u64) -> Self {
        Self {
            limiter,
            started,
            paused_before: ASKED.into_iter().filter(|p| paused(limiter, *p)).collect(),
        }
    }

    pub(super) fn any(&self) -> bool {
        ASKED.into_iter().any(|provider| {
            self.limiter
                .status(provider)
                .last_refused
                .is_some_and(|at| at >= self.started)
                || (paused(self.limiter, provider) && !self.paused_before.contains(&provider))
        })
    }
}

/// Works through `items` until `stop` says so, asked before each one. True if
/// it stopped early.
fn each_until<T>(items: &[T], mut stop: impl FnMut() -> bool, mut work: impl FnMut(&T)) -> bool {
    for item in items {
        if stop() {
            return true;
        }
        work(item);
    }
    false
}

fn read_pending(file: &Path) -> Pending {
    std::fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn write_pending(file: &Path, pending: &Pending) -> Result<(), String> {
    let bytes = serde_json::to_vec(pending).map_err(|error| error.to_string())?;
    let next = file.with_extension("json.new");
    std::fs::write(&next, bytes)
        .and_then(|()| std::fs::rename(&next, file))
        .map_err(|error| error.to_string())
}

fn has_something_held(record: &GameRecord) -> bool {
    !record.not_found.is_empty()
        || record
            .providers
            .values()
            .any(|held| matches!(held.state, RecordState::Suggested { .. }))
}

/// Nothing was put off: no pause, no provider out of reach, no picture left
/// for later.
pub(super) fn finished(report: &ScrapeReport) -> bool {
    !report.cancelled
        && report.deferred == 0
        && !report.steps.iter().any(|(_, step)| {
            matches!(
                step,
                ProviderStep::Paused
                    | ProviderStep::RateLimited { .. }
                    | ProviderStep::Unavailable { .. }
            )
        })
}

/// What the person is told afterwards. "Nobody could be reached" and
/// "asked, nothing new" are different answers.
fn summary(report: &ScrapeReport, by_file_name: bool) -> String {
    let mut answered = false;
    let mut unreached = Vec::new();
    for (provider, step) in &report.steps {
        match step {
            ProviderStep::Unavailable { .. }
            | ProviderStep::RateLimited { .. }
            | ProviderStep::Paused => unreached.push(provider.label()),
            // RomM answers from its copy on this computer: it says nothing
            // about the network.
            ProviderStep::Used { .. }
            | ProviderStep::Suggested { .. }
            | ProviderStep::NotFound
            | ProviderStep::AlreadyAsked
            | ProviderStep::NotFoundRecently => answered |= *provider != Provider::Romm,
            _ => {}
        }
    }
    let downloaded = report.downloaded;
    let nothing_came = downloaded == 0 && report.queued == 0 && report.suggestions == 0;
    let mut said = match downloaded {
        0 if nothing_came && !answered && !unreached.is_empty() => format!(
            "No provider could be reached ({}). Check your network connection and try again.",
            unreached.join(", ")
        ),
        0 if nothing_came && !answered => {
            let mut said = "No online provider was asked.".to_string();
            if !by_file_name {
                said.push_str(
                    " This game may have no checked catalogue name: tick \"Also search by \
                     the file's name\" to try that.",
                );
            }
            return said;
        }
        0 => "No new picture was found.".to_string(),
        1 => "1 new picture was saved.".to_string(),
        many => format!("{many} new pictures were saved."),
    };
    if (answered || !nothing_came) && !unreached.is_empty() {
        said.push_str(&format!(" Could not reach: {}.", unreached.join(", ")));
    }
    if report.queued > 0 {
        said.push_str(&format!(" {} more will be fetched later.", report.queued));
    }
    if report.suggestions > 0 {
        said.push_str(
            " Some matches were not certain and were not used: use Search below to pick one.",
        );
    }
    if !report.missing_assets.is_empty() {
        said.push_str(" Some kinds of picture are still missing.");
    }
    said
}

#[derive(Default)]
pub(super) struct State {
    by_file_name: bool,
    note: Option<(i64, String)>,
    working: Option<(i64, mpsc::Receiver<Result<String, String>>)>,
}

impl State {
    /// A run that never ends, for page tests. While the sender stays
    /// connected, that run is still the one in progress.
    #[cfg(test)]
    pub(super) fn hold_a_run(&mut self, game: i64) -> mpsc::Sender<Result<String, String>> {
        let (send, receive) = mpsc::channel();
        self.working = Some((game, receive));
        send
    }

    /// Takes a finished run in. `true` when the stored pictures may differ.
    fn receive(&mut self) -> bool {
        let Some((game, working)) = &self.working else {
            return false;
        };
        let said = match working.try_recv() {
            Ok(Ok(said)) | Ok(Err(said)) => said,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => "That stopped. Try again.".to_string(),
        };
        self.note = Some((*game, said));
        self.working = None;
        true
    }

    pub(super) fn show(
        &mut self,
        ui: &mut egui::Ui,
        game: &Game,
        index: Option<&MediaIndex>,
        screenscraper: Option<ScreenScraperCredentials>,
    ) -> bool {
        let changed = self.receive();
        let id = game.archive.id;
        ui.horizontal_wrapped(|ui| {
            let idle = self.working.is_none();
            if ui
                .add_enabled(idle, egui::Button::new("Get artwork for this game"))
                .on_hover_text(
                    "Asks your artwork providers about this one game. Its checksums go to \
                     Hasheous, and its verified catalogue name to the others.",
                )
                .clicked()
            {
                let asked = Asked {
                    archive: game.archive.clone(),
                    by_file_name: self.by_file_name,
                    known: held(index, game),
                    screenscraper,
                };
                let (send, receive) = mpsc::channel();
                let context = ui.ctx().clone();
                let by_file_name = self.by_file_name;
                std::thread::spawn(move || {
                    let said = fetch(asked).map(|(report, supplied)| {
                        let mut said = summary(&report, by_file_name);
                        for line in supplied {
                            said.push('\n');
                            said.push_str(&line);
                        }
                        said
                    });
                    let _ = send.send(said);
                    context.request_repaint();
                });
                self.note = None;
                self.working = Some((id, receive));
            }
            ui.checkbox(&mut self.by_file_name, "Also search by the file's name");
            if !idle {
                ui.spinner();
                ui.label("Getting artwork…");
            }
        });
        if let Some((noted, note)) = &self.note
            && *noted == id
        {
            ui.add(egui::Label::new(note).wrap());
        }
        if index.is_some_and(|index| index.cover_by_name(id)) {
            ui.weak("This cover was matched by name only. It is likely right, but not verified.");
        }
        super::artwork_fill::show_added(ui, game);
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::metadata_engine::evidence::GameKey;
    use archivefs_core::metadata_engine::limiter::{SystemClock, outcome_for_status};

    #[test]
    fn nobody_reachable_nobody_asked_and_nothing_new_read_differently() {
        let report = |steps: Vec<(Provider, ProviderStep)>| ScrapeReport {
            deferred: 0,
            key: GameKey::from_path(std::path::Path::new("/games/example.sfc")),
            steps,
            missing_fields: Vec::new(),
            missing_assets: vec![AssetKind::CoverFront],
            lookups: 0,
            downloaded: 0,
            queued: 0,
            suggestions: 0,
            cancelled: false,
        };
        let down = ProviderStep::Unavailable {
            detail: "offline".into(),
        };
        let said = summary(
            &report(vec![
                (Provider::Romm, ProviderStep::NotFound),
                (Provider::SteamGridDb, down.clone()),
            ]),
            true,
        );
        assert!(
            said.starts_with("No provider could be reached (SteamGridDB)"),
            "{said}"
        );
        let said = summary(&report(Vec::new()), false);
        assert!(said.starts_with("No online provider was asked."), "{said}");
        assert!(said.contains("file's name"), "{said}");
        let said = summary(
            &report(vec![
                (Provider::LibretroThumbnails, ProviderStep::NotFound),
                (Provider::SteamGridDb, down),
            ]),
            true,
        );
        assert!(
            said.starts_with("No new picture was found. Could not reach: SteamGridDB."),
            "{said}"
        );
    }

    #[test]
    fn an_answer_is_shown_only_for_the_game_it_was_asked_about() {
        let mut state = State::default();
        let (send, receive) = mpsc::channel();
        state.working = Some((1, receive));
        send.send(Err("no data folder".to_string())).unwrap();
        assert!(state.receive());
        assert_eq!(state.note, Some((1, "no data folder".to_string())));
        assert!(!state.receive());
    }

    #[test]
    fn an_unfinished_catch_up_is_remembered_across_restarts() {
        let dir = std::env::temp_dir().join(format!("emuwiz-catch-up-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(CATCH_UP_PENDING);
        assert_eq!(read_pending(&file), Pending::default());
        let pending = Pending {
            games: BTreeSet::from([PathBuf::from("/games/one.md")]),
            failures: 2,
            not_before: 7200,
        };
        write_pending(&file, &pending).unwrap();
        assert_eq!(read_pending(&file), pending);
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn a_failed_catch_up_waits_longer_each_time() {
        assert_eq!(back_off_seconds(1), 3600);
        assert_eq!(back_off_seconds(2), 7200);
        assert_eq!(back_off_seconds(40), 86_400);
    }

    /// The games worked on when the first one is answered with `status`.
    fn worked_when_the_first_answer_is(status: u16) -> Vec<u8> {
        let limiter = RequestLimiter::with_clock(Arc::new(SystemClock), None);
        let refusals = Refusals::watch(&limiter, now_unix());
        let mut worked = Vec::new();
        each_until(
            &[1, 2, 3],
            || refusals.any(),
            |game| {
                worked.push(*game);
                limiter
                    .try_acquire(Provider::Hasheous, Priority::Background)
                    .unwrap()
                    .finish(outcome_for_status(status, None));
            },
        );
        worked
    }

    #[test]
    fn a_catch_up_stops_at_the_first_401() {
        assert_eq!(worked_when_the_first_answer_is(401), [1]);
    }

    #[test]
    fn a_catch_up_stops_at_the_first_403() {
        assert_eq!(worked_when_the_first_answer_is(403), [1]);
    }

    #[test]
    fn a_catch_up_stops_at_the_first_429() {
        assert_eq!(worked_when_the_first_answer_is(429), [1]);
    }

    #[test]
    fn a_catch_up_goes_on_after_an_ordinary_answer() {
        assert_eq!(worked_when_the_first_answer_is(200), [1, 2, 3]);
    }
}
